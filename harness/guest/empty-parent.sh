#!/bin/bash
# empty-parent.sh [<files>]: the guest's half of experiments/empty-parent/run.sh. Makes two
# fresh 100 MiB raw images, formats each with newfs_apfs, and keeps a copy of each after
# every session, a read-write mount and an unmount. On the first:
#
#   base.img    c/ holds <files> empty files (default 20000), f00000 upwards, made in order,
#               so their inode records lie in one run of catalog leaves
#   index.img   the first half of them deleted: whole leaves of inode records, and the
#               index nodes above them, empty
#   root.img    the rest deleted, c/ left empty: the catalog's records fit one leaf again
#
# On the second, k/ is made first, with a twentieth as many files, f00000 upwards:
#
#   pair.img    k/ and c/, with their files
#   single.img  c/'s files deleted: k/'s records, the lowest keys, are left, more than one
#               leaf holds but fewer than one index node spans, so the root keeps one child
#               unless macOS collapses it
#
# fsck_apfs output for each goes beside it, in ~/empty-parent/. Commands run through sudo,
# since the volume's root belongs to root.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
files=${1:-20000}
half=$((files / 2))

out=$HOME/empty-parent
rm -rf "$out"
mkdir -p "$out"
image=$out/image.img
trap '"$here/detach.sh" "$image"' EXIT

# make <dir> <first> <end>: create <dir>/f<first> .. <dir>/f<end - 1>, in order.
make() {
	sudo /usr/bin/python3 -c '
import os, sys
path, first, end = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
for i in range(first, end):
    os.close(os.open(f"{path}/f{i:05d}", os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644))
' "$1" "$2" "$3"
}

# remove <dir> <first> <end>: delete <dir>/f<first> .. <dir>/f<end - 1>, in order.
remove() {
	sudo /usr/bin/python3 -c '
import os, sys
path, first, end = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
for i in range(first, end):
    os.unlink(f"{path}/f{i:05d}")
' "$1" "$2" "$3"
}

baseline() {
	sudo sh -c 'cd "$1" && mkdir -p .fseventsd c && : > .fseventsd/no_log' _ "$1"
	make "$1/c" 0 "$files"
}
first_half() { remove "$1/c" 0 "$half"; }
second_half() { remove "$1/c" "$half" "$files"; }
pair() {
	sudo sh -c 'cd "$1" && mkdir -p .fseventsd k && : > .fseventsd/no_log' _ "$1"
	make "$1/k" 0 $((files / 20))
	sudo mkdir "$1/c"
	make "$1/c" 0 "$files"
}
drop_c() { remove "$1/c" 0 "$files"; }

# fresh: a sparse raw file, formatted whole, so the container starts at byte 0.
fresh() {
	rm -f "$image"
	truncate -s 100m "$image" 2>/dev/null || mkfile -n 100m "$image"
	disk=$(hdiutil attach -nobrowse -nomount -imagekey diskimage-class=CRawDiskImage "$image" 2> >(grep -v 'is deprecated' >&2) | awk 'NR == 1 { print $1 }')
	sudo newfs_apfs -v EmptyParent "$disk" >/dev/null
	"$here/detach.sh" "$image"
}

# step <name> <function>: mount, run the function on the mount point, unmount, keep a copy.
step() {
	local container mnt
	container=$("$here/attach.sh" "$image")
	mnt=$("$here/mount.sh" -w "${container}s1")
	"$2" "$mnt"
	sync
	"$here/detach.sh" "$image"
	cp -c "$image" "$out/$1.img"
	container=$("$here/attach.sh" "$image")
	"$here/fsck.sh" "$container" >"$out/$1.fsck.txt" 2>&1 || { cat "$out/$1.fsck.txt" >&2; exit 1; }
	"$here/detach.sh" "$image"
}
fresh
step base baseline
step index first_half
step root second_half
fresh
step pair pair
step single drop_c
rm "$image"
sw_vers -productVersion >"$out/version.txt"
echo "$out"
