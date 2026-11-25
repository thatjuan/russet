#!/usr/bin/env python3
"""analyze.py <work dir> <vm> <output prefix>: summarize one VM's acceptance run.

For each variant (and the file-events one): what `accept` committed and `russet check` said
of it; fsck_apfs's verdict and the lines it printed about problems, before and after macOS
wrote; whether macOS mounted it and listed our file; and, from the image macOS left, what
`russet check` says, which of the main-queue blocks our commits queued are still queued,
and whether a read-only `russet mount` reads our file. Writes <output prefix>.json and .txt.
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))
BIN = os.path.join(ROOT, "target/debug")
VARIANTS = ["base", "noblock0", "nostamp", "many", "split", "single", "empty", "emptied", "events", "events-control"]


def read(p, default=""):
    try:
        return open(p, errors="replace").read()
    except FileNotFoundError:
        return default


def run(*args):
    p = subprocess.run(args, capture_output=True, text=True)
    return p.returncode, p.stdout + p.stderr


def fsck(d, n):
    text = read(os.path.join(d, f"fsck{n}.txt"))
    return {
        "status": read(os.path.join(d, f"fsck{n}.status"), "-").strip(),
        "verdict": [l.strip() for l in text.splitlines() if "appears to be OK" in l
                    or "could not be verified" in l or "corrupt" in l],
        "notes": [l.strip() for l in text.splitlines()
                  if re.search(r"warning|error|invalid|incorrect|orphan", l, re.I)
                  and "newer than" not in l and "overallocation repairs" not in l],
    }


def main_queue(img):
    code, out = run(os.path.join(BIN, "probe"), "spaceman", img)
    if code:
        return None
    d = json.loads(out)
    q = d["queues"][1]
    return {"xid": d["xid"], "count": q["count"], "nodes": len(q.get("nodes", [])),
            "limit": q["node_limit"], "entries": q.get("entries", [])}


def our_file(img):
    """Reads /russet-accept and counts /split's entries through a read-only russet mount."""
    mnt = tempfile.mkdtemp(prefix="russet-accept-")
    try:
        code, out = run(os.path.join(BIN, "russet"), "mount", img, mnt)
        if code:
            return {"mount": out.strip()}
        for _ in range(50):
            if os.path.ismount(mnt):
                break
            time.sleep(0.1)
        got = {}
        p = os.path.join(mnt, "russet-accept")
        got["russet-accept"] = open(p, "rb").read().decode(errors="replace") if os.path.exists(p) else None
        s = os.path.join(mnt, "split")
        got["split entries"] = len(os.listdir(s)) if os.path.isdir(s) else None
        got["mac-new"] = os.path.exists(os.path.join(mnt, "mac-new"))
        return got
    finally:
        subprocess.run(["fusermount3", "-u", mnt], capture_output=True)
        os.rmdir(mnt)


def main():
    work, vm, prefix = sys.argv[1], sys.argv[2], sys.argv[3]
    rows = []
    for v in VARIANTS:
        d = os.path.join(work, vm, v)
        if v.startswith("events"):
            before_img = os.path.join(work, vm, f"{v}.img")
            accepted = read(os.path.join(work, vm, f"{v}.accept.txt"))
            checked = read(os.path.join(work, vm, f"{v}.check.txt"))
        else:
            before_img = os.path.join(work, "variants", f"{v}.img")
            accepted = read(os.path.join(work, "variants", f"{v}.accept.txt"))
            checked = read(os.path.join(work, "variants", f"{v}.check.txt"))
        ours = [int(x) for x in re.findall(r"^xid (\d+):", accepted, re.M)]
        after_img = os.path.join(d, "after.img")
        row = {"variant": v, "commits": len(ours), "xids": [min(ours), max(ours)] if ours else None,
               "check_before": checked.strip().splitlines()[-1:] if checked else None,
               "fsck_before": fsck(d, 1), "fsck_after": fsck(d, 2),
               "mount": read(os.path.join(d, "mount.txt")).strip()[:4000],
               "write": read(os.path.join(d, "write.txt")).strip()}
        qb = main_queue(before_img)
        if os.path.exists(after_img):
            code, out = run(os.path.join(BIN, "russet"), "check", after_img)
            row["check_after"] = out.strip().splitlines()[-1:]
            qa = main_queue(after_img)
            row["read_after"] = our_file(after_img)
        else:
            qa = None
        if qb and ours:
            mine = lambda q: sum(n for x, _, n in q["entries"] if x in ours)
            row["queue_before"] = {"xid": qb["xid"], "count": qb["count"], "nodes": qb["nodes"],
                                   "limit": qb["limit"], "ours": mine(qb)}
            if qa:
                row["queue_after"] = {"xid": qa["xid"], "count": qa["count"], "nodes": qa["nodes"],
                                      "ours_still_queued": mine(qa)}
        if v.startswith("events"):
            row["events"] = read(os.path.join(d, "events.txt")).strip()
            log = read(os.path.join(d, "log.txt"))
            row["log"] = [l for l in log.splitlines()
                          if re.search(r"gap|rescan|error|fail|corrupt|scan|uuid|discard|purge", l, re.I)][:60]
        rows.append(row)
    json.dump(rows, open(prefix + ".json", "w"), indent=1)

    out = [f"{vm}: acceptance variants of plain-ci", ""]
    for r in rows:
        fb, fa = r["fsck_before"], r["fsck_after"]
        out.append(f"== {r['variant']}: {r['commits']} commits, xids {r['xids']}")
        out.append(f"  russet check before: {r['check_before']}")
        out.append(f"  fsck before: status {fb['status']} {fb['verdict']}")
        out += [f"    {n}" for n in fb["notes"]]
        listed = "russet-accept" in r["mount"]
        split = re.search(r"--- /split\n\s*(\d+)", r["mount"])
        out.append(f"  mounted: {'mounted at' in r['mount']}, russet-accept listed: {listed}"
                   + (f", /split entries: {split.group(1)}" if split else ""))
        out.append(f"  macOS wrote: {'; '.join(l for l in r['write'].splitlines() if l)[:300]}")
        out.append(f"  fsck after: status {fa['status']} {fa['verdict']}")
        out += [f"    {n}" for n in fa["notes"]]
        out.append(f"  russet check after: {r.get('check_after')}")
        out.append(f"  main queue before: {r.get('queue_before')}")
        out.append(f"  main queue after: {r.get('queue_after')}")
        out.append(f"  read after: {r.get('read_after')}")
        if r["variant"].startswith("events"):
            out.append("  events:")
            out += [f"    {l}" for l in r["events"].splitlines()]
            out.append("  log lines:")
            out += [f"    {l[:200]}" for l in r["log"]]
        out.append("")
    open(prefix + ".txt", "w").write("\n".join(out) + "\n")
    print("\n".join(out))


main()
