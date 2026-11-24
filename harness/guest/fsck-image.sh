#!/bin/bash
# fsck-image.sh <image>: attach a raw image, check its container with fsck.sh, print the
# output and then "exit <status>", and detach. For damage.sh.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[[ $# -eq 1 && -f $1 ]] || { echo "usage: fsck-image.sh <image>" >&2; exit 2; }
container=$("$here/attach.sh" "$1") || exit 1
trap '"$here/detach.sh" "$1"' EXIT
"$here/fsck.sh" "$container" 2>&1
echo "exit $?"
