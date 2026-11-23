#!/bin/bash
# Builds the macOS-made APFS test images into fixtures/out/, as the normal user.
#
#   fixtures/make.sh all | <name>...
#
# Each image is created, filled by content.py, detached and checked, then
# reattached read-only for fsck_apfs and manifest.py, and finally gzipped.
# Recipes: research/notes/05-practical-constraints.md, section 4.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
out=$here/out
all=(plain-ci plain-cs gpt enc-new enc-rolled compressed)

# content.py writes this string, repeated, into marker.txt on the encrypted images.
marker=RUSSET-PLAINTEXT-MARKER

work=$(mktemp -d "${TMPDIR:-/tmp}/russet-fixtures.XXXXXX")
mnt=$work/mnt
disk=""      # the attached image's whole disk, detached on exit
container="" # its synthesised APFS container disk
volume=""    # the volume we work on

detach() {
	[[ -n $disk ]] || return 0
	hdiutil detach "$disk" -quiet 2>/dev/null || hdiutil detach "$disk" -force -quiet 2>/dev/null || {
		echo "make.sh: could not detach $disk" >&2
		return 1
	}
	disk=""
}

cleanup() {
	if detach; then rm -rf "$work"; else echo "make.sh: left $work in place" >&2; fi
}
trap cleanup EXIT

say() { echo "== $*" >&2; }
fail() {
	echo "make.sh: $*" >&2
	exit 1
}

# hdiutil and diskutil, without the deprecation warning every hdiutil verb prints.
hdi() { hdiutil "$@" 2> >(grep -v 'is deprecated' >&2); }

# attach <image> [hdiutil options]: attach without mounting; sets disk, container, volume.
attach() {
	local listing
	listing=$(hdi attach -nobrowse -nomount "$@")
	disk=$(awk 'NR == 1 { print $1 }' <<<"$listing")
	container=$(awk '/EF57347C-/ { print $1 }' <<<"$listing")
	volume=$(awk '/41504653-/ { print $1 }' <<<"$listing")
	[[ -n $container && -n $volume ]] || fail "no APFS container or volume in: $listing"
}

# mount_rw <dir>: mount $volume read-write at <dir> (noowners, so the user can write).
mount_rw() {
	mkdir -p "$1"
	diskutil mount nobrowse -mountPoint "$1" "$volume" >/dev/null
}

# replace_volume <personality> <name> [addVolume options]: delete the volume hdiutil
# made and add ours. A container under 512 MiB holds only one volume.
replace_volume() {
	diskutil apfs deleteVolume "$volume" >/dev/null
	volume=$(diskutil apfs addVolume "$container" "$@" -nomount | awk '/Disk from APFS operation/ { print $NF }')
	[[ -n $volume ]] || fail "addVolume $* made no volume"
}

# udif <size> <volname> <path>: a raw image whose container starts at byte 0.
udif() { hdi create -quiet -size "$1" -fs APFS -volname "$2" -layout NONE -type UDIF "$3"; }

wait_for_encryption() {
	local i
	for i in $(seq 600); do
		diskutil apfs list "$container" | grep -q 'FileVault: *Yes (Unlocked)' && return 0
		sleep 1
	done
	fail "encryption of $volume did not finish"
}

count() { python3 -c 'import sys; print(open(sys.argv[1], "rb").read().count(sys.argv[2].encode()))' "$@"; }

# build <name>: make one image and its manifest and fsck output in $out.
build() {
	local name=$1 img=$work/$1.dmg root=$mnt/$1 passphrase="" nxsb=32
	say "$name"
	case $name in
	plain-ci)
		udif 100m PlainCI "$img"
		attach "$img"
		mount_rw "$root"
		python3 "$here/content.py" full "$root"
		;;
	plain-cs)
		udif 40m Scratch "$img"
		attach "$img"
		replace_volume APFSX PlainCS
		mount_rw "$root"
		python3 "$here/content.py" small "$root" --case-pair
		;;
	gpt)
		img=$work/$name.img
		nxsb=20512
		diskutil image create blank --format RAW --size 40m --volumeName Gpt --fs APFS "$img" >/dev/null
		attach "$img"
		mount_rw "$root"
		python3 "$here/content.py" small "$root"
		;;
	enc-new)
		passphrase=test-passphrase-1
		udif 40m Scratch "$img"
		attach "$img"
		replace_volume APFS EncNew -passphrase "$passphrase" -passphraseHint hint
		mkdir -p "$root"
		diskutil apfs unlockVolume "$volume" -user disk -passphrase "$passphrase" -mountpoint "$root" >/dev/null
		python3 "$here/content.py" small "$root" --marker
		;;
	enc-rolled)
		passphrase=test-passphrase-2
		udif 40m EncRolled "$img"
		attach "$img"
		mount_rw "$root"
		python3 "$here/content.py" small "$root" --marker
		diskutil apfs encryptVolume "$volume" -user disk -passphrase "$passphrase" >/dev/null
		wait_for_encryption
		;;
	compressed)
		udif 100m Compressed "$img"
		attach "$img"
		mount_rw "$root"
		python3 "$here/content.py" compression "$root"
		;;
	*) fail "unknown image $name (images: ${all[*]})" ;;
	esac
	detach

	# The raw file holds the container superblock where we expect it.
	[[ $(dd if="$img" bs=1 skip=$nxsb count=4 2>/dev/null) == NXSB ]] || fail "$name: no NXSB at byte $nxsb"
	if [[ -n $passphrase ]]; then
		local n
		n=$(count "$img" "$marker")
		[[ $n == 0 ]] || fail "$name: plaintext marker found $n times in the raw image"
	fi

	# Reattach read-only with owners on: the walk sees stored uids and changes nothing.
	attach -readonly "$img"
	if [[ -n $passphrase ]]; then
		diskutil apfs unlockVolume "$volume" -user disk -passphrase "$passphrase" -nomount >/dev/null
	fi
	mkdir -p "$root"
	diskutil mount readOnly nobrowse -mountOptions owners -mountPoint "$root" "$volume" >/dev/null

	fsck_apfs -n -l "$container" >"$out/$name.fsck.txt" 2>&1 || fail "$name: fsck_apfs failed, see $out/$name.fsck.txt"
	grep -q 'The volume .* appears to be OK' "$out/$name.fsck.txt" || fail "$name: fsck did not pass the volume"
	grep -q 'The container .* appears to be OK' "$out/$name.fsck.txt" || fail "$name: fsck did not pass the container"

	python3 "$here/manifest.py" --image "$name" --root "$root" --device "$volume" \
		--container-offset $((nxsb - 32)) ${passphrase:+--passphrase "$passphrase"} \
		-o "$out/$name.manifest.json"
	detach

	gzip -9 -n -c "$img" >"$out/$name.img.gz"
	rm "$img"
}

[[ $# -gt 0 ]] || fail "usage: make.sh all | <name>... (images: ${all[*]})"
[[ $1 == all ]] && set -- "${all[@]}"
mkdir -p "$out"
for name in "$@"; do build "$name"; done
ls -l "$out"
