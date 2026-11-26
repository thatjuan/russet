#!/bin/bash
# roundtrip-guest.sh <image> <name> <container offset> <ops.jsonl> [<passphrase>]: the
# guest's half of one round trip of harness/roundtrip, steps 3 and 4 of the verification
# note's table. With a passphrase the volume is encrypted: it is unlocked with it before
# every fsck_apfs (never -F) and every mount, since an unmount locks it again, and its
# crypto users are listed before the first step and after the last.
#
#   3. Attach without mounting, fsck_apfs, mount read-only with owners, write the first
#      manifest, unmount.
#   4. Mount read-write, apply the ops with apply-ops.py (as root), unmount, fsck_apfs
#      again, mount read-only, write the second manifest, detach.
#
# Writes out/<name>.fsck1.txt, .manifest1.json, .ops-results.txt, .fsck2.txt and
# .manifest2.json, and for an encrypted volume .crypto1.txt and .crypto2.txt, under the
# home folder, and exits non-zero at the first step that fails.
# The image is detached on exit whatever happens.
set -euo pipefail
[[ $# -eq 4 || $# -eq 5 ]] || { echo "usage: roundtrip-guest.sh <image> <name> <container offset> <ops.jsonl> [<passphrase>]" >&2; exit 2; }
image=$1 name=$2 offset=$3 ops=$4 passphrase=${5:-}
here=$(cd "$(dirname "$0")" && pwd)
out=$HOME/out
mkdir -p "$out"
rm -f "$out/$name".*

# As root in a VM; on main-mac as a host (RUSSET_HOST) there is no sudo, and the walk skips
# what the user may not list, such as the .fseventsd a read-write mount leaves to root.
as_root() { if [[ -n ${RUSSET_HOST:-} ]]; then "$@"; else sudo "$@"; fi; }

container=$("$here/attach.sh" "$image")
trap '"$here/detach.sh" "$image"' EXIT
volume=${container}s1

unlock() {
	[[ -z $passphrase ]] && return 0
	diskutil apfs unlockVolume "$volume" -user disk -passphrase "$passphrase" -nomount >/dev/null
}
users() {
	[[ -z $passphrase ]] && return 0
	diskutil apfs listCryptoUsers "$volume" >"$out/$name.$1.txt"
}
fsck() {
	unlock
	"$here/fsck.sh" "$container" >"$out/$name.$1.txt" || { cat "$out/$name.$1.txt" >&2; exit 1; }
}
manifest() {
	local mnt
	# Unlocked by the fsck_apfs just before; an unmount locks the volume again.
	mnt=$("$here/mount.sh" "$volume")
	# As root where there is one: after a read-write mount macOS keeps .fseventsd to root.
	# shellcheck disable=SC2024 # the manifest goes to our own home folder
	as_root python3 "$here/manifest.py" --image "$name" --root "$mnt" --device "$volume" \
		--container-offset "$offset" ${passphrase:+--passphrase "$passphrase"} \
		-o /dev/stdout >"$out/$name.$1.json"
	diskutil unmount "$mnt" >/dev/null
}

users crypto1
fsck fsck1
manifest manifest1
unlock
mnt=$("$here/mount.sh" -w "$volume")
# shellcheck disable=SC2024 # the results go to our own home folder, as russet
as_root python3 "$here/apply-ops.py" "$mnt" "$ops" >"$out/$name.ops-results.txt"
diskutil unmount "$mnt" >/dev/null
fsck fsck2
manifest manifest2
users crypto2
