#!/usr/bin/env python3
"""guest.py <run dir> <size> <files> <bin dir>: the guest's half of the checkpoint-map
experiment.

Makes a raw image of <size> (for mkfile, such as 4g) with one plain volume, creates <files>
files of one 4 KiB block each in /fill, syncs, then deletes every other file as fast as it
can and syncs the root directory with F_FULLFSYNC. The deleted files' blocks lie between
kept ones, so each becomes its own main-queue entry, and the queue's tree grows to more
nodes than one checkpoint-map block can list (about 100). It then idles 30 s, makes 40
small synced commits so that macOS releases the queue by age, and unmounts.

A watcher thread reads the newest checkpoint's xid from the backing file every 10 ms and
clones the file (`cp -c`) whenever it changes. Each distinct checkpoint is examined with
`probe checkpoints` (its descriptor and map blocks), `probe spaceman` (the queues),
`russet check --json` and fsck_apfs -n -W through ~/harness/fsck-image.sh, into
<run dir>/xid-<N>.json, and steps.json gives the timeline. Then the first checkpoint with
more than one map block is mounted read-write for 20 s, synced and unmounted, and the result
examined (recovered.json). partial_states() then cuts macOS's own commits short before
their flush, as a crash would, and checks the results (partial.json), unless PARTIAL=0. With KEEP=1 the checkpoints with more than one map block stay,
as xid-<N>.img.gz, and so does the image before the deletes (before.img.gz). Other clones
are deleted.
"""
import fcntl
import json
import os
import plistlib
import struct
import subprocess
import sys
import threading
import time


def sh(*args, check=True):
    r = subprocess.run(args, capture_output=True, text=True)
    if check and r.returncode != 0:
        sys.exit(f"{args}: exit {r.returncode}: {r.stderr.strip()}")
    return r


def newest_xid(path):
    """The xid of the newest container superblock in the descriptor ring, or 0. Offsets are
    those of nx_superblock_t: o_type at 24, o_xid at 16, nx_magic at 32, nx_xp_desc_blocks
    at 104 and nx_xp_desc_base at 112. Map blocks in the ring have another o_type."""
    with open(path, "rb") as f:
        b0 = f.read(4096)
        if b0[32:36] != b"NXSB":
            return 0
        bs = struct.unpack_from("<I", b0, 36)[0]
        blocks = struct.unpack_from("<I", b0, 104)[0] & 0x7FFFFFFF
        base = struct.unpack_from("<Q", b0, 112)[0]
        best = 0
        for slot in range(blocks):
            f.seek((base + slot) * bs)
            b = f.read(64)
            if b[32:36] == b"NXSB":
                best = max(best, struct.unpack_from("<Q", b, 16)[0])
        return best


