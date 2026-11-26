#!/bin/bash
# large-blank.sh <name> <size>: a blank APFS container in a sparse raw file of <size>, such
# as 8g or 1t, or a size in bytes, for harness/large-images.sh (#75). An optional
# third argument is the passphrase for a single encrypted volume. After formatting,
# check.sh runs fsck_apfs and walks it read-only. Writes images/<name>.img and
# out/<name>.fsck.txt and out/<name>.manifest.json under the home folder.
set -euo pipefail
[[ $# -eq 2 || $# -eq 3 ]] || { echo "usage: large-blank.sh <name> <size> [<passphrase>]" >&2; exit 2; }
name=$1 size=$2 passphrase=${3:-}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$HOME/images"
img=$HOME/images/$name.img
rm -f "$img"
# A sparse file of the size; mkfile has no suffix for terabytes.
python3 -c '
import sys
size = sys.argv[2]
powers = {"g": 30, "t": 40}
length = int(size[:-1]) << powers[size[-1]] if size[-1] in powers else int(size)
with open(sys.argv[1], "wb") as image:
    image.truncate(length)
' "$img" "$size"
dev=$(hdiutil attach -nobrowse -nomount -imagekey diskimage-class=CRawDiskImage "$img" 2>/dev/null | awk 'NR == 1 { print $1 }')
trap '"$here/detach.sh" "$img"' EXIT
sudo newfs_apfs -v Large "$dev" >/dev/null
hdiutil detach "$dev" -quiet
if [[ -n $passphrase ]]; then
	container=$("$here/attach.sh" "$img")
	diskutil apfs deleteVolume "${container}s1" >/dev/null
	diskutil apfs addVolume "$container" APFS Large -passphrase "$passphrase" -nomount >/dev/null
	"$here/detach.sh" "$img"
fi
trap - EXIT
"$here/check.sh" "$img" "$name" 0 ${passphrase:+"$passphrase"}
