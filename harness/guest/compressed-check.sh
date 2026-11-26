#!/bin/bash
# compressed-check.sh <image> <expected> [write|keep]: the guest's half of compressed-batch.sh
# and differential.sh. Checks the image with fsck.sh, mounts it read-only, and compares each
# file <expected> lists, one "<path> <sha256> <compressed: 0 or 1>" per line, with what
# macOS reads and whether its UF_COMPRESSED flag is set. With `keep`, macOS first mounts
# the volume read-write and opens each listed file for writing and truncates it to its own
# size, the changes russet leaves compressed. With `write`, macOS then mounts the volume
# read-write, writes "written by macOS\n" to each listed file, and fsck.sh checks the
# image again. Prints any difference and exits 1 if there is one. Detaches the image,
# also after a failure.
set -euo pipefail
[[ $# -eq 2 || $# -eq 3 ]] || { echo "usage: compressed-check.sh <image> <expected> [write|keep]" >&2; exit 2; }
image=$1 expected=$2 mode=${3:-}
here=$(cd "$(dirname "$0")" && pwd)

trap '"$here/detach.sh" "$image"' EXIT
if [[ $mode == keep ]]; then
	container=$("$here/attach.sh" "$image")
	mnt=$("$here/mount.sh" -w "${container}s1")
	sudo /usr/bin/python3 - "$mnt" "$expected" <<'PY'
import os, sys
root, expected = sys.argv[1], sys.argv[2]
for line in open(expected):
    path = os.path.join(root, line.split()[0])
    fd = os.open(path, os.O_WRONLY)
    os.ftruncate(fd, os.fstat(fd).st_size)
    os.close(fd)
PY
	"$here/detach.sh" "$image"
fi
container=$("$here/attach.sh" "$image")
"$here/fsck.sh" "$container" >"$HOME/compressed-check.fsck.txt" ||
	{ cat "$HOME/compressed-check.fsck.txt" >&2; exit 1; }
mnt=$("$here/mount.sh" "${container}s1")
/usr/bin/python3 - "$mnt" "$expected" <<'PY'
import hashlib, os, sys
root, expected = sys.argv[1], sys.argv[2]
bad = 0
for line in open(expected):
    path, sha, compressed = line.split()
    full = os.path.join(root, path)
    got = hashlib.sha256(open(full, "rb").read()).hexdigest()
    flag = int(bool(os.lstat(full).st_flags & 0x20))
    if got != sha or flag != int(compressed):
        print(f"{path}: sha256 {got}, compressed {flag}; expected {sha}, {compressed}")
        bad += 1
print(f"compressed-check: {bad} of the listed files differ")
sys.exit(1 if bad else 0)
PY
[[ $mode == write ]] || exit 0
"$here/detach.sh" "$image"
container=$("$here/attach.sh" "$image")
mnt=$("$here/mount.sh" -w "${container}s1")
sudo /usr/bin/python3 - "$mnt" "$expected" <<'PY'
import os, sys
root, expected = sys.argv[1], sys.argv[2]
for line in open(expected):
    with open(os.path.join(root, line.split()[0]), "wb") as f:
        f.write(b"written by macOS\n")
        os.fsync(f.fileno())
PY
"$here/detach.sh" "$image"
container=$("$here/attach.sh" "$image")
"$here/fsck.sh" "$container" >"$HOME/compressed-check.fsck2.txt" ||
	{ cat "$HOME/compressed-check.fsck2.txt" >&2; exit 1; }
echo "compressed-check: macOS wrote to every listed file and fsck_apfs passed again"
