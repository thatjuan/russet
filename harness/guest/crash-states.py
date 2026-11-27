#!/usr/bin/env python3
"""crash-states.py <template.img> <states.bin> <container offset> [<passphrase>]: check
each crash state of states.bin on macOS, for harness/crash-macos.sh (#71). With a
passphrase the volume is encrypted, and each state is unlocked with it before fsck_apfs,
which does not lock it again; fsck_apfs runs without -F, as on every encrypted volume.

states.bin is what `opfuzz crash-sample` writes: "RCS1", then for each state its id and
block count (little-endian u32) and each block as a byte offset (little-endian u64) and
4096 bytes. One working copy of the template takes each state's blocks in turn; it is
attached read-only, checked with fsck.sh (fsck_apfs -n -W -l), its first volume mounted
read-only and walked with manifest.py, then detached, and the template's blocks are put
back. Writes ~/out/crash/<id>.manifest.json and ~/out/crash/results.jsonl, one line per
state: its id, fsck_apfs's exit status and last lines, and whether it mounted.
Standard library only.
"""

import json
import os
import shutil
import struct
import subprocess
import sys
import time

here = os.path.dirname(os.path.abspath(__file__))
template, bundle, offset = sys.argv[1], sys.argv[2], sys.argv[3]
passphrase = sys.argv[4] if len(sys.argv) > 4 else None
out = os.path.join(os.environ["HOME"], "out", "crash")
os.makedirs(out, exist_ok=True)
work = os.path.join(os.path.dirname(template), "crash-work.img")
# A clone shares the template's blocks, holes included, so a sparse 2 TB template costs
# nothing to copy; copyfile would fill its holes.
if subprocess.run(["cp", "-c", template, work]).returncode != 0:
    shutil.copyfile(template, work)


def states():
    with open(bundle, "rb") as f:
        if f.read(4) != b"RCS1":
            sys.exit("crash-states.py: not a crash state bundle")
        while head := f.read(8):
            sid, count = struct.unpack("<II", head)
            blocks = []
            for _ in range(count):
                (at,) = struct.unpack("<Q", f.read(8))
                blocks.append((at, f.read(4096)))
            yield sid, blocks


def run(*args):
    return subprocess.run(args, capture_output=True, text=True)


def tail(text, n=6):
    return "\n".join(text.strip().splitlines()[-n:])


with open(template, "rb") as t, open(work, "r+b") as w, open(os.path.join(out, "results.jsonl"), "w") as results:
    for sid, blocks in states():
        start = time.time()
        for at, data in blocks:
            w.seek(at)
            w.write(data)
        w.flush()
        os.fsync(w.fileno())
        result = {"id": sid}
        attach = run(os.path.join(here, "attach.sh"), "-r", work)
        if attach.returncode != 0:
            result["error"] = "attach: " + tail(attach.stderr)
        else:
            container = attach.stdout.strip()
            if passphrase:
                unlock = run("diskutil", "apfs", "unlockVolume", container + "s1", "-user", "disk",
                             "-passphrase", passphrase, "-nomount")
                result["unlocked"] = unlock.returncode == 0
                if unlock.returncode != 0:
                    result["error"] = "unlock: " + tail(unlock.stdout + unlock.stderr)
            fsck = run(os.path.join(here, "fsck.sh"), container)
            result["fsck"] = fsck.returncode
            result["fsck_tail"] = tail(fsck.stdout)
            if fsck.returncode != 0:
                result["fsck_errors"] = [
                    line for line in fsck.stdout.splitlines()
                    if line.startswith(("error", "warning")) or "invalid" in line
                ]
            mount = run(os.path.join(here, "mount.sh"), container + "s1")
            result["mounted"] = mount.returncode == 0
            if mount.returncode == 0:
                manifest = run(
                    "python3", os.path.join(here, "manifest.py"), "--image", "crash",
                    "--root", mount.stdout.strip(), "--device", container + "s1",
                    "--container-offset", offset,
                    *(["--passphrase", passphrase] if passphrase else []),
                    "-o", os.path.join(out, f"{sid}.manifest.json"),
                )
                if manifest.returncode != 0:
                    result["error"] = "manifest: " + tail(manifest.stderr)
            else:
                result["error"] = "mount: " + tail(mount.stderr)
            run(os.path.join(here, "detach.sh"), work)
        for at, _ in blocks:
            t.seek(at)
            w.seek(at)
            w.write(t.read(4096))
        result["seconds"] = round(time.time() - start, 2)
        results.write(json.dumps(result) + "\n")
        results.flush()
os.remove(work)
