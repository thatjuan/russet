#!/bin/bash
# compressed-check.sh <image> <expected>: the guest's half of compressed-batch.sh. Checks the
# image with fsck.sh, mounts it read-only, and compares each file <expected> lists, one
# "<path> <sha256> <compressed: 0 or 1>" per line, with what macOS reads and whether its
# UF_COMPRESSED flag is set. Prints any difference and exits 1 if there is one. Detaches
# the image, also after a failure.
set -euo pipefail
[[ $# -eq 2 ]] || { echo "usage: compressed-check.sh <image> <expected>" >&2; exit 2; }
image=$1 expected=$2
here=$(cd "$(dirname "$0")" && pwd)

container=$("$here/attach.sh" "$image")
trap '"$here/detach.sh" "$image"' EXIT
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
