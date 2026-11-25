#!/bin/bash
# attach.sh <image>: attach a raw image without mounting anything and print its APFS
# container's device, such as disk5. Its volumes are disk5s1, disk5s2 and so on.
set -euo pipefail
[[ $# -eq 1 && -f $1 ]] || { echo "usage: attach.sh <image>" >&2; exit 2; }
# -imagekey makes hdiutil take the file as raw whatever its name.
listing=$(hdiutil attach -nobrowse -nomount -noautofsck -imagekey diskimage-class=CRawDiskImage "$1" 2> >(grep -v 'is deprecated' >&2))
container=$(awk '/EF57347C-/ { print $1 }' <<<"$listing")
if [[ -z $container ]]; then
	echo "attach.sh: no APFS container in: $listing" >&2
	hdiutil detach "$(awk 'NR == 1 { print $1 }' <<<"$listing")" -quiet || true
	exit 1
fi
echo "${container#/dev/}"
