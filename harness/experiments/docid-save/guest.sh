#!/bin/bash
# guest.sh make <image> | guest.sh read <image>...: the macOS side of run.sh.
#
# make: format a 200 MB raw image with one volume holding a/file ("before\n"), give a/file a
# document id with chflags UF_TRACKED, and check it with fsck_apfs.
# read: fsck_apfs each image, then mount it read-only and print one JSON line per image:
# a/file's document id as macOS reads it (getattrlist ATTR_CMN_DOCUMENT_ID), its flags,
# inode number and contents, and fsck's verdict. fsck's output goes beside each image.
set -euo pipefail
guest=$HOME/harness
mode=$1
shift
case $mode in
make)
	image=$1
	mkdir -p "$(dirname "$image")"
	truncate -s 200m "$image"
	disk=$(hdiutil attach -nobrowse -nomount -imagekey diskimage-class=CRawDiskImage "$image" 2> >(grep -v 'is deprecated' >&2) | awk 'NR == 1 { print $1 }')
	sudo newfs_apfs -v Save "$disk" >/dev/null
	"$guest/detach.sh" "$image"
	container=$("$guest/attach.sh" "$image")
	mnt=$("$guest/mount.sh" -w "${container}s1")
	sudo sh -c 'cd "$1" && mkdir -p .fseventsd a && : > .fseventsd/no_log && printf "before\n" > a/file' _ "$mnt"
	sudo /usr/bin/python3 -c 'import os, sys; p = sys.argv[1]; os.chflags(p, os.stat(p).st_flags | 0x40)' "$mnt/a/file"
	sync
	"$guest/detach.sh" "$image"
	container=$("$guest/attach.sh" "$image")
	"$guest/fsck.sh" "$container" >"$image.fsck.txt" 2>&1 || { cat "$image.fsck.txt" >&2; exit 1; }
	"$guest/detach.sh" "$image"
	;;
read)
	for image in "$@"; do
		container=$("$guest/attach.sh" -r "$image")
		if "$guest/fsck.sh" "$container" >"$image.fsck.txt" 2>&1; then fsck=pass; else fsck=fail; fi
		mnt=$("$guest/mount.sh" "${container}s1")
		python3 - "$image" "$mnt/a/file" "$fsck" <<'PY'
import ctypes, json, os, sys

ATTR_BIT_MAP_COUNT = 5
ATTR_CMN_DOCUMENT_ID = 0x00100000
# The document id is one of the extended common attributes, which reuse retired bits.
FSOPT_ATTR_CMN_EXTENDED = 0x20


class AttrList(ctypes.Structure):
    _fields_ = [("bitmapcount", ctypes.c_ushort), ("reserved", ctypes.c_uint16),
                ("commonattr", ctypes.c_uint32), ("volattr", ctypes.c_uint32),
                ("dirattr", ctypes.c_uint32), ("fileattr", ctypes.c_uint32),
                ("forkattr", ctypes.c_uint32)]


libc = ctypes.CDLL(None, use_errno=True)
image, path, fsck = sys.argv[1:]
attrs = AttrList(ATTR_BIT_MAP_COUNT, 0, ATTR_CMN_DOCUMENT_ID, 0, 0, 0, 0)
buf = ctypes.create_string_buffer(64)
if libc.getattrlist(path.encode(), ctypes.byref(attrs), buf, len(buf), FSOPT_ATTR_CMN_EXTENDED) != 0:
    raise OSError(ctypes.get_errno(), "getattrlist", path)
st = os.lstat(path)
print(json.dumps({"image": os.path.basename(image), "fsck": fsck,
                  "document_id": int.from_bytes(buf.raw[4:8], "little"),
                  "flags": hex(st.st_flags), "inode": st.st_ino,
                  "contents": open(path, "rb").read().decode(errors="replace")}))
PY
		"$guest/detach.sh" "$image"
	done
	;;
*)
	echo "usage: guest.sh make <image> | guest.sh read <image>..." >&2
	exit 2
	;;
esac
