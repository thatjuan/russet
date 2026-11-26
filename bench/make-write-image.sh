#!/usr/bin/env bash
# make-write-image.sh <out.img> [<passphrase>]: a blank 8 GiB APFS image for
# bench/write.sh, made by macOS 27 on host:main-mac under its harness lock. With a
# passphrase its volume is encrypted when created, as fixtures/make.sh makes enc-new,
# for the step B figures (#74). Run on spider:
#
#   bench/make-write-image.sh /srv/russet/bench/write-8g.img
#   bench/make-write-image.sh /srv/russet/bench/write-8g-enc.img bench-passphrase
#
# hdiutil makes a raw image whose container starts at byte 0 (as fixtures/make.sh
# does), case-insensitive, formatted by newfs_apfs. 8 GiB keeps the space manager at
# one chunk-info block, the shape step A writes (up to 15.75 GiB). The image comes back
# gzipped and is unpacked sparse.
set -euo pipefail
[[ $# -eq 1 || $# -eq 2 ]] || { echo "usage: make-write-image.sh <out.img> [<passphrase>]" >&2; exit 2; }
out=$(realpath -m "$1")
passphrase=${2:-}
here=$(cd "$(dirname "$0")" && pwd)
harness=$here/../harness
target=host:main-mac
# shellcheck source-path=SCRIPTDIR source=../harness/lock.sh
source "$harness/lock.sh"
harness_lock_for "$target" "$0"
"$harness/vm.sh" revert "$target"
if [[ -z $passphrase ]]; then
	"$harness/vm.sh" run "$target" /bin/bash -c 'mkdir -p images &&
	  hdiutil create -quiet -size 8g -fs APFS -volname Bench -layout NONE -type UDIF images/write-8g.dmg &&
	  gzip -1 -c images/write-8g.dmg >images/write-8g.img.gz && rm images/write-8g.dmg'
else
	# Replace the volume hdiutil made with one encrypted from the start, as
	# fixtures/make.sh does for enc-new, then detach before compressing.
	"$harness/vm.sh" run "$target" /bin/bash -c 'set -e; mkdir -p images
	  hdiutil create -quiet -size 8g -fs APFS -volname Scratch -layout NONE -type UDIF images/write-8g.dmg
	  disk=$(hdiutil attach -nobrowse -nomount images/write-8g.dmg | awk "/EF57347C-/ {print \$1}")
	  container=${disk#/dev/}
	  diskutil apfs deleteVolume "${container}s1" >/dev/null
	  diskutil apfs addVolume "$container" APFS Bench -passphrase "$1" -nomount >/dev/null
	  hdiutil detach "$disk" -quiet
	  gzip -1 -c images/write-8g.dmg >images/write-8g.img.gz && rm images/write-8g.dmg' bash "$passphrase"
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
"$harness/vm.sh" pull "$target" images/write-8g.img.gz "$work"
"$harness/vm.sh" stop "$target"
mkdir -p "$(dirname "$out")"
gunzip -c "$work/write-8g.img.gz" | cp --sparse=always /dev/stdin "$out"
ls -ls "$out"
