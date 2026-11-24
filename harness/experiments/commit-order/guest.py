#!/usr/bin/env python3
"""guest.py <run dir> [--trace]: the guest's half of the commit-order experiment.

Makes a 40 MiB raw image with one plain volume, attached from a backing file, and copies the
backing file (`cp -c`) after each step into <run dir>:

  step-format.img     after newfs_apfs, before the first mount
  step-mount.img      after mounting read-write
  step-01 .. step-30  after writing one small file and calling F_FULLFSYNC on it
  step-unmount.img    after a clean unmount
  step-detach.img     after detaching the image

With --trace, `fs_usage` runs as root throughout and its lines for the container's devices,
the backing file and every fsync-like call go to trace.txt. steps.tsv records the wall-clock
start and end of each step, to place trace lines in steps. Runs as the harness account,
which has passwordless sudo.
"""
import fcntl
import json
import os
import plistlib
import re
import subprocess
import sys
import time

STEPS = 30


def sh(*args, **kw):
    return subprocess.run(args, check=True, capture_output=True, text=True, **kw).stdout


def stamp():
    t = time.time()
    return time.strftime("%H:%M:%S", time.localtime(t)) + f".{int(t % 1 * 1e6):06d}"


def main():
    run = os.path.abspath(sys.argv[1])
    trace = "--trace" in sys.argv[2:]
    os.makedirs(run, exist_ok=True)
    os.chdir(run)
    backing = os.path.join(run, "backing.img")
    sh("mkfile", "-n", "40m", backing)
    out = sh("hdiutil", "attach", "-nobrowse", "-nomount",
             "-imagekey", "diskimage-class=CRawDiskImage", backing)
    store = out.split()[0].removeprefix("/dev/")
    sh("sudo", "newfs_apfs", "-v", "Vol", f"/dev/{store}")
    apfs = plistlib.loads(sh("diskutil", "apfs", "list", "-plist").encode())
    container = next(c for c in apfs["Containers"]
                     if any(p["DeviceIdentifier"] == store for p in c["PhysicalStores"]))
    cdev = container["ContainerReference"]
    volume = container["Volumes"][0]["DeviceIdentifier"]
    info = {"store": store, "container": cdev, "volume": volume, "trace": trace}

    tracer = None
    if trace:
        # fs_usage's own filter takes pids, not devices; keep the lines that matter.
        pattern = rf"/dev/({store}|{cdev}|{volume})\b|backing\.img|FULLFSYNC|BARRIERFSYNC|fsync|sync"
        tracer = subprocess.Popen(
            f"sudo fs_usage -w | grep --line-buffered -E '{pattern}' > trace.txt",
            shell=True, start_new_session=True)
        time.sleep(3)

    steps = open("steps.tsv", "w")

    def step(name, action):
        begin = stamp()
        action()
        end = stamp()
        sh("cp", "-c", backing, f"step-{name}.img")
        steps.write(f"{name}\t{begin}\t{end}\t{stamp()}\n")
        steps.flush()

    step("format", lambda: None)
    mnt = os.path.join(run, "mnt")
    os.makedirs(mnt, exist_ok=True)
    step("mount", lambda: sh("diskutil", "mount", "nobrowse", "-mountPoint", mnt, volume))

    def write(i):
        fd = os.open(os.path.join(mnt, f"f{i:02d}"), os.O_WRONLY | os.O_CREAT, 0o644)
        os.write(fd, f"file {i}\n".encode())
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
        os.close(fd)

    for i in range(1, STEPS + 1):
        step(f"{i:02d}", lambda i=i: write(i))
    step("unmount", lambda: sh("diskutil", "unmount", mnt))
    step("detach", lambda: sh("hdiutil", "detach", f"/dev/{store}"))
    steps.close()

    if tracer:
        time.sleep(2)
        subprocess.run(["sudo", "pkill", "-INT", "-x", "fs_usage"])
        tracer.wait()
    os.remove(backing)
    with open("info.json", "w") as f:
        json.dump(info, f, indent=1)


main()
