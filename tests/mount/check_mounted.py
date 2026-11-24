#!/usr/bin/env python3
"""Compare a mounted volume with its fixture manifest, through ordinary system calls.

    check_mounted.py <mountpoint> <manifest>

Walks the mount without following symlinks and checks each path's type, mode, size, link
count, inode number, symlink target, modification time, the SHA-256 of a file's content,
and each extended attribute's size and SHA-256. Owners are not compared, since the mount
reports the mounting user by default. Prints one line per difference and exits 1 if
there is any.
"""

import hashlib
import json
import os
import stat
import sys

# The ACL macOS keeps on some directories, which its listxattr does not show (see
# crates/russet/src/verify.rs).
UNLISTED_XATTRS = {"com.apple.system.Security"}
KINDS = {
    stat.S_IFREG: "file",
    stat.S_IFDIR: "dir",
    stat.S_IFLNK: "symlink",
    stat.S_IFIFO: "fifo",
}


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def xattrs(path):
    out = {}
    for name in os.listxattr(path, follow_symlinks=False):
        if name in UNLISTED_XATTRS:
            continue
        value = os.getxattr(path, name, follow_symlinks=False)
        out[name] = {"size": len(value), "sha256": hashlib.sha256(value).hexdigest()}
    return out


def walk(root):
    """Every path below root, relative to it, as the manifest spells it."""
    for top, dirs, files in os.walk(os.fsencode(root)):
        for name in dirs + files:
            full = os.path.join(top, name)
            yield os.fsdecode(os.path.relpath(full, os.fsencode(root))), full


def compare(want, full):
    st = os.lstat(full)
    kind = KINDS.get(stat.S_IFMT(st.st_mode), oct(stat.S_IFMT(st.st_mode)))
    have = {
        "type": kind,
        "mode": stat.S_IMODE(st.st_mode),
        "inode": st.st_ino,
        "mtime_ns": st.st_mtime_ns,
    }
    # Directories report one link, so tools do not count subdirectories from it.
    if kind != "dir":
        have["nlink"] = st.st_nlink
    if kind in ("file", "symlink"):
        have["size"] = st.st_size
    if kind == "file":
        have["sha256"] = sha256_file(full)
    if kind == "symlink":
        have["symlink_target"] = os.fsdecode(os.readlink(full))
    have["xattrs"] = xattrs(full)
    return [
        f"{field}: manifest {want.get(field)!r}, mount {value!r}"
        for field, value in have.items()
        if want.get(field) != value
    ]


def main():
    mountpoint, manifest = sys.argv[1:3]
    with open(manifest) as f:
        entries = {e["path"]: e for e in json.load(f)["entries"]}
    differences = []
    seen = 0
    for path, full in walk(mountpoint):
        want = entries.pop(path, None)
        if want is None:
            differences.append(f"{path}: not in the manifest")
            continue
        seen += 1
        try:
            differences += [f"{path}: {d}" for d in compare(want, full)]
        except OSError as err:
            differences.append(f"{path}: {err}")
    differences += [f"{path}: missing" for path in entries]
    for line in differences:
        print(line)
    print(f"{seen} entries checked, {len(differences)} differences")
    return 1 if differences else 0


if __name__ == "__main__":
    sys.exit(main())
