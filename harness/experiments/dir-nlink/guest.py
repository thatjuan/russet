#!/usr/bin/env python3
"""guest.py <run dir>: what macOS reports as a directory's link count on APFS (#185).

Makes a 40 MiB raw image with one plain volume, mounts it read-write, and builds the
directories below, then prints, as JSON lines, each one's st_nlink from os.lstat and
from `stat -f %l`, with its numbers of files and subdirectories:

  empty        nothing in it
  files        three files
  subdirs      three empty subdirectories
  mixed        two files and two subdirectories, one of them holding a subdirectory
  moved-from   mixed's layout, after one subdirectory was renamed into moved-to
  moved-to     an empty directory, after it received that subdirectory
  linked       one file with a second hard link in the same directory

The volume's root and the same directories after an unmount and a mount are measured
too, so a cached answer would show.
"""
import json
import os
import plistlib
import subprocess
import sys


def sh(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def measure(root, label):
    rows = []
    for name in sorted(os.listdir(root)) + ["."]:
        path = os.path.join(root, name)
        if not os.path.isdir(path) or name.startswith(".") and name != ".":
            continue
        entries = os.listdir(path)
        dirs = [e for e in entries if os.path.isdir(os.path.join(path, e)) and not os.path.islink(os.path.join(path, e))]
        rows.append({"when": label, "dir": "(root)" if name == "." else name,
                     "nlink": os.lstat(path).st_nlink,
                     "stat_l": int(sh("stat", "-f", "%l", path)),
                     "entries": len(entries), "subdirs": len(dirs)})
    return rows


def main():
    run = os.path.abspath(sys.argv[1])
    os.makedirs(run, exist_ok=True)
    img = os.path.join(run, "nlink.img")
    sh("mkfile", "-n", "40m", img)
    store = sh("hdiutil", "attach", "-nobrowse", "-nomount", "-imagekey",
               "diskimage-class=CRawDiskImage", img).split()[0][5:]
    sh("sudo", "newfs_apfs", "-v", "Vol", f"/dev/{store}")
    apfs = plistlib.loads(sh("diskutil", "apfs", "list", "-plist").encode())
    container = next(c for c in apfs["Containers"]
                     if any(p["DeviceIdentifier"] == store for p in c["PhysicalStores"]))
    volume = container["Volumes"][0]["DeviceIdentifier"]
    mnt = os.path.join(run, "mnt")
    os.makedirs(mnt, exist_ok=True)
    sh("diskutil", "mount", "nobrowse", "-mountPoint", mnt, volume)
    base = os.path.join(mnt, "t")
    sh("sudo", "mkdir", base)
    sh("sudo", "chown", str(os.getuid()), base)
    for d in ("empty", "files", "subdirs", "mixed", "moved-from", "moved-to", "linked"):
        os.mkdir(os.path.join(base, d))
    for i in range(3):
        open(os.path.join(base, "files", f"f{i}"), "w").close()
        os.mkdir(os.path.join(base, "subdirs", f"d{i}"))
    for d in ("mixed", "moved-from"):
        for i in range(2):
            open(os.path.join(base, d, f"f{i}"), "w").close()
            os.mkdir(os.path.join(base, d, f"d{i}"))
        os.mkdir(os.path.join(base, d, "d0", "inner"))
    os.rename(os.path.join(base, "moved-from", "d1"), os.path.join(base, "moved-to", "d1"))
    open(os.path.join(base, "linked", "a"), "w").close()
    os.link(os.path.join(base, "linked", "a"), os.path.join(base, "linked", "b"))
    rows = measure(base, "mounted")
    rows.append({"when": "mounted", "dir": "(volume root)", "nlink": os.lstat(mnt).st_nlink,
                 "stat_l": int(sh("stat", "-f", "%l", mnt)),
                 "entries": len(os.listdir(mnt)),
                 "subdirs": sum(os.path.isdir(os.path.join(mnt, e)) for e in os.listdir(mnt))})
    sh("diskutil", "unmount", mnt)
    sh("diskutil", "mount", "nobrowse", "-mountPoint", mnt, volume)
    rows += measure(base, "remounted")
    sh("diskutil", "unmount", mnt)
    sh("hdiutil", "detach", f"/dev/{store}")
    os.remove(img)
    for r in rows:
        print(json.dumps(r))


main()
