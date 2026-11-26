#!/usr/bin/env python3
"""guest.py <run dir> <layout> <bin dir>: the guest's half of the large-delete experiment.

Makes a raw image with one plain volume and a large file, then deletes that file twice on
clones of the same image, first closed and then held open, and captures every checkpoint
macOS writes on the way. <layout> is

  contiguous   a 3 GiB image and a 2 GiB file written front to back
  fragmented   a 4.5 GiB image filled with 32 KiB files, every other one deleted, and a
               2 GiB file written into the holes, so that most of its 32 KiB pieces lie
               apart from each other
  small        the same on a 128 MiB image with 4 KiB files, and a file of 60% of what is
               then free: about 6,300 extents, several of macOS's batches

The file's data is a constant byte and is synced with F_FULLFSYNC. For each case a watcher
thread reads the newest checkpoint's xid from the backing file every 10 ms and clones the
file (`cp -c`) whenever it changes, so every checkpoint that lasts longer than a poll is
kept. The steps also clone it by name:

  closed   before, unlinked (when unlink returns), synced (after F_FULLFSYNC of the root
           directory), idle (after 30 s), unmounted
  open     the same, with the file opened read-write before; then, after idle, a read and
           a write through the descriptor, closed (when close returns), closed-synced,
           closed-idle (30 s later), unmounted

Then each distinct checkpoint, oldest first, is examined with the russet and probe binaries
in <bin dir>: `probe spaceman` (queues and reaper), `russet check --json`, `russet census
--json` against the previous checkpoint, and fsck_apfs -n -W through
~/harness/fsck-image.sh. Results go to <run dir>/<case>/: steps.json (the timeline) and
xid-<N>.json for each checkpoint, with the census summarized (see summarize()). recover()
first mounts copies of two intermediate checkpoints read-write and examines what macOS leaves
(rec-<N>.json). Clones are deleted at the end; only JSON stays. With LARGE_DELETE_KEEP=1,
base.img.gz, the image before the deletes, and <case>-<xid>.img.gz for each checkpoint whose
only finding from `russet check` is invariant 7 (a stream shorter than its size) or whose main
free queue has more nodes than its limit, stay too.
"""
import errno
import fcntl
import json
import os
import plistlib
import struct
import subprocess
import sys
import threading
import time

MIB = 1 << 20
# Image size and, for a fragmented layout, the size of each fill file.
LAYOUTS = {"contiguous": ("3g", None), "fragmented": ("4608m", 32 * 1024), "small": ("128m", 4096)}


def sh(*args, check=True):
    r = subprocess.run(args, capture_output=True, text=True)
    if check and r.returncode != 0:
        sys.exit(f"{args}: exit {r.returncode}: {r.stderr.strip()}")
    return r


def newest_xid(path):
    """The xid of the newest checkpoint superblock in the descriptor ring, or 0. Offsets are
    those of nx_superblock_t: o_xid at 16, nx_magic at 32, nx_xp_desc_blocks at 104 and
    nx_xp_desc_base at 112. A torn or half-written slot is still counted; the examination
    later says whether its checkpoint is whole."""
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


def fullfsync(path, flags=os.O_RDONLY):
    fd = os.open(path, flags)
    try:
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
    finally:
        os.close(fd)


def write_all(fd, length):
    chunk = b"\xa5" * MIB
    left = length
    while left:
        left -= os.write(fd, chunk[: min(left, MIB)])


class Mounted:
    """A raw image attached and its first volume mounted read-write at <dir>/mnt."""

    def __init__(self, backing, mnt):
        self.backing, self.mnt = backing, mnt
        self.store = sh("hdiutil", "attach", "-nobrowse", "-nomount", "-imagekey",
                        "diskimage-class=CRawDiskImage", backing).stdout.split()[0][5:]

    def format(self):
        sh("sudo", "newfs_apfs", "-v", "Vol", f"/dev/{self.store}")

    def mount(self):
        apfs = plistlib.loads(sh("diskutil", "apfs", "list", "-plist").stdout.encode())
        container = next(c for c in apfs["Containers"]
                         if any(p["DeviceIdentifier"] == self.store for p in c["PhysicalStores"]))
        volume = container["Volumes"][0]["DeviceIdentifier"]
        os.makedirs(self.mnt, exist_ok=True)
        sh("diskutil", "mount", "nobrowse", "-mountPoint", self.mnt, volume)

    def unmount(self):
        sh("diskutil", "unmount", self.mnt)

    def detach(self):
        sh("hdiutil", "detach", f"/dev/{self.store}")


