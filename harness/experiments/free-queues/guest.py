#!/usr/bin/env python3
"""guest.py <run dir> <size> <workload> <count> [<copy every> [<pause>]]: the guest's half of
the free-queue experiment.

Makes a raw image of <size> (for mkfile, such as 40m or 1200m) with one plain volume, mounts
it read-write, and runs one workload, cloning the backing file (`cp -c`) into <run dir> after
each commit it asks for (or after every <copy every>-th), sleeping <pause> seconds after
each step:

  churn       <count> times: create a 1 MiB file and F_FULLFSYNC it (copy c-NNNN), then
              delete it and F_FULLFSYNC the root directory (copy d-NNNN)
  fill-churn  first fill the volume to 95% with one file (copy fill); then, while a 1 MiB
              file does not fit, shrink the filler by 256 KiB (copies s-NN); then churn
  create      <count> times: create a 16-byte file and F_FULLFSYNC it (copy n-NNNN)

then unmounts (copy unmount). steps.tsv lists every step: name, whether it was copied, the
error if the step failed (a failed write, such as ENOSPC, is recorded and the run goes on),
and statfs's free and available blocks after it. File data is a constant byte, so the
clones compress to almost nothing.
"""
import errno
import fcntl
import os
import plistlib
import subprocess
import sys
import time

MIB = 1 << 20


def sh(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def main():
    run, size, workload, count = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
    every = int(sys.argv[5]) if len(sys.argv) > 5 else 1
    pause = float(sys.argv[6]) if len(sys.argv) > 6 else 0.0
    run = os.path.abspath(run)
    os.makedirs(run, exist_ok=True)
    os.chdir(run)
    backing = os.path.join(run, "backing.img")
    sh("mkfile", "-n", size, backing)
    store = sh("hdiutil", "attach", "-nobrowse", "-nomount",
               "-imagekey", "diskimage-class=CRawDiskImage", backing).split()[0][5:]
    sh("sudo", "newfs_apfs", "-v", "Vol", f"/dev/{store}")
    apfs = plistlib.loads(sh("diskutil", "apfs", "list", "-plist").encode())
    container = next(c for c in apfs["Containers"]
                     if any(p["DeviceIdentifier"] == store for p in c["PhysicalStores"]))
    volume = container["Volumes"][0]["DeviceIdentifier"]
    mnt = os.path.join(run, "mnt")
    os.makedirs(mnt, exist_ok=True)
    sh("diskutil", "mount", "nobrowse", "-mountPoint", mnt, volume)

    steps = open("steps.tsv", "w")
    n = 0

    def done(name, error=""):
        nonlocal n
        n += 1
        copied = n % every == 0 or name in ("fill", "unmount") or name.startswith("s-")
        if copied:
            sh("cp", "-c", backing, f"{name}.img")
        st = os.statvfs(mnt) if name != "unmount" else None
        free = f"{st.f_bfree}\t{st.f_bavail}" if st else "\t"
        steps.write(f"{name}\t{int(copied)}\t{error}\t{free}\n")
        steps.flush()
        time.sleep(pause)

    def fullfsync(path, flags=os.O_RDONLY):
        fd = os.open(path, flags)
        try:
            fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
        finally:
            os.close(fd)

    def write_file(path, length):
        """Writes length bytes and F_FULLFSYNCs them; returns an error name or ""."""
        try:
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
            try:
                left, chunk = length, b"\xa5" * min(length, MIB)
                while left:
                    left -= os.write(fd, chunk[:left])
                fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
            finally:
                os.close(fd)
            return ""
        except OSError as e:
            fullfsync(mnt)
            return errno.errorcode.get(e.errno, str(e.errno))

    if workload == "fill-churn":
        st = os.statvfs(mnt)
        keep = st.f_blocks * 5 // 100
        filler = (st.f_bavail - keep) * st.f_frsize
        filler_path = os.path.join(mnt, "filler")
        done("fill", write_file(filler_path, filler))
        probe = os.path.join(mnt, "churn")
        shrink = 0
        while write_file(probe, MIB) == "ENOSPC":
            shrink += 1
            filler -= 64 * st.f_frsize
            os.truncate(filler_path, filler)
            fullfsync(mnt)
            done(f"s-{shrink:02d}")
        os.unlink(probe)
        fullfsync(mnt)
        done("fitted")
        workload = "churn"
    for i in range(1, count + 1):
        if workload == "churn":
            path = os.path.join(mnt, "churn")
            done(f"c-{i:04d}", write_file(path, MIB))
            if os.path.exists(path):
                os.unlink(path)
            fullfsync(mnt)
            done(f"d-{i:04d}")
        elif workload == "create":
            done(f"n-{i:04d}", write_file(os.path.join(mnt, f"f{i:05d}"), 16))
        else:
            sys.exit(f"unknown workload {workload}")
    sh("diskutil", "unmount", mnt)
    done("unmount")
    sh("hdiutil", "detach", f"/dev/{store}")
    os.remove(backing)


main()
