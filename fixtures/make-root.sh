#!/bin/bash
# Builds the APFS test images that need root into fixtures/out/.
#
#   sudo fixtures/make-root.sh all | <name>...
#
# snapshots and enc-snap fail on a stock Mac, even as root; see README.md.
#
# It touches nothing but the images it creates. Each image is a file in a
# temporary directory, attached without mounting under /Volumes, filled,
# snapshotted with fs_snapshot_create(2) on that image's own volume, detached,
# checked and gzipped. Every image it attaches is detached on exit, also after a
# failure. No tmutil, no changes to the Mac's own disks or settings.
#
# Root is needed only to create and mount snapshots. File contents are written as
# the user who ran sudo, so stored owners match the other fixtures, and the files
# it writes to out/ are given back to that user. multi needs no root at all.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
all=(snapshots multi enc-snap)
# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$here/lib.sh"
# The user's processes have to reach the mount points under $work.
chmod 755 "$work"

multi_passphrase=test-passphrase-3
enc_snap_passphrase=test-passphrase-4

# as_user <command...>: run as the user behind sudo, or as ourselves without sudo.
as_user() {
	if [[ -n ${SUDO_USER:-} ]]; then sudo -u "$SUDO_USER" -- "$@"; else "$@"; fi
}

fill() { as_user python3 "$here/content.py" "$@"; }

unlock() { diskutil apfs unlockVolume "$1" -user disk -passphrase "$2" -nomount >/dev/null; }

# snapshot <mount point> <name>: snapshot the volume mounted there. The kernel also
# wants a snapshot entitlement, which python3 lacks; Apple's apfs_systemsnapshot has
# one, so it is the fallback, but it refuses while the authenticated root volume is
# on. On a stock Mac both fail even as root; README.md, "Snapshots", lists the
# routes. Either way only that one volume is touched.
snapshot() {
	python3 - "$1" "$2" <<-'EOF' && return 0
		import ctypes, os, sys
		libc = ctypes.CDLL(None, use_errno=True)
		fd = os.open(sys.argv[1], os.O_RDONLY)
		if libc.fs_snapshot_create(fd, sys.argv[2].encode(), 0) != 0:
		    sys.exit(f"fs_snapshot_create {sys.argv[2]}: {os.strerror(ctypes.get_errno())}")
	EOF
	/System/Library/Filesystems/apfs.fs/Contents/Resources/apfs_systemsnapshot -s "$2" -v "$1" >&2 ||
		if [[ $EUID == 0 ]]; then
			fail "could not create snapshot $2: root is not enough here (see fixtures/README.md, Snapshots)"
		else
			fail "could not create snapshot $2 (run with sudo)"
		fi
}

# walk <json> <mount point> <volume> [manifest.py options]: write a manifest, and stop
# if owners were ignored (uid 99), which would hide the stored owners.
walk() {
	local json=$1 root=$2 dev=$3
	shift 3
	python3 "$here/manifest.py" --image "$name" --root "$root" --device "$dev" \
		--container-offset 0 "$@" -o "$json"
	! grep -q '"uid": 99,' "$json" || fail "$json: walked with owners ignored"
}

# finish <image>: detach, gzip into out/ and give the outputs to the user behind sudo.
finish() {
	detach
	gzip -9 -n -c "$1" >"$out/$name.img.gz"
	rm "$1"
	[[ -z ${SUDO_UID:-} ]] || chown "$SUDO_UID:${SUDO_GID:-}" "$out/$name".*
}

# live_and_snapshots <passphrase or ""> <snapshot>...: after a read-only reattach,
# check the container and write a manifest for the live volume and each snapshot.
live_and_snapshots() {
	local passphrase=$1 snap dir
	shift
	[[ -z $passphrase ]] || unlock "$volume" "$passphrase"
	check_fsck "$name" 1
	mount_ro "$mnt/live"
	walk "$out/$name.manifest.json" "$mnt/live" "$volume" ${passphrase:+--passphrase "$passphrase"}
	for snap in "$@"; do
		dir=$mnt/$snap
		mkdir -p "$dir"
		mount_apfs -o rdonly,nobrowse -s "$snap" "$mnt/live" "$dir"
		walk "$out/$name.$snap.manifest.json" "$dir" "$volume" \
			${passphrase:+--passphrase "$passphrase"} --snapshot "$snap"
		umount "$dir"
	done
}

