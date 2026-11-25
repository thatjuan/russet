#!/bin/bash
# check.sh <image> <name> <container offset> [<passphrase>]: the guest's half of a round trip.
# Attach the image, unlock its first volume when given a passphrase, check it with fsck.sh,
# mount that volume read-only, walk it with manifest.py and detach, also after a failure.
# Writes out/<name>.fsck.txt and out/<name>.manifest.json under the home folder.
set -euo pipefail
[[ $# -eq 3 || $# -eq 4 ]] || { echo "usage: check.sh <image> <name> <container offset> [<passphrase>]" >&2; exit 2; }
image=$1 name=$2 offset=$3 passphrase=${4:-}
here=$(cd "$(dirname "$0")" && pwd)
out=$HOME/out
mkdir -p "$out"
rm -f "$out/$name".*

container=$("$here/attach.sh" "$image")
trap '"$here/detach.sh" "$image"' EXIT
volume=${container}s1
# fsck_apfs checks an encrypted volume only while it is unlocked.
if [[ -n $passphrase ]]; then
	diskutil apfs unlockVolume "$volume" -user disk -passphrase "$passphrase" -nomount >/dev/null
fi
if ! "$here/fsck.sh" "$container" >"$out/$name.fsck.txt"; then
	cat "$out/$name.fsck.txt" >&2
	exit 1
fi
mnt=$("$here/mount.sh" "$volume")
if [[ -n ${RUSSET_STAT_FILE:-} ]]; then
	blocks=$(stat -f '%b' "$mnt/$RUSSET_STAT_FILE")
	echo "$RUSSET_STAT_FILE: $blocks allocated 512-byte blocks"
	[[ $blocks == "$RUSSET_STAT_BLOCKS" ]]
fi
python3 "$here/manifest.py" --image "$name" --root "$mnt" --device "$volume" \
	--container-offset "$offset" ${passphrase:+--passphrase "$passphrase"} -o "$out/$name.manifest.json"
