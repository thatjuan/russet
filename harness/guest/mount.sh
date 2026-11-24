#!/bin/bash
# mount.sh [-w] [-p <passphrase>] <volume> [<mount point>]: mount an APFS volume, such as
# disk5s1, with stored owners in effect, and print the mount point (default ~/mnt/<volume>).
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
mnt=${2:-$HOME/mnt/$vol}
mkdir -p "$mnt"
if [[ -n $passphrase ]]; then
	diskutil apfs unlockVolume "$vol" -user disk -passphrase "$passphrase" -nomount >/dev/null
fi
# shellcheck disable=SC2086 # $mode is empty or one word
diskutil mount $mode nobrowse -mountOptions owners -mountPoint "$mnt" "$vol" >/dev/null
# The owners option alone leaves ownership ignored on these mounts: files then show as the
# user who looks, which hid the problem as long as that user owned the fixtures' files,
# and as 99 to root. enableOwnership puts the stored owners in effect.
sudo diskutil enableOwnership "$mnt" >/dev/null
echo "$mnt"