def prepare(run, layout):
    """Builds base.img, unmounted, holding /big and, when fragmented, the kept fill files."""
    base = os.path.join(run, "base.img")
    size, piece_size = LAYOUTS[layout]
    sh("mkfile", "-n", size, base)
    m = Mounted(base, os.path.join(run, "mnt"))
    m.format()
    m.mount()
    info = {"layout": layout, "image": size}
    file_size = 2048 * MIB
    if piece_size:
        fill = os.path.join(m.mnt, "fill")
        os.mkdir(fill)
        piece = b"\x5a" * piece_size
        n = 0
        while True:
            try:
                fd = os.open(os.path.join(fill, f"{n:06d}"), os.O_WRONLY | os.O_CREAT, 0o644)
                try:
                    os.write(fd, piece)
                finally:
                    os.close(fd)
            except OSError as e:
                if e.errno != errno.ENOSPC:
                    raise
                break
            n += 1
            if n % 4096 == 0:
                fullfsync(m.mnt)
        fullfsync(m.mnt)
        for i in range(1, n, 2):
            os.unlink(os.path.join(fill, f"{i:06d}"))
        fullfsync(m.mnt)
        # Small synced transactions until the deletes' queue entries are old enough for
        # macOS to release them by age (33 transactions, free-queues.md).
        for i in range(40):
            p = os.path.join(m.mnt, "tick")
            fd = os.open(p, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
            os.write(fd, b"t")
            fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
            os.close(fd)
        os.unlink(os.path.join(m.mnt, "tick"))
        fullfsync(m.mnt)
        info.update(fill_files=n, kept=n - len(range(1, n, 2)), piece=piece_size)
        if layout == "small":
            st = os.statvfs(m.mnt)
            file_size = st.f_bavail * st.f_frsize * 6 // 10 // 4096 * 4096
    fd = os.open(os.path.join(m.mnt, "big"), os.O_WRONLY | os.O_CREAT, 0o644)
    try:
        write_all(fd, file_size)
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
    finally:
        os.close(fd)
    fullfsync(m.mnt)
    st = os.statvfs(m.mnt)
    info.update(file_size=file_size, free_blocks=st.f_bfree, avail_blocks=st.f_bavail)
    m.unmount()
    m.detach()
    return base, info


class Watcher(threading.Thread):
    """Clones the backing file whenever the newest checkpoint's xid changes."""

    def __init__(self, backing, out, steps):
        super().__init__(daemon=True)
        self.backing, self.out, self.steps = backing, out, steps
        self.phase = "start"
        self.stop = threading.Event()
        self.last = newest_xid(backing)

    def run(self):
        while not self.stop.is_set():
            xid = newest_xid(self.backing)
            if xid != self.last:
                name = f"w-{xid}"
                sh("cp", "-c", self.backing, os.path.join(self.out, f"{name}.img"))
                self.steps.append({"t": time.time(), "step": name, "phase": self.phase,
                                   "xid": xid, "previous": self.last,
                                   "copied_xid": newest_xid(os.path.join(self.out, f"{name}.img"))})
                self.last = xid
            time.sleep(0.01)


def capture(run, base, case, file_size):
    out = os.path.join(run, case)
    os.makedirs(out, exist_ok=True)
    backing = os.path.join(out, "backing.img")
    sh("cp", "-c", base, backing)
    m = Mounted(backing, os.path.join(out, "mnt"))
    m.mount()
    steps = []
    big = os.path.join(m.mnt, "big")

    def mark(name, **extra):
        path = os.path.join(out, f"{name}.img")
        sh("cp", "-c", backing, path)
        steps.append({"t": time.time(), "step": name, "phase": watcher.phase,
                      "xid": newest_xid(path), **extra})

    watcher = Watcher(backing, out, steps)
    fd = os.open(big, os.O_RDWR) if case == "open" else None
    mark("before")
    watcher.start()
    watcher.phase = "unlink"
    t0 = time.time()
    os.unlink(big)
    mark("unlinked", seconds=round(time.time() - t0, 3))
    watcher.phase = "sync"
    fullfsync(m.mnt)
    mark("synced")
    watcher.phase = "idle"
    time.sleep(30)
    mark("idle")
    if fd is not None:
        os.lseek(fd, file_size - 4096, os.SEEK_SET)
        tail = os.read(fd, 4096)
        os.lseek(fd, 0, os.SEEK_SET)
        os.write(fd, b"\xa5" * 4096)
        watcher.phase = "close"
        t0 = time.time()
        os.close(fd)
        mark("closed", seconds=round(time.time() - t0, 3), tail_ok=tail == b"\xa5" * 4096)
        watcher.phase = "close-sync"
        fullfsync(m.mnt)
        mark("closed-synced")
        watcher.phase = "close-idle"
        time.sleep(30)
        mark("closed-idle")
    watcher.phase = "unmount"
    m.unmount()
    time.sleep(0.5)
    watcher.stop.set()
    watcher.join()
    m.detach()
    mark("unmounted")
    os.remove(backing)
    return out, steps


def summarize(census):
    """Counts the census's changes by section, kind and record type, and keeps in full every
    change that is not a file extent, physical extent or object-map record, which a large
    delete has thousands of. For those it keeps the range they cover instead: the logical
    offsets of file extents, the block addresses of physical ones."""
    counts, ranges = {}, {}
    detail = []
    for c in census["changes"]:
        words = c["record"].split(" ")
        kind = words[0]
        key = f'{c["section"]}/{c["change"]}/{kind}'
        counts[key] = counts.get(key, 0) + 1
        if kind not in ("extent", "phys", "oid"):
            detail.append(c)
            continue
        where = words[-1].lstrip("@")
        if kind != "oid" and where.isdigit():
            lo, hi = ranges.get(key, (None, None))
            n = int(where)
            ranges[key] = (n if lo is None else min(lo, n), n if hi is None else max(hi, n))
    return {"counts": counts, "ranges": ranges, "detail": detail}


def examine_image(img, previous, bins):
    """probe spaceman, russet check, russet census against <previous> and fsck_apfs, for one
    image."""
    russet, probe = os.path.join(bins, "russet"), os.path.join(bins, "probe")
    fsck = os.path.expanduser("~/harness/fsck-image.sh")
    r = {"image": os.path.basename(img), "xid": newest_xid(img)}
    sm = sh(probe, "spaceman", img, check=False)
    if sm.returncode == 0:
        v = json.loads(sm.stdout)
        r["queues"] = [{k: q.get(k) for k in ("name", "count", "oldest_xid", "node_limit",
                                                "nodes", "blocks", "error")}
                       | {"entries": len(q.get("entries", []))} for q in v["queues"]]
        r["reaper"], r["reap_lists"] = v["reaper"], v["reap_lists"]
        r["ephemeral"] = len(v["ephemeral"])
        r["bits_set"], r["free"] = v["bits_set"], v["devices"][0].get("free_count")
    else:
        r["probe_error"] = sm.stderr.strip()
    ck = sh(russet, "check", "--json", img, check=False)
    r["check_exit"] = ck.returncode
    try:
        r["check"] = json.loads(ck.stdout)
    except ValueError:
        r["check"] = (ck.stdout + ck.stderr)[-4000:]
    if previous:
        cs = sh(russet, "census", "--json", previous, img, check=False)
        try:
            r["census"] = summarize(json.loads(cs.stdout))
        except ValueError:
            r["census_error"] = (cs.stdout + cs.stderr)[-4000:]
    fk = sh(fsck, img, check=False)
    r["fsck"] = fk.stdout[-6000:]
    r["fsck_exit"] = next((line.split()[1] for line in reversed(fk.stdout.splitlines())
                           if line.startswith("exit ")), None)
    return r


def busy_clones(steps):
    """The watcher clones taken while macOS was still deleting, less the last, which may
    already hold the finished delete."""
    busy = ("unlink", "close", "close-sync", "close-idle")
    return [s for s in steps if s["step"].startswith("w-") and s["phase"] in busy][:-1]


def recover(out, steps, bins):
    """Mounts copies of intermediate checkpoints read-write, as a crash would leave them:
    the first and the middle watcher clone taken while macOS was still deleting (the last
    such clone is left out, since it may already hold the finished delete). Each mount
    idles 20 s, syncs and unmounts; the result is examined against the case's own final
    image, as rec-<xid>.json."""
    candidates = busy_clones(steps)
    picks = {s["step"]: s for s in (candidates[:1] + candidates[len(candidates) // 2:][:1])}
    final = os.path.join(out, "unmounted.img")
    for name, s in picks.items():
        img = os.path.join(out, f"rec-{s['xid']}.img")
        sh("cp", "-c", os.path.join(out, f"{name}.img"), img)
        m = Mounted(img, os.path.join(out, "mnt"))
        m.mount()
        time.sleep(20)
        fullfsync(m.mnt)
        time.sleep(1)
        m.unmount()
        m.detach()
        r = examine_image(img, final, bins)
        r["from"] = name
        with open(os.path.join(out, f"rec-{s['xid']}.json"), "w") as f:
            json.dump(r, f, indent=1)


def examine(out, steps, bins):
    images = {}
    for s in steps:
        if s["xid"] and s["xid"] not in images:
            images[s["xid"]] = os.path.join(out, f'{s["step"]}.img')
    previous = None
    for xid in sorted(images):
        img = images[xid]
        r = examine_image(img, previous, bins)
        r["xid"] = xid
        # For the checker's tests: a checkpoint whose only finding is a stream shorter than
        # its size (invariant 7), taken partway through the delete, and one whose main queue
        # has more nodes than its limit.
        findings = r["check"].get("findings") if isinstance(r["check"], dict) else None
        trimmed = findings and all(f["invariant"] == 7 for f in findings)
        main = next((q for q in r.get("queues", []) if q["name"] == "main"), {})
        past_limit = len(main.get("nodes") or []) > (main.get("node_limit") or 1 << 16)
        if os.environ.get("LARGE_DELETE_KEEP") == "1" and (trimmed or past_limit):
            kept = os.path.join(os.path.dirname(out), f"{os.path.basename(out)}-{xid}.img")
            sh("cp", "-c", img, kept)
            sh("gzip", "-9", kept)
        with open(os.path.join(out, f"xid-{xid}.json"), "w") as f:
            json.dump(r, f, indent=1)
        previous = img
    russet = os.path.join(bins, "russet")
    first, last = images[min(images)], images[max(images)]
    cs = sh(russet, "census", "--json", first, last, check=False)
    try:
        whole = summarize(json.loads(cs.stdout))
    except ValueError:
        whole = {"error": (cs.stdout + cs.stderr)[-4000:]}
    with open(os.path.join(out, "whole.json"), "w") as f:
        json.dump(whole, f, indent=1)
    for name in os.listdir(out):
        if name.endswith(".img"):
            os.remove(os.path.join(out, name))


def main():
    run, layout, bins = os.path.abspath(sys.argv[1]), sys.argv[2], os.path.abspath(sys.argv[3])
    os.makedirs(run, exist_ok=True)
    base, info = prepare(run, layout)
    with open(os.path.join(run, "prepare.json"), "w") as f:
        json.dump(info, f, indent=1)
    for case in ("closed", "open"):
        out, steps = capture(run, base, case, info["file_size"])
        with open(os.path.join(out, "steps.json"), "w") as f:
            json.dump(steps, f, indent=1)
        recover(out, steps, bins)
        examine(out, steps, bins)
    if os.environ.get("LARGE_DELETE_KEEP") == "1":
        sh("gzip", "-1", "-k", base)
    os.remove(base)


main()
