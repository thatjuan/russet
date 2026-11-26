#!/bin/bash
# finish-delete.sh <image>: the guest's half of large-delete-batch.sh. Check an image a
# large delete left part done with fsck.sh, mount it writable for 20 s so that macOS
# finishes the delete, as a crash would leave it, unmount, and check it again. Prints
# both checks' output and "exit <status>" after each; detaches, also after a failure.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[[ $# -eq 1 && -f $1 ]] || { echo "usage: finish-delete.sh <image>" >&2; exit 2; }
container=$("$here/attach.sh" "$1") || exit 1
trap '"$here/detach.sh" "$1"' EXIT
"$here/fsck.sh" "$container" 2>&1
echo "exit 0"
mnt=$("$here/mount.sh" -w "${container}s1") || exit 1
sleep 20
sync
diskutil unmount "$mnt" >/dev/null
"$here/fsck.sh" "$container" 2>&1
echo "exit 0"
