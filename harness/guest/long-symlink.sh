#!/bin/bash
# Probe an image as the harness user, including on host:main-mac.
set -euo pipefail
[[ $# -ge 2 ]] || { echo "usage: long-symlink.sh <native|probe> <image> [length]" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
mode=$1 image=$2
container=$("$here/attach.sh" "$image")
trap '"$here/detach.sh" "$image"' EXIT

check() {
	local status=0
	"$here/fsck.sh" "$container" || status=$?
	echo "fsck_apfs exit $status"
}

sw_vers
if [[ $mode == native ]]; then
	# Ownership is ignored for this write to a disposable copy of the fixture.
	mnt=${RUSSET_MNT_BASE:-$HOME/mnt}/${container}s1
	mkdir -p "$mnt"
	diskutil mount nobrowse -mountOptions noowners -mountPoint "$mnt" "${container}s1" >/dev/null
else
	check
	if ! mnt=$("$here/mount.sh" "${container}s1"); then
		echo "read-only mount failed"
		exit 0
	fi
fi

/usr/bin/python3 - "$mode" "$mnt" "${3:-}" <<'PY'
import ctypes
import errno
import os
import subprocess
import sys

mode, mount, size = sys.argv[1:]
os.chdir(mount)
endpoint = b"files/size-0"
expected_inode = os.stat(endpoint).st_ino
libc = ctypes.CDLL(None, use_errno=True)
readlink = libc.readlink
readlink.argtypes = [ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t]
readlink.restype = ctypes.c_ssize_t

def probe(name, target):
    print(f"lstat: {os.lstat(name).st_size} bytes")
    buf = ctypes.create_string_buffer(8192)
    size = readlink(name, buf, len(buf))
    if size < 0:
        print("readlink(8192):", errno.errorcode[ctypes.get_errno()])
    else:
        print(f"readlink(8192): {size} bytes, exact={buf.raw[:size] == target}")
        if size < len(target) and buf.raw[:size] != target[:size]:
            print("readlink bytes:", buf.raw[:size].hex())
    value = os.readlink(name)
    print(f"os.readlink: {len(value)} bytes, exact={value == target}")
    result = subprocess.run(["/usr/bin/readlink", name], capture_output=True)
    if result.returncode == 0:
        value = result.stdout.removesuffix(b"\n")
        print(f"readlink utility: {len(value)} bytes, exact={value == target}")
    else:
        print("readlink utility:", result.stderr.decode().strip())
    result = subprocess.run(["/usr/bin/stat", "-L", "-f", "%i", name], capture_output=True)
    if result.returncode == 0:
        print(f"stat -L: reaches endpoint={int(result.stdout) == expected_inode}")
    else:
        print("stat -L:", result.stderr.decode().strip())
    try:
        print(f"stat syscall: reaches endpoint={os.stat(name).st_ino == expected_inode}")
    except OSError as error:
        print("stat syscall:", errno.errorcode[error.errno])

for length in ([1023, 1024, 2000, 3803, 4095] if mode == "native" else [int(size)]):
    pad = length - len(endpoint)
    target = b"./" * (pad // 2) + b"/" * (pad % 2) + endpoint
    print(f"{mode}, {length} bytes")
    name = f"native-{length}".encode() if mode == "native" else b"long-link"
    if mode == "native":
        try:
            os.symlink(target, name)
        except OSError as error:
            print("symlink:", errno.errorcode[error.errno])
            continue
        print("symlink: created")
    probe(name, target)
PY

if [[ $mode == native ]]; then
	diskutil unmount "$mnt" >/dev/null
	check
fi
