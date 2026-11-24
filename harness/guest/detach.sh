#!/bin/bash
# detach.sh <image>: unmount every volume of an attached image and detach it. Does nothing
# when the image is not attached.
set -euo pipefail
[[ $# -eq 1 ]] || { echo "usage: detach.sh <image>" >&2; exit 2; }
image=$(cd "$(dirname "$1")" && pwd -P)/$(basename "$1")
disk=$(hdiutil info -plist | /usr/bin/python3 -c '
import plistlib, re, sys
for image in plistlib.loads(sys.stdin.buffer.read()).get("images", []):
    if image.get("image-path") == sys.argv[1]:
        print(next(e["dev-entry"] for e in image["system-entities"] if re.fullmatch(r"/dev/disk[0-9]+", e["dev-entry"])))' "$image")
[[ -n $disk ]] || exit 0
hdiutil detach "$disk" -quiet 2>/dev/null || hdiutil detach "$disk" -force -quiet
