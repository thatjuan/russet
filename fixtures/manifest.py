#!/usr/bin/env python3
"""Walk a mounted volume and write its manifest as JSON.

    manifest.py --image NAME --root MOUNT --device diskNsM --container-offset N
                [--passphrase P] [--snapshot NAME] -o OUT.json

Mount the volume read-only with the "owners" option first, so that uid and gid
are the stored values and nothing changes while it is walked. Each entry records
what macOS reports through stat, readlink, listxattr and getxattr; file hashes are
of the content as read (decompressed). Each entry also records what looking its name
up in its other case and in its other normalisation form finds. Standard library
only; macOS only.
"""

import argparse
import errno
import ctypes
import functools
import hashlib
import json
import os
import plistlib
import stat
import struct
import subprocess
import unicodedata

XATTR_NOFOLLOW = 0x0001
XATTR_SHOWCOMPRESSION = 0x0020
DECMPFS = "com.apple.decmpfs"

_libc = ctypes.CDLL(None, use_errno=True)
_libc.listxattr.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int]
_libc.listxattr.restype = ctypes.c_ssize_t
_libc.getxattr.argtypes = [
    ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t,
    ctypes.c_uint32, ctypes.c_int,
]
_libc.getxattr.restype = ctypes.c_ssize_t
_libc.lstat.argtypes = [ctypes.c_char_p, ctypes.c_void_p]
_libc.readlink.argtypes = [ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t]
_libc.readlink.restype = ctypes.c_ssize_t

# struct stat on 64-bit macOS: four struct timespec (atime, mtime, ctime, birthtime)
# from byte 32, each two int64; st_flags is a uint32 at byte 116.
STAT_SIZE = 144
TIMES_OFFSET = 32


def _check(n, path):
    if n < 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err), path)
    return n


def listxattr(path, options=XATTR_NOFOLLOW):
    """Attribute names. Without XATTR_SHOWCOMPRESSION, macOS hides com.apple.decmpfs
    and, on compressed files, com.apple.ResourceFork."""
    p = os.fsencode(path)
    size = _check(_libc.listxattr(p, None, 0, options), path)
    buf = ctypes.create_string_buffer(size)
    size = _check(_libc.listxattr(p, buf, size, options), path)
    return [n.decode() for n in buf.raw[:size].split(b"\0") if n]


def getxattr(path, name, options=XATTR_NOFOLLOW):
    """An attribute's value, or None if the file has no such attribute."""
    p, n = os.fsencode(path), name.encode()
    size = _libc.getxattr(p, n, None, 0, 0, options)
    if size < 0:
        if ctypes.get_errno() == 93:  # ENOATTR
            return None
        _check(size, path)
    buf = ctypes.create_string_buffer(size)
    size = _check(_libc.getxattr(p, n, buf, size, 0, options), path)
    return buf.raw[:size]


def decmpfs_type(path):
    """compression_type from the decmpfs header: magic 'fpmc', then a u32 LE."""
    header = getxattr(path, DECMPFS, XATTR_NOFOLLOW | XATTR_SHOWCOMPRESSION)
    if header is None:
        return None
    magic, kind = struct.unpack_from("<4sI", header)
    if magic != b"fpmc":
        raise ValueError(f"{path}: bad decmpfs magic {magic!r}")
    return kind


def times_ns(path, st):
    """atime, mtime, ctime and birthtime in nanoseconds. os.lstat gives birthtime only
    as a float, so read struct stat itself; mtime must agree with os.lstat."""
    buf = ctypes.create_string_buffer(STAT_SIZE)
    _check(_libc.lstat(os.fsencode(path), buf), path)
    fields = struct.unpack_from("<8q", buf.raw, TIMES_OFFSET)
    times = [sec * 1_000_000_000 + nsec for sec, nsec in zip(fields[::2], fields[1::2])]
    if times[1] != st.st_mtime_ns:
        raise ValueError(f"{path}: struct stat layout mismatch")
    return times


def other_case(name):
    """The name in upper case, or in lower case if it is upper case already; None if
    neither differs. russet-model computes the same."""
    upper = name.upper()
    other = upper if upper != name else name.lower()
    return other if other != name else None


def other_form(name):
    """The name in NFD, or in NFC if it is NFD already; None if neither differs."""
    nfd = unicodedata.normalize("NFD", name)
    other = nfd if nfd != name else unicodedata.normalize("NFC", name)
    return other if other != name else None


@functools.cache
def names_by_inode(directory):
    """Each inode in the current directory, `directory` under the root, and the names
    that link to it there. `directory` is the cache's key."""
    names = {}
    for name in sorted(os.listdir(".")):
        names.setdefault(os.lstat(name).st_ino, []).append(name)
    return names


def lookup(rel, variant):
    """What the name `variant` finds in the directory of `rel`: the stored name of the
    entry, or None. Two names of one inode in one directory are told apart by the one
    spelled exactly as `variant`, then by comparing them with `variant` after NFD and
    case folding. On a case-sensitive volume two links such as `fifo` and `FIFO` fold
    alike, and only the exact name says which one the lookup found."""
    if variant is None:
        return None
    try:
        ino = os.lstat(variant).st_ino
    except FileNotFoundError:
        return {"name": variant, "found": None}
    except OSError as e:
        # A name whose other spelling is longer than a name may be finds nothing.
        if e.errno != errno.ENAMETOOLONG:
            raise
        return {"name": variant, "found": None}
    names = names_by_inode(os.path.dirname(rel))[ino]
    fold = lambda n: unicodedata.normalize("NFD", n).casefold()
    if variant in names:
        return {"name": variant, "found": variant}
    found = next((n for n in names if fold(n) == fold(variant)), names[0])
    return {"name": variant, "found": found}


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def readlink(path, size):
    """Read all target bytes, including embedded targets longer than macOS's PATH_MAX."""
    buf = ctypes.create_string_buffer(size + 1)
    length = _check(_libc.readlink(os.fsencode(path), buf, len(buf)), path)
    return os.fsdecode(buf.raw[:length])


