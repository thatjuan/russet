#!/bin/bash
# check.sh <image> <name> <container offset> [<passphrase>]: the guest's half of a round trip.
# Attach the image, check it with fsck.sh, mount its first volume read-only, walk it with
# manifest.py and detach, also after a failure. Writes out/<name>.fsck.txt and
# out/<name>.manifest.json under the home folder.
set -euo pipefail
[[ $# -eq 3 || $# -eq 4 ]] || { echo "usage: check.sh <image> <name> <container offset> [<passphrase>]" >&2; exit 2; }
image=$1 name=$2 offset=$3 passphrase=${4:-}
here=$(cd "$(dirname "$0")" && pwd)
out=$HOME/out
mkdir -p "$out"
rm -f "$out/$name".*

container=$("$here/attach.sh" "$image")
trap '"$here/detach.sh" "$image"' EXIT
if ! "$here/fsck.sh" "$container" >"$out/$name.fsck.txt"; then
	cat "$out/$name.fsck.txt" >&2
	exit 1
fi
volume=${container}s1
mnt=$("$here/mount.sh" ${passphrase:+-p "$passphrase"} "$volume")
python3 "$here/manifest.py" --image "$name" --root "$mnt" --device "$volume" \
	--container-offset "$offset" ${passphrase:+--passphrase "$passphrase"} -o "$out/$name.manifest.json"
