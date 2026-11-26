#!/bin/bash
# fill.sh <image>: attach the image, mount its first volume read-write, write 1 MiB files of
# random bytes until the volume is full, sync, unmount, and check the container with
# fsck.sh. Prints how many files fitted. For harness/delete-all.sh, to see that macOS can
# use the space russet freed.
set -euo pipefail
[[ $# -eq 1 ]] || { echo "usage: fill.sh <image>" >&2; exit 2; }
image=$1
here=$(cd "$(dirname "$0")" && pwd)
container=$("$here/attach.sh" "$image")
trap '"$here/detach.sh" "$image"' EXIT
mnt=$("$here/mount.sh" -w "${container}s1")
sudo mkdir "$mnt/fill"
n=0
while head -c 1048576 /dev/urandom | sudo dd of="$mnt/fill/$n" bs=1048576 status=none 2>/dev/null; do
	n=$((n + 1))
done
sync
"$here/detach.sh" "$image"
container=$("$here/attach.sh" "$image")
"$here/fsck.sh" "$container"
echo "fill.sh: $n files of 1 MiB"
