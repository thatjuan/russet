#!/bin/bash
# mount.sh [-w] [-p <passphrase>] <volume> [<mount point>]: mount an APFS volume, such as
# disk5s1, with stored owners in effect, and print the mount point (default ~/mnt/<volume>,
# or $RUSSET_MNT_BASE/<volume>).
# Read-only unless -w. With -p, first unlock it as the "disk" user, as the fixtures' encrypted
# volumes are.
set -euo pipefail
usage() { echo "usage: mount.sh [-w] [-p <passphrase>] <volume> [<mount point>]" >&2; exit 2; }
mode=readOnly passphrase=""
while getopts wp: opt; do
	case $opt in
	w) mode="" ;;
	p) passphrase=$OPTARG ;;
	*) usage ;;
	esac
done
shift $((OPTIND - 1))
[[ $# -eq 1 || $# -eq 2 ]] || usage
vol=${1#/dev/}
# On main-mac as a host, vm.sh sets RUSSET_MNT_BASE outside ExtendedStorage, where macOS
# refuses a user's mount.
mnt=${2:-${RUSSET_MNT_BASE:-$HOME/mnt}/$vol}
mkdir -p "$mnt"
if [[ -n $passphrase ]]; then
	diskutil apfs unlockVolume "$vol" -user disk -passphrase "$passphrase" -nomount >/dev/null
fi
# shellcheck disable=SC2086 # $mode is empty or one word
diskutil mount $mode nobrowse -mountOptions owners -mountPoint "$mnt" "$vol" >/dev/null
echo "$mnt"