def entry(rel):
    """The entry `rel` under the root, read through its name in the current directory,
    which is the directory of `rel`."""
    path = os.path.basename(rel)
    st = os.lstat(path)
    kind = {
        stat.S_IFREG: "file", stat.S_IFDIR: "dir", stat.S_IFLNK: "symlink", stat.S_IFIFO: "fifo",
        stat.S_IFSOCK: "socket", stat.S_IFCHR: "chardev", stat.S_IFBLK: "blockdev",
    }[stat.S_IFMT(st.st_mode)]
    target = readlink(path, st.st_size) if kind == "symlink" else None
    xattrs = {}
    try:
        names = listxattr(path)
    except PermissionError:
        # macOS refuses attributes on device nodes and sockets, which have none.
        if kind not in ("chardev", "blockdev", "socket", "fifo"):
            raise
        names = []
    for name in sorted(names):
        value = getxattr(path, name)
        if value is not None:
            xattrs[name] = {"size": len(value), "sha256": hashlib.sha256(value).hexdigest()}
    atime, mtime, ctime, btime = times_ns(path, st)
    name = path
    return {
        "path": rel,
        "type": kind,
        "mode": stat.S_IMODE(st.st_mode),
        "uid": st.st_uid,
        "gid": st.st_gid,
        "nlink": st.st_nlink,
        "inode": st.st_ino,
        # Files: data length. Symlinks: target length. Directories and FIFOs: null.
        "size": st.st_size if kind in ("file", "symlink") else None,
        "mtime_ns": mtime,
        "atime_ns": atime,
        "ctime_ns": ctime,
        "btime_ns": btime,
        "flags": st.st_flags,
        "sha256": sha256_file(path) if kind == "file" else None,
        "symlink_target": target,
        "decmpfs_type": decmpfs_type(path) if kind == "file" else None,
        "xattrs": xattrs,
        "other_case": lookup(rel, other_case(name)),
        "other_form": lookup(rel, other_form(name)),
        # A device node's major and minor numbers; no other entry has the key.
        **({"rdev": [os.major(st.st_rdev), os.minor(st.st_rdev)]}
           if kind in ("chardev", "blockdev") else {}),
    }


def walk(root):
    """The entry of every path under root except root itself, names as os.listdir
    returns them. It works in each directory in turn, entering it by its own name, so
    that no path it hands the system is longer than one name: a volume's paths can
    outgrow macOS's PATH_MAX of 1,024 bytes, as the stage 1 soak's do (#75)."""
    os.chdir(root)

    def visit(rel):
        try:
            names = os.listdir(".")
        except PermissionError:
            # Recorded, not descended into: the .fseventsd a read-write mount leaves to
            # root, when the walk runs as a user.
            return
        dirs = []
        for name in names:
            child = os.path.join(rel, name)
            found = entry(child)
            yield found
            if found["type"] == "dir":
                dirs.append(name)
        for name in dirs:
            try:
                os.chdir(name)
            except PermissionError:
                continue
            yield from visit(os.path.join(rel, name))
            os.chdir("..")

    yield from visit("")


def volume_info(device, passphrase):
    info = plistlib.loads(subprocess.run(
        ["diskutil", "info", "-plist", device], check=True, capture_output=True,
    ).stdout)
    return {
        "name": info["VolumeName"],
        "uuid": info["VolumeUUID"],
        "case_sensitive": info["FilesystemName"] == "Case-sensitive APFS",
        "encrypted": bool(info.get("FileVault")),
        "passphrase": passphrase,
    }


def macos_version():
    def sw_vers(flag):
        return subprocess.run(["sw_vers", flag], check=True, capture_output=True, text=True).stdout.strip()
    return f"{sw_vers('-productVersion')} ({sw_vers('-buildVersion')})"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--image", required=True)
    parser.add_argument("--root", required=True, help="mount point")
    parser.add_argument("--device", required=True, help="volume device, e.g. disk7s1")
    parser.add_argument("--container-offset", type=int, required=True)
    parser.add_argument("--passphrase")
    parser.add_argument("--snapshot", help="the snapshot mounted at --root, if not the live volume")
    parser.add_argument("-o", "--output", required=True)
    args = parser.parse_args()
    # The walk changes directory, so relative paths are taken from where it started.
    args.root, args.output = os.path.abspath(args.root), os.path.abspath(args.output)

    header = {
        "image": args.image,
        "macos": macos_version(),
        "container_offset": args.container_offset,
        "volume": volume_info(args.device, args.passphrase),
    }
    if args.snapshot:
        header["snapshot"] = args.snapshot
    entries = sorted(walk(args.root), key=lambda e: e["path"])
    # One entry per line keeps the file small and its diffs readable.
    with open(args.output, "w") as f:
        f.write("{\n")
        for key, value in header.items():
            f.write(f" {json.dumps(key)}: {json.dumps(value, ensure_ascii=True)},\n")
        f.write(' "entries": [\n')
        f.write(",\n".join("  " + json.dumps(e, ensure_ascii=True) for e in entries))
        f.write("\n ]\n}\n")


if __name__ == "__main__":
    main()
