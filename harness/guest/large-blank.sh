#!/bin/bash
# large-blank.sh <name> <size>: a blank APFS container in a sparse raw file of <size>, such
# as 8g or 1t, for harness/large-images.sh (#75). macOS formats it with newfs_apfs (one
# case-insensitive volume, Large), as the scale experiment of #51 did, then check.sh
# runs fsck_apfs on it and walks it read-only. Writes images/<name>.img and
# out/<name>.fsck.txt and out/<name>.manifest.json under the home folder.
set -euo pipefail
[[ $# -eq 2 ]] || { echo "usage: large-blank.sh <name> <size>" >&2; exit 2; }
name=$1 size=$2
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$HOME/images"
img=$HOME/images/$name.img
rm -f "$img"
# A sparse file of the size; mkfile has no suffix for terabytes.
python3 -c 'import sys; open(sys.argv[1], "wb").truncate(int(sys.argv[2][:-1]) << {"g": 30, "t": 40}[sys.argv[2][-1]])' "$img" "$size"
dev=$(hdiutil attach -nobrowse -nomount -imagekey diskimage-class=CRawDiskImage "$img" 2>/dev/null | awk 'NR == 1 { print $1 }')
sudo newfs_apfs -v Large "$dev" >/dev/null
hdiutil detach "$dev" -quiet
"$here/check.sh" "$img" "$name" 0