def fullfsync(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
    finally:
        os.close(fd)


class Mounted:
    """A raw image attached and its first volume mounted read-write at <mnt>."""

    def __init__(self, backing, mnt):
        self.mnt = mnt
        self.store = sh("hdiutil", "attach", "-nobrowse", "-nomount", "-imagekey",
                        "diskimage-class=CRawDiskImage", backing).stdout.split()[0][5:]

    def format(self):
        sh("sudo", "newfs_apfs", "-v", "Vol", f"/dev/{self.store}")

    def mount(self):
        apfs = plistlib.loads(sh("diskutil", "apfs", "list", "-plist").stdout.encode())
        container = next(c for c in apfs["Containers"]
                         if any(p["DeviceIdentifier"] == self.store for p in c["PhysicalStores"]))
        os.makedirs(self.mnt, exist_ok=True)
        sh("diskutil", "mount", "nobrowse", "-mountPoint", self.mnt,
           container["Volumes"][0]["DeviceIdentifier"])

    def close(self):
        sh("diskutil", "unmount", self.mnt)
        sh("hdiutil", "detach", f"/dev/{self.store}")


class Watcher(threading.Thread):
    """Clones the backing file whenever the newest checkpoint's xid changes."""

    def __init__(self, backing, run, steps):
        super().__init__(daemon=True)
        self.backing, self.run_dir, self.steps = backing, run, steps
        self.phase = "start"
        self.stop = threading.Event()
        self.last = newest_xid(backing)

    def run(self):
        while not self.stop.is_set():
            xid = newest_xid(self.backing)
            if xid != self.last:
                sh("cp", "-c", self.backing, os.path.join(self.run_dir, f"w-{xid}.img"))
                self.steps.append({"t": time.time(), "step": f"w-{xid}", "phase": self.phase,
                                   "xid": xid, "previous": self.last})
                self.last = xid
            time.sleep(0.01)


def examine(img, bins):
    russet, probe = os.path.join(bins, "russet"), os.path.join(bins, "probe")
    r = {"image": os.path.basename(img), "xid": newest_xid(img)}
    cp = sh(probe, "checkpoints", img, check=False)
    if cp.returncode == 0:
        v = json.loads(cp.stdout)
        r["rings"] = {k: v[k] for k in ("desc_base", "desc_blocks", "data_base", "data_blocks")}
        newest = max((c for c in v["checkpoints"] if c["complete"]), key=lambda c: c["xid"],
                     default=None)
        r["incomplete"] = [{"xid": c["xid"], "problems": c["problems"]}
                           for c in v["checkpoints"] if not c["complete"]]
        if newest:
            f = newest["fields"]
            r["checkpoint"] = {
                "xid": newest["xid"], "slot": newest["slot"],
                "desc": {k: f.get(k) for k in ("desc_index", "desc_len", "desc_next")},
                "data": {k: f.get(k) for k in ("data_index", "data_len", "data_next")},
                "map_blocks": newest["map_blocks"], "map_heads": newest["map_heads"],
                "mappings": len(newest["mappings"]),
                "types": [m["type"] for m in newest["mappings"]],
                "data_slots": [m["data_slot"] for m in newest["mappings"]],
            }
    else:
        r["probe_error"] = cp.stderr.strip()
    sm = sh(probe, "spaceman", img, check=False)
    if sm.returncode == 0:
        v = json.loads(sm.stdout)
        r["queues"] = [{"name": q["name"], "blocks": q.get("count"),
                        "entries": len(q.get("entries") or []),
                        "nodes": len(q.get("nodes") or []), "node_limit": q.get("node_limit"),
                        # Each node in key order: level, keys, valued keys, first and
                        # last xid, for how full macOS keeps a queue's leaves (#177).
                        "shape": [[n["level"], n["nkeys"], n.get("valued"), n.get("first_xid"),
                                   n.get("last_xid")] for n in q.get("nodes") or []]}
                       for q in v["queues"]]
    ck = sh(russet, "check", "--json", img, check=False)
    try:
        r["check"] = json.loads(ck.stdout)
    except ValueError:
        r["check"] = (ck.stdout + ck.stderr)[-4000:]
    fk = sh(os.path.expanduser("~/harness/fsck-image.sh"), img, check=False)
    r["fsck"] = fk.stdout[-4000:]
    r["fsck_exit"] = next((line.split()[1] for line in reversed(fk.stdout.splitlines())
                           if line.startswith("exit ")), None)
    return r


def mounts_read_only(img):
    """Whether the first volume of `img`, attached read-only, mounts read-only."""
    store = sh("hdiutil", "attach", "-readonly", "-nobrowse", "-nomount", "-imagekey",
               "diskimage-class=CRawDiskImage", img).stdout.split()[0][5:]
    try:
        apfs = plistlib.loads(sh("diskutil", "apfs", "list", "-plist").stdout.encode())
        container = next(c for c in apfs["Containers"]
                         if any(p["DeviceIdentifier"] == store for p in c["PhysicalStores"]))
        volume = container["Volumes"][0]["DeviceIdentifier"]
        ok = sh("diskutil", "mount", "readOnly", "nobrowse", volume, check=False).returncode == 0
        if ok:
            sh("diskutil", "unmount", volume, check=False)
        return ok
    finally:
        sh("hdiutil", "detach", f"/dev/{store}", check=False)


def partial_states(images, results, run, limit=24):
    """macOS's own commits cut short before their first flush. For each pair of
    consecutive checkpoints N and N+1 where N+1 has more than one map block or a
    descriptor range of another length than N's, it copies clone N and writes into it
    some of the map blocks commit N+1 wrote, every non-empty subset of them, with and
    without N+1's ephemeral objects in the data ring, and each one alone torn after 512
    or 3,584 bytes, and runs fsck_apfs -n -W on the result. The superblock of N+1 is never copied: macOS writes it after the flush.
    Results go to partial.json."""
    from itertools import combinations
    fsck = os.path.expanduser("~/harness/fsck-image.sh")
    out = []
    xids = sorted(x for x in images if x in results and x + 1 in results)
    for xid in xids:
        a, b = results[xid].get("checkpoint"), results[xid + 1].get("checkpoint")
        if not a or not b or (len(b["map_blocks"]) < 2 and a["desc"]["desc_len"] == b["desc"]["desc_len"]):
            continue
        if len(out) >= limit:
            break
        rings = results[xid + 1]["rings"]
        maps = b["map_blocks"]
        data = [(b["data"]["data_index"] + i) % rings["data_blocks"] for i in range(b["data"]["data_len"])]
        cases = [(chosen, with_data, None) for n in range(1, len(maps) + 1)
                 for chosen in combinations(maps, n) for with_data in (False, True)]
        # One map block torn: its first sectors new, the rest as they were.
        cases += [((m,), False, landed) for m in maps for landed in (512, 3584)]
        for chosen, with_data, torn in cases:
            img = os.path.join(run, "partial.img")
            sh("cp", "-c", images[xid], img)
            blocks = [rings["desc_base"] + s for s in chosen]
            if with_data:
                blocks += [rings["data_base"] + s for s in data]
            with open(images[xid + 1], "rb") as src, open(img, "r+b") as dst:
                for blk in blocks:
                    src.seek(blk * 4096)
                    dst.seek(blk * 4096)
                    dst.write(src.read(torn or 4096))
            fk = sh(fsck, img, check=False)
            status = next((line.split()[1] for line in reversed(fk.stdout.splitlines())
                           if line.startswith("exit ")), None)
            mounted = None if status == "0" else mounts_read_only(img)
            out.append({"xid": xid, "next": xid + 1, "older_desc": a["desc"],
                        "next_desc": b["desc"], "maps_written": list(chosen),
                        "with_data": with_data, "torn": torn, "fsck_exit": status,
                        "mounted_read_only": mounted,
                        "fsck": [l for l in fk.stdout.splitlines()
                                 if "error" in l or "warning: checkpoint" in l][:6]})
            os.remove(img)
    with open(os.path.join(run, "partial.json"), "w") as f:
        json.dump(out, f, indent=1)


def main():
    run, size, files, bins = (os.path.abspath(sys.argv[1]), sys.argv[2], int(sys.argv[3]),
                              os.path.abspath(sys.argv[4]))
    keep = os.environ.get("KEEP") == "1"
    os.makedirs(run, exist_ok=True)
    backing = os.path.join(run, "backing.img")
    sh("mkfile", "-n", size, backing)
    m = Mounted(backing, os.path.join(run, "mnt"))
    m.format()
    m.mount()
    fill = os.path.join(m.mnt, "fill")
    os.mkdir(fill)
    block = b"\x5a" * 4096
    for i in range(files):
        fd = os.open(os.path.join(fill, f"{i:06d}"), os.O_WRONLY | os.O_CREAT, 0o644)
        os.write(fd, block)
        os.close(fd)
        if i % 4096 == 4095:
            fullfsync(m.mnt)
    fullfsync(m.mnt)
    time.sleep(5)
    steps = []
    sh("cp", "-c", backing, os.path.join(run, "before.img"))
    steps.append({"t": time.time(), "step": "before", "phase": "start",
                  "xid": newest_xid(backing)})
    watcher = Watcher(backing, run, steps)
    watcher.start()
    watcher.phase = "delete"
    t0 = time.time()
    for i in range(1, files, 2):
        os.unlink(os.path.join(fill, f"{i:06d}"))
    watcher.phase = "sync"
    fullfsync(m.mnt)
    steps.append({"t": time.time(), "step": "deleted", "phase": "sync",
                  "xid": newest_xid(backing), "seconds": round(time.time() - t0, 3)})
    watcher.phase = "idle"
    time.sleep(30)
    watcher.phase = "ticks"
    for i in range(40):
        p = os.path.join(m.mnt, "tick")
        fd = os.open(p, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
        os.write(fd, b"t")
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
        os.close(fd)
    watcher.phase = "unmount"
    m.close()
    time.sleep(0.5)
    watcher.stop.set()
    watcher.join()
    steps.append({"t": time.time(), "step": "unmounted", "phase": "unmount",
                  "xid": newest_xid(backing)})
    with open(os.path.join(run, "steps.json"), "w") as f:
        json.dump(steps, f, indent=1)

    images = {}
    for s in steps:
        if s["step"].startswith("w-") or s["step"] == "before":
            images.setdefault(s["xid"], os.path.join(run, f'{s["step"]}.img'))
    multi = []
    results = {}
    for xid in sorted(images):
        r = examine(images[xid], bins)
        results[xid] = r
        with open(os.path.join(run, f"xid-{xid}.json"), "w") as f:
            json.dump(r, f, indent=1)
        if len(r.get("checkpoint", {}).get("map_blocks", [])) > 1:
            multi.append(xid)
    if os.environ.get("PARTIAL", "1") == "1":
        partial_states(images, results, run)
    if multi:
        img = os.path.join(run, "recovered.img")
        sh("cp", "-c", images[multi[0]], img)
        m = Mounted(img, os.path.join(run, "mnt"))
        m.mount()
        time.sleep(20)
        fullfsync(m.mnt)
        time.sleep(1)
        m.close()
        r = examine(img, bins)
        r["from"] = multi[0]
        with open(os.path.join(run, "recovered.json"), "w") as f:
            json.dump(r, f, indent=1)
        os.remove(img)
    for xid, img in images.items():
        if keep and (xid in multi or img.endswith("before.img")):
            sh("gzip", "-9", img)
        else:
            os.remove(img)
    os.remove(backing)


main()
