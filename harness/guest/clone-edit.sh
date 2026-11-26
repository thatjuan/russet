#!/bin/bash
# clone-edit.sh <image> <passphrase> hash|write: the guest's half of clone-batch.sh.
# hash: check the image with fsck.sh, mount it read-only and print the SHA-256 of
# clones/clone and clones/original, in that order.
# write: mount it writable and write "macOS partial write" at byte 65,535 of clones/clone.
# The passphrase is empty for a plain image. Detaches the image, also after a failure.
set -euo pipefail
[[ $# -eq 3 ]] || { echo "usage: clone-edit.sh <image> <passphrase> hash|write" >&2; exit 2; }
image=$1 passphrase=$2 mode=$3
here=$(cd "$(dirname "$0")" && pwd)

container=$("$here/attach.sh" "$image")
trap '"$here/detach.sh" "$image"' EXIT
volume=${container}s1
case $mode in
hash)
	# fsck_apfs checks an encrypted volume only while it is unlocked.
	if [[ -n $passphrase ]]; then
		diskutil apfs unlockVolume "$volume" -user disk -passphrase "$passphrase" -nomount >/dev/null
	fi
	"$here/fsck.sh" "$container" >"$HOME/clone-edit.fsck.txt" || { cat "$HOME/clone-edit.fsck.txt" >&2; exit 1; }
	mnt=$("$here/mount.sh" "$volume")
	/usr/bin/shasum -a 256 "$mnt/clones/clone" "$mnt/clones/original" | awk '{print $1}'
	;;
write)
	mnt=$("$here/mount.sh" -w ${passphrase:+-p "$passphrase"} "$volume")
	sudo /usr/bin/python3 - "$mnt/clones/clone" <<'PY'
import os, sys
with open(sys.argv[1], "r+b", buffering=0) as f:
    f.seek(65535)
    f.write(b"macOS partial write")
    os.fsync(f.fileno())
PY
	;;
*) echo "clone-edit.sh: unknown mode $mode" >&2; exit 2 ;;
esac
