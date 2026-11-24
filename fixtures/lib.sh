# shellcheck shell=bash disable=SC2034,SC2154
# Shared by make.sh and make-root.sh, which source it after setting $here.
# Sets up a temporary working directory and the exit trap that detaches the one
# image a script has attached at a time.

out=$here/out

# content.py writes this string, repeated, into marker.txt on the encrypted images.
marker=RUSSET-PLAINTEXT-MARKER

work=$(mktemp -d "${TMPDIR:-/tmp}/russet-fixtures.XXXXXX")
mnt=$work/mnt
disk=""      # the attached image's whole disk, detached on exit
container="" # its synthesised APFS container disk
volume=""    # the volume we work on
volumes=()   # every volume in the container, in the order hdiutil lists them

detach() {
	[[ -n $disk ]] || return 0
	hdiutil detach "$disk" -quiet 2>/dev/null || hdiutil detach "$disk" -force -quiet 2>/dev/null || {
		echo "fixtures: could not detach $disk" >&2
		return 1
	}
	disk=""
}

cleanup() {
	if detach; then rm -rf "$work"; else echo "fixtures: left $work in place" >&2; fi
}
trap cleanup EXIT

say() { echo "== $*" >&2; }
fail() {
	echo "fixtures: $*" >&2
	exit 1
}

# hdiutil, without the deprecation warning every hdiutil verb prints.
hdi() { hdiutil "$@" 2> >(grep -v 'is deprecated' >&2); }

# attach <image> [hdiutil options]: attach without mounting; sets disk, container,
# volume and volumes.
attach() {
	local listing
	listing=$(hdi attach -nobrowse -nomount "$@")
	disk=$(awk 'NR == 1 { print $1 }' <<<"$listing")
	container=$(awk '/EF57347C-/ { print $1 }' <<<"$listing")
	# shellcheck disable=SC2207 # device names have no spaces; bash 3.2 has no mapfile
	volumes=($(awk '/41504653-/ { print $1 }' <<<"$listing"))
	volume=${volumes[0]:-}
	[[ -n $container && -n $volume ]] || fail "no APFS container or volume in: $listing"
}

# mount_rw <dir> [volume]: mount a volume (default $volume) read-write at <dir>,
# with noowners so that the user can write to it also when root mounted it.
mount_rw() {
	mkdir -p "$1"
	diskutil mount nobrowse -mountOptions noowners -mountPoint "$1" "${2:-$volume}" >/dev/null
}

# mount_ro <dir> [volume]: mount read-only with owners on, so a walk sees stored
# uids and changes nothing.
mount_ro() {
	mkdir -p "$1"
	diskutil mount readOnly nobrowse -mountOptions owners -mountPoint "$1" "${2:-$volume}" >/dev/null
}

# add_volume <container> <personality> <name> [addVolume options]: prints the new volume.
add_volume() {
	local dev
	dev=$(diskutil apfs addVolume "$@" -nomount | awk '/Disk from APFS operation/ { print $NF }')
	[[ -n $dev ]] || fail "addVolume $* made no volume"
	echo "$dev"
}

# replace_volume <personality> <name> [addVolume options]: delete the volume hdiutil
# made and add ours. A container under 512 MiB holds only one volume.
replace_volume() {
	diskutil apfs deleteVolume "$volume" >/dev/null
	volume=$(add_volume "$container" "$@")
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

# check_raw <name> <image> <nxsb offset> [passphrase]: the detached raw file holds the
# container superblock where we expect it, and no plaintext marker if encrypted.
check_raw() {
	[[ $(dd if="$2" bs=1 skip="$3" count=4 2>/dev/null) == NXSB ]] || fail "$1: no NXSB at byte $3"
	[[ -n ${4:-} ]] || return 0
	local n
	n=$(python3 -c 'import sys; print(open(sys.argv[1], "rb").read().count(sys.argv[2].encode()))' "$2" "$marker")
	[[ $n == 0 ]] || fail "$1: plaintext marker found $n times in the raw image"
}

# check_fsck <name> <volume count>: save fsck_apfs output for $container and stop
# unless the container and every volume are reported OK.
check_fsck() {
	local txt=$out/$1.fsck.txt
	fsck_apfs -n -l "$container" >"$txt" 2>&1 || fail "$1: fsck_apfs failed, see $txt"
	[[ $(grep -c 'The volume .* appears to be OK' "$txt") == "$2" ]] || fail "$1: fsck did not pass every volume"
	grep -q 'The container .* appears to be OK' "$txt" || fail "$1: fsck did not pass the container"
}
