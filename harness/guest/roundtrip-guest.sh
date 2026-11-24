#!/bin/bash
# roundtrip-guest.sh <image> <name> <container offset> <ops.jsonl>: the guest's half of one
# round trip of harness/roundtrip, steps 3 and 4 of the verification note's table.
#
#   3. Attach without mounting, fsck_apfs, mount read-only with owners, write the first
#      manifest, unmount.
#   4. Mount read-write, apply the ops with apply-ops.py (as root), unmount, fsck_apfs
#      again, mount read-only, write the second manifest, detach.
#
# Writes out/<name>.fsck1.txt, .manifest1.json, .ops-results.txt, .fsck2.txt and
# .manifest2.json under the home folder, and exits non-zero at the first step that fails.
# The image is detached on exit whatever happens.
set -euo pipefail
[[ $# -eq 4 ]] || { echo "usage: roundtrip-guest.sh <image> <name> <container offset> <ops.jsonl>" >&2; exit 2; }
image=$1 name=$2 offset=$3 ops=$4
here=$(cd "$(dirname "$0")" && pwd)
out=$HOME/out
mkdir -p "$out"
rm -f "$out/$name".*

container=$("$here/attach.sh" "$image")
trap '"$here/detach.sh" "$image"' EXIT
volume=${container}s1

fsck() { "$here/fsck.sh" "$container" >"$out/$name.$1.txt" || { cat "$out/$name.$1.txt" >&2; exit 1; }; }
manifest() {
	local mnt
	mnt=$("$here/mount.sh" "$volume")
	# As root: after a read-write mount macOS keeps .fseventsd readable by root only.
	# shellcheck disable=SC2024 # the manifest goes to our own home folder
	sudo python3 "$here/manifest.py" --image "$name" --root "$mnt" --device "$volume" \
		--container-offset "$offset" -o /dev/stdout >"$out/$name.$1.json"
	diskutil unmount "$mnt" >/dev/null
}

fsck fsck1
manifest manifest1
mnt=$("$here/mount.sh" -w "$volume")
# shellcheck disable=SC2024 # the results go to our own home folder, as russet
sudo python3 "$here/apply-ops.py" "$mnt" "$ops" >"$out/$name.ops-results.txt"
diskutil unmount "$mnt" >/dev/null
fsck fsck2
manifest manifest2
