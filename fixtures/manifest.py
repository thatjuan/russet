#!/usr/bin/env python3
"""Walk a mounted volume and write its manifest as JSON.

    manifest.py --image NAME --root MOUNT --device diskNsM --container-offset N
                [--passphrase P] [--snapshot NAME] -o OUT.json

Mount the volume read-only with the "owners" option first, so that uid and gid
are the stored values and nothing changes while it is walked. Each entry records
what macOS reports through stat, readlink, listxattr and getxattr; file hashes are
of the content as read (decompressed). Standard library only; macOS only.
"""

import argparse
import ctypes
import hashlib
import json
import os
import plistlib
import stat
import struct
import subprocess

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


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def entry(root, rel):
    path = os.path.join(root, rel)
    st = os.lstat(path)
    kind = {
        stat.S_IFREG: "file", stat.S_IFDIR: "dir", stat.S_IFLNK: "symlink", stat.S_IFIFO: "fifo",
    }[stat.S_IFMT(st.st_mode)]
    target = os.readlink(path) if kind == "symlink" else None
    xattrs = {}
    for name in sorted(listxattr(path)):
        value = getxattr(path, name)
        if value is not None:
            xattrs[name] = {"size": len(value), "sha256": hashlib.sha256(value).hexdigest()}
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
        "mtime_ns": st.st_mtime_ns,
        "sha256": sha256_file(path) if kind == "file" else None,
        "symlink_target": target,
        "decmpfs_type": decmpfs_type(path) if kind == "file" else None,
        "xattrs": xattrs,
    }


def walk(root):
    """Every path under root except root itself, names as os.listdir returns them."""
    stack = [""]
    while stack:
        rel = stack.pop()
        for name in os.listdir(os.path.join(root, rel)):
            child = os.path.join(rel, name)
            yield child
            if stat.S_ISDIR(os.lstat(os.path.join(root, child)).st_mode):
                stack.append(child)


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

    header = {
        "image": args.image,
        "macos": macos_version(),
        "container_offset": args.container_offset,
        "volume": volume_info(args.device, args.passphrase),
    }
    if args.snapshot:
        header["snapshot"] = args.snapshot
    entries = [entry(args.root, rel) for rel in sorted(walk(args.root))]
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
