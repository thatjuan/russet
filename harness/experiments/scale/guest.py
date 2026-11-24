#!/usr/bin/env python3
"""guest.py <run dir> <job>: the guest's half of the scale experiment (issue 51). Images are
sparse raw files with one plain volume, formatted with newfs_apfs, attached from a backing
file. Every copy is a clone (`cp -c`), so it costs only the blocks it holds.

  format <size>...  for each size (gigabytes or terabytes, such as 20g or 8t): format, mount, write
                    one small file, F_FULLFSYNC, unmount; copy fmt-<size>.img
  cibs              on 20 GiB: write a small file (copy cib-0); preallocate a 16 GiB file
                    with F_PREALLOCATE, so that later allocations land in chunks served by
                    the second chunk-info block (copy cib-1); write a small file there
                    (copy cib-2); delete the big file (copy cib-3); unmount (copy cib-4)
  fill              on 4 GiB: write 400 MiB files until the volume is full, F_FULLFSYNC
                    and copy after each (fill-NN), then delete every other file (copy
                    fill-del) and unmount (copy fill-end)
  end               on 8 TiB: preallocate a file of all but 64 GiB of the free space
                    (copy end-1), write a 1 MiB file (copy end-2), unmount (copy end-3)

steps.tsv lists each step with its duration and any error.
"""
import errno
import fcntl
import os
import plistlib
import struct
import subprocess
import sys
import time

MIB = 1 << 20


def sh(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


class Image:
    def __init__(self, run, name, size):
        self.backing = os.path.join(run, f"{name}.backing")
        # A sparse file of the size; mkfile has no suffix for terabytes.
        with open(self.backing, "wb") as f:
            f.truncate(int(size[:-1]) << {"g": 30, "t": 40}[size[-1]])
        self.store = sh("hdiutil", "attach", "-nobrowse", "-nomount", "-imagekey",
                        "diskimage-class=CRawDiskImage", self.backing).split()[0][5:]
        sh("sudo", "newfs_apfs", "-v", "Vol", f"/dev/{self.store}")
        apfs = plistlib.loads(sh("diskutil", "apfs", "list", "-plist").encode())
        c = next(c for c in apfs["Containers"]
                 if any(p["DeviceIdentifier"] == self.store for p in c["PhysicalStores"]))
        self.volume = c["Volumes"][0]["DeviceIdentifier"]
        self.mnt = os.path.join(run, f"{name}.mnt")
        os.makedirs(self.mnt, exist_ok=True)
        sh("diskutil", "mount", "nobrowse", "-mountPoint", self.mnt, self.volume)

    def copy(self, run, name):
        sh("cp", "-c", self.backing, os.path.join(run, f"{name}.img"))

    def unmount(self):
        sh("diskutil", "unmount", self.mnt)

    def detach(self):
        sh("hdiutil", "detach", f"/dev/{self.store}")
        os.remove(self.backing)


def write(path, length, byte=b"\x5a"):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
    try:
        chunk = byte * min(length, 8 * MIB)
        left = length
        while left:
            left -= os.write(fd, chunk[:left])
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
    finally:
        os.close(fd)


def preallocate(path, length):
    """F_PREALLOCATE with F_ALLOCATEALL: the blocks are allocated and not written."""
    fd = os.open(path, os.O_WRONLY | os.O_CREAT, 0o644)
    try:
        # fstore_t: fst_flags, fst_posmode, fst_offset, fst_length, fst_bytesalloc
        F_ALLOCATEALL, F_PEOFPOSMODE = 0x4, 3
        store = struct.pack("IiqqQ", F_ALLOCATEALL, F_PEOFPOSMODE, 0, length, 0)
        # Python's fcntl module does not always name F_PREALLOCATE (42 in <sys/fcntl.h>).
        got = fcntl.fcntl(fd, getattr(fcntl, "F_PREALLOCATE", 42), store)
        allocated = struct.unpack("IiqqQ", got)[4]
        os.ftruncate(fd, allocated)
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
        return allocated
    finally:
        os.close(fd)


def fullfsync(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
    finally:
        os.close(fd)


def main():
    run, job, sizes = os.path.abspath(sys.argv[1]), sys.argv[2], sys.argv[3:]
    os.makedirs(run, exist_ok=True)
    steps = open(os.path.join(run, "steps.tsv"), "a")

    def step(name, action):
        t = time.time()
        try:
            note = action()
            err = ""
        except OSError as e:
            note, err = None, errno.errorcode.get(e.errno, str(e))
        steps.write(f"{job}\t{name}\t{time.time() - t:.1f}\t{err}\t{note if note is not None else ''}\n")
        steps.flush()

    if job == "format":
        for size in sizes:
            img = Image(run, f"fmt-{size}", size)
            step(f"write-{size}", lambda: write(os.path.join(img.mnt, "small"), 5000))
            step(f"unmount-{size}", img.unmount)
            img.copy(run, f"fmt-{size}")
            img.detach()
    elif job == "cibs":
        img = Image(run, "cib", "20g")
        step("small-0", lambda: write(os.path.join(img.mnt, "a"), 5000))
        img.copy(run, "cib-0")
        step("prealloc", lambda: preallocate(os.path.join(img.mnt, "big"), 16 << 30))
        img.copy(run, "cib-1")
        step("small-2", lambda: write(os.path.join(img.mnt, "b"), MIB))
        img.copy(run, "cib-2")
        step("delete-big", lambda: (os.unlink(os.path.join(img.mnt, "big")), fullfsync(img.mnt)))
        img.copy(run, "cib-3")
        step("unmount", img.unmount)
        img.copy(run, "cib-4")
        img.detach()
    elif job == "fill":
        img = Image(run, "fill", "4g")
        img.copy(run, "fill-00")
        i = 0
        while True:
            i += 1
            path = os.path.join(img.mnt, f"f{i:02d}")
            step(f"fill-{i:02d}", lambda: write(path, 400 * MIB, bytes([i])))
            img.copy(run, f"fill-{i:02d}")
            if not os.path.exists(path) or os.path.getsize(path) < 400 * MIB or i >= 12:
                break
        for j in range(1, i + 1, 2):
            p = os.path.join(img.mnt, f"f{j:02d}")
            if os.path.exists(p):
                os.unlink(p)
        step("delete-odd", lambda: fullfsync(img.mnt))
        img.copy(run, "fill-del")
        step("unmount", img.unmount)
        img.copy(run, "fill-end")
        img.detach()
    elif job == "end":
        img = Image(run, "end", "8t")
        st = os.statvfs(img.mnt)
        want = st.f_bavail * st.f_frsize - (64 << 30)
        step("prealloc", lambda: preallocate(os.path.join(img.mnt, "big"), want))
        img.copy(run, "end-1")
        step("write", lambda: write(os.path.join(img.mnt, "tail"), MIB))
        img.copy(run, "end-2")
        step("unmount", img.unmount)
        img.copy(run, "end-3")
        img.detach()
    else:
        sys.exit(f"unknown job {job}")


main()
