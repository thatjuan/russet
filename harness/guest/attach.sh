#!/bin/bash
# attach.sh [-r] <image>: attach a raw image without mounting anything and print its APFS
# container's device, such as disk5. Its volumes are disk5s1, disk5s2 and so on. With -r
# the disk is read-only, so nothing macOS does can change the image.
set -euo pipefail
readonly=()
if [[ ${1:-} == -r ]]; then
	readonly=(-readonly)
	shift
fi
[[ $# -eq 1 && -f $1 ]] || { echo "usage: attach.sh [-r] <image>" >&2; exit 2; }
# -imagekey makes hdiutil take the file as raw whatever its name.
# macOS's bash 3.2 calls an empty array unbound under set -u; expand it only when set.
listing=$(hdiutil attach ${readonly[@]+"${readonly[@]}"} -nobrowse -nomount -noautofsck -imagekey diskimage-class=CRawDiskImage "$1" 2> >(grep -v 'is deprecated' >&2))
container=$(awk '/EF57347C-/ { print $1 }' <<<"$listing")
if [[ -z $container ]]; then
	echo "attach.sh: no APFS container in: $listing" >&2
	hdiutil detach "$(awk 'NR == 1 { print $1 }' <<<"$listing")" -quiet || true
	exit 1
fi
echo "${container#/dev/}"