# Tree A, snap-a, edits and tree B, snap-b, more edits.
build_snapshots() {
	local img=$work/snapshots.dmg root=$mnt/rw
	udif 60m Snapshots "$img"
	attach "$img"
	mount_rw "$root"
	fill small "$root/a"
	snapshot "$root" snap-a
	fill edits-1 "$root"
	fill small "$root/b"
	snapshot "$root" snap-b
	fill edits-2 "$root"
	detach
	check_raw "$name" "$img" 32
	attach -readonly "$img"
	live_and_snapshots "" snap-a snap-b
	finish "$img"
}

# An encrypted volume with tree A and a marker, snap-1, then edits.
build_enc_snap() {
	local img=$work/enc-snap.dmg root=$mnt/rw passphrase=$enc_snap_passphrase
	udif 40m Scratch "$img"
	attach "$img"
	replace_volume APFS EncSnap -passphrase "$passphrase"
	unlock "$volume" "$passphrase"
	mount_rw "$root"
	fill small "$root/a" --marker
	snapshot "$root" snap-1
	fill edits-1 "$root"
	detach
	check_raw "$name" "$img" 32 "$passphrase"
	attach -readonly "$img"
	live_and_snapshots "$passphrase" snap-1
	finish "$img"
}

# label <volume name>: the manifest label of a multi volume.
label() {
	case $1 in
	MultiCI) echo ci ;; MultiCS) echo cs ;; MultiEnc) echo enc ;;
	*) fail "multi: unexpected volume $1" ;;
	esac
}

volume_name() { diskutil info "$1" | sed -n 's/^ *Volume Name: *//p'; }

# Three volumes in one container on a sparse raw file of 1.2 GiB. A container holds
# one volume per 512 MiB, rounded up, so this is the smallest that takes three.
build_multi() {
	local img=$work/multi.img raw=(-imagekey diskimage-class=CRawDiskImage) dev cs enc l
	truncate -s 1229m "$img"
	disk=$(hdi attach "${raw[@]}" -nobrowse -nomount "$img" | awk 'NR == 1 { print $1 }')
	newfs_apfs -v MultiCI "$disk" >/dev/null
	detach
	attach "${raw[@]}" "$img"
	cs=$(add_volume "$container" APFSX MultiCS)
	enc=$(add_volume "$container" APFS MultiEnc -passphrase "$multi_passphrase")
	unlock "$enc" "$multi_passphrase"
	mount_rw "$mnt/ci" "$volume"
	mount_rw "$mnt/cs" "$cs"
	mount_rw "$mnt/enc" "$enc"
	fill small "$mnt/ci"
	fill small "$mnt/cs" --case-pair
	fill small "$mnt/enc" --marker
	detach
	check_raw "$name" "$img" 32 "$multi_passphrase"

	attach -readonly "${raw[@]}" "$img"
	[[ ${#volumes[@]} == 3 ]] || fail "multi: ${#volumes[@]} volumes, expected 3"
	for dev in "${volumes[@]}"; do
		[[ $(volume_name "$dev") != MultiEnc ]] || unlock "$dev" "$multi_passphrase"
	done
	check_fsck "$name" 3
	for dev in "${volumes[@]}"; do
		l=$(label "$(volume_name "$dev")")
		mount_ro "$mnt/ro-$l" "$dev"
		if [[ $l == enc ]]; then
			walk "$out/$name.$l.manifest.json" "$mnt/ro-$l" "$dev" --passphrase "$multi_passphrase"
		else
			walk "$out/$name.$l.manifest.json" "$mnt/ro-$l" "$dev"
		fi
	done
	finish "$img"
}

[[ $# -gt 0 ]] || fail "usage: make-root.sh all | <name>... (images: ${all[*]})"
[[ $1 == all ]] && set -- "${all[@]}"
for name in "$@"; do
	say "$name"
	case $name in
	snapshots) build_snapshots ;;
	multi) build_multi ;;
	enc-snap) build_enc_snap ;;
	*) fail "unknown image $name (images: ${all[*]})" ;;
	esac
done
ls -l "$out"
