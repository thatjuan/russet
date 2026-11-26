#!/usr/bin/env python3
"""Apply a sequence of russet-model operations to a mounted volume on macOS.

    apply-ops.py <mount point> <ops.jsonl>

Each line of ops.jsonl is one `russet_model::Op` (`Op::to_line`). Paths are relative to
the mount point; nothing follows a final symlink. File and attribute contents are
`content::data(seed, len)`, regenerated here. Prints one line per op: `ok`, or the errno
name the call raised. `remount` is skipped, and so is, on main-mac as a host, a chmod that
would leave a directory unreadable to its owner. A chown follows Linux's rule, which the
model has: the set-user-ID bit, and set-group-ID with group execute, go from anything but
a directory, whoever calls. New directories also get Linux's set-group-ID inheritance.
Standard library only; macOS only.
"""

import ctypes
import errno
import json
import os
import socket
import stat
import sys

GOLDEN = 0x9E3779B97F4A7C15
MASK = (1 << 64) - 1
XATTR_NOFOLLOW = 0x0001

_libc = ctypes.CDLL(None, use_errno=True)
_libc.setxattr.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_uint32, ctypes.c_int]
_libc.removexattr.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]


def splitmix64(x):
    x = (x + GOLDEN) & MASK
    x = ((x ^ (x >> 30)) * 0xBF58476D1CE4E5B9) & MASK
    x = ((x ^ (x >> 27)) * 0x94D049BB133111EB) & MASK
    return x ^ (x >> 31)


def data(seed, length):
    """russet_model::content::data."""
    out = bytearray()
    word = 0
    while len(out) < length:
        word = (word + 1) & MASK
        block = splitmix64(seed ^ ((word * GOLDEN) & MASK))
        out += block.to_bytes(8, "little")[: min(8, length - len(out))]
    return bytes(out)


def check(rc, path):
    if rc != 0:
        e = ctypes.get_errno()
        raise OSError(e, os.strerror(e), path)


def apply(root, op):
    p = lambda key: os.path.join(root, op[key])
    kind = op["op"]
    if kind == "create":
        os.close(os.open(p("path"), os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, op["mode"]))
    elif kind == "mkdir":
        path = p("path")
        os.mkdir(path, op["mode"])
        # APFS takes the parent's group but leaves its set-group-ID bit behind.
        parent_mode = os.stat(os.path.dirname(path)).st_mode
        if (parent_mode | op["mode"]) & stat.S_ISGID:
            mode = stat.S_IMODE(os.lstat(path).st_mode)
            if not mode & stat.S_ISGID:
                os.chmod(path, mode | stat.S_ISGID, follow_symlinks=False)
    elif kind == "symlink":
        os.symlink(op["target"], p("path"))
    elif kind == "mknod":
        node, mode = op["kind"], op["mode"]
        if node == "socket":
            # A bound socket takes its mode from the umask; set it as asked. It binds by
            # its name from its directory, since a socket's path is limited to 104 bytes.
            sock, here = socket.socket(socket.AF_UNIX), os.getcwd()
            try:
                os.chdir(os.path.dirname(p("path")) or root)
                sock.bind(os.path.basename(p("path")))
            finally:
                sock.close()
                os.chdir(here)
            os.chmod(p("path"), mode, follow_symlinks=False)
        else:
            types = {"fifo": stat.S_IFIFO, "chardev": stat.S_IFCHR, "blockdev": stat.S_IFBLK}
            os.mknod(p("path"), types[node] | mode,
                     os.makedev(op.get("major", 0), op.get("minor", 0)))
    elif kind in ("write", "truncate"):
        fd = os.open(p("path"), os.O_WRONLY | os.O_NOFOLLOW)
        try:
            if kind == "write":
                os.pwrite(fd, data(op["seed"], op["len"]), op["offset"])
            else:
                os.ftruncate(fd, op["size"])
        finally:
            os.close(fd)
    elif kind == "setxattr":
        value = data(op["seed"], op["len"])
        check(_libc.setxattr(os.fsencode(p("path")), op["name"].encode(), value, len(value), 0, XATTR_NOFOLLOW), op["path"])
    elif kind == "removexattr":
        check(_libc.removexattr(os.fsencode(p("path")), op["name"].encode(), XATTR_NOFOLLOW), op["path"])
    elif kind == "chmod":
        # On main-mac as a host the walk runs as the user, who could no longer list or
        # enter a directory left without u+rx; there such a chmod is skipped.
        if os.environ.get("RUSSET_HOST") and op["mode"] & 0o500 != 0o500 and os.path.isdir(p("path")) and not os.path.islink(p("path")):
            return "skipped"
        os.chmod(p("path"), op["mode"], follow_symlinks=False)
    elif kind == "utimens":
        os.utime(p("path"), ns=(op["atime_ns"], op["mtime_ns"]), follow_symlinks=False)
    elif kind == "chown":
        st = os.lstat(p("path"))
        mode = st.st_mode & 0o7777
        kept = mode
        if not stat.S_ISDIR(st.st_mode):
            kept &= ~0o4000
            if kept & 0o2010 == 0o2010:
                kept &= ~0o2000
        uid, gid = op["uid"], op["gid"]
        if uid is not None or gid is not None:
            os.chown(p("path"), -1 if uid is None else uid, -1 if gid is None else gid, follow_symlinks=False)
        if not stat.S_ISLNK(st.st_mode) and os.lstat(p("path")).st_mode & 0o7777 != kept:
            os.chmod(p("path"), kept, follow_symlinks=False)
    elif kind == "rename":
        os.rename(p("from"), p("to"))
    elif kind == "unlink":
        os.unlink(p("path"))
    elif kind == "rmdir":
        os.rmdir(p("path"))
    elif kind == "link":
        os.link(p("from"), p("to"), follow_symlinks=False)
    elif kind == "fsync":
        fd = os.open(p("path"), os.O_RDONLY | os.O_NOFOLLOW)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    elif kind == "commit":
        os.sync()
    elif kind == "remount":
        return "skipped"
    else:
        raise ValueError(f"unknown op {kind}")
    return "ok"


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__.strip().splitlines()[2].strip())
    root = sys.argv[1]
    os.umask(0)
    with open(sys.argv[2]) as f:
        for line in f:
            if not line.strip():
                continue
            try:
                result = apply(root, json.loads(line))
            except OSError as e:
                result = errno.errorcode.get(e.errno, str(e.errno))
            print(result, flush=True)


if __name__ == "__main__":
    main()
