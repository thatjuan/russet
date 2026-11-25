#!/bin/bash
# guest.sh <image> <name> [events|prep]: the macOS half of the acceptance experiment, for
# one variant image, in a VM or on a Mac host. Writes into $RUN/out/<name>/, where RUN is
# the run folder (default the home folder):
#
#   fsck1.txt, fsck1.status   fsck_apfs -n -W -l before macOS writes
#   mount.txt                 the read-write mount, and the listing of / and /split
#   write.txt                 what macOS wrote: a 64 KiB file, an append to russet-accept
#                             (when it exists), the deletion of files/size-4097, then 40
#                             small files each with F_FULLFSYNC, so that macOS makes more
#                             commits than the 33 after which it releases main-queue entries
#   fsck2.txt, fsck2.status   fsck_apfs again after macOS unmounted
#   after.img                 the image afterwards
#
# With "events", it also records what fseventsd and Spotlight make of the volume: the
# .fseventsd listing before and after, fseventsd's log lines, and, where sudo works, an
# mdfind for our file after turning indexing on for this volume. With "prep", it only
# mounts the image read-write, writes one file and unmounts, which gives the image a
# .fseventsd log.
#
# It attaches only its own image, with -noautofsck, and detaches it on exit, also after a
# failure. The read-write mount ignores stored owners, so no step needs root; sudo is used
# only for Spotlight, and only where it needs no password (the VMs; not a host Mac).
set -uo pipefail
[[ $# -ge 2 ]] || { echo "usage: guest.sh <image> <name> [events|prep]" >&2; exit 2; }
image=$1 name=$2 mode=${3:-}
run=${RUN:-$HOME}
here=$(cd "$(dirname "$0")" && pwd)
out=$run/out/$name
mnt=$run/mnt/$name
mkdir -p "$out" "$mnt"
root_ok=no
sudo -n true 2>/dev/null && root_ok=yes

listing=$(hdiutil attach -nobrowse -noautofsck -nomount -imagekey diskimage-class=CRawDiskImage "$image" 2> >(grep -v 'is deprecated' >&2))
disk=$(awk 'NR == 1 { print $1 }' <<<"$listing")
container=$(awk '/EF57347C-/ { print $1 }' <<<"$listing")
container=${container#/dev/}
cleanup() {
	diskutil unmount "$mnt" >/dev/null 2>&1 || diskutil unmount force "$mnt" >/dev/null 2>&1
	[[ -n $disk ]] && { hdiutil detach "$disk" -quiet 2>/dev/null || hdiutil detach "$disk" -force -quiet 2>/dev/null; }
}
trap cleanup EXIT
[[ -n $container ]] || { echo "no APFS container in: $listing" >"$out/fsck1.txt"; exit 1; }
vol=${container}s1
# At $mnt where diskarbitrationd allows it. On a host Mac it refuses a mount point on
# ExtendedStorage (status 0xF8DA000A), so the volume then goes to its default place under
# /Volumes, and $mnt becomes that.
mount_rw() {
	diskutil mount nobrowse -mountOptions noowners -mountPoint "$mnt" "$vol" 2>/dev/null ||
		diskutil mount nobrowse -mountOptions noowners "$vol" || return 1
	mnt=$(mount | awk -v d="/dev/$vol" '$1 == d { sub(/^[^ ]+ on /, ""); sub(/ \(.*$/, ""); print; exit }')
	[[ -n $mnt ]] && echo "mounted at $mnt"
}

if [[ $mode == prep ]]; then
	{ mount_rw || { sleep 5; mount_rw; }; } >"$out/prep.txt" 2>&1 &&
		echo before >"$mnt/mac-before" && diskutil unmount "$mnt" >>"$out/prep.txt" 2>&1
	exit $?
fi

fsck_apfs -n -W -l "/dev/$container" >"$out/fsck1.txt" 2>&1
echo $? >"$out/fsck1.status"
start=$(date '+%Y-%m-%d %H:%M:%S')
{
	mount_rw
	echo "--- /"; ls -la "$mnt"
	[[ -d $mnt/split ]] && { echo "--- /split"; ls "$mnt/split" | wc -l; }
	[[ $mode == events ]] && { echo "--- .fseventsd before"; ls -la "$mnt/.fseventsd"; }
} >"$out/mount.txt" 2>&1
python3 - "$mnt" >"$out/write.txt" 2>&1 <<'PY'
import fcntl, os, sys
mnt = sys.argv[1]
def sync(fd):
    fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
fd = os.open(os.path.join(mnt, "mac-new"), os.O_WRONLY | os.O_CREAT, 0o644)
os.write(fd, os.urandom(65536)); sync(fd); os.close(fd); print("created mac-new")
ours = os.path.join(mnt, "russet-accept")
if os.path.exists(ours):
    fd = os.open(ours, os.O_WRONLY | os.O_APPEND); os.write(fd, b"written by macOS\n"); sync(fd); os.close(fd)
    print("appended to russet-accept")
os.unlink(os.path.join(mnt, "files", "size-4097")); print("deleted files/size-4097")
for i in range(40):
    fd = os.open(os.path.join(mnt, f"mac-{i:02d}"), os.O_WRONLY | os.O_CREAT, 0o644)
    os.write(fd, b"%d\n" % i); sync(fd); os.close(fd)
print("40 synced files")
PY
if [[ $mode == events ]]; then
	{
		if [[ $root_ok == yes ]]; then
			echo "--- mdutil"; sudo mdutil -i on "$mnt" 2>&1; sleep 20
			echo "--- mdfind russet-accept"; mdfind -onlyin "$mnt" -name russet-accept 2>&1 | grep -v UserQueryParser
			echo "--- mdfind mac-new"; mdfind -onlyin "$mnt" -name mac-new 2>&1 | grep -v UserQueryParser
			# Indexing left on keeps the volume busy, and a VM's shutdown waits for it.
			sudo mdutil -i off "$mnt" >/dev/null 2>&1
		else
			echo "--- Spotlight not tested: turning indexing on needs root"
		fi
		echo "--- .fseventsd after"; ls -la "$mnt/.fseventsd"
	} >"$out/events.txt" 2>&1
fi
diskutil unmount "$mnt" >>"$out/write.txt" 2>&1 || diskutil unmount force "$mnt" >>"$out/write.txt" 2>&1
if [[ $mode == events ]]; then
	log show --start "$start" --predicate 'process == "fseventsd" OR (process == "kernel" AND eventMessage CONTAINS[c] "apfs")' --style compact >"$out/log.txt" 2>&1
fi
fsck_apfs -n -W -l "/dev/$container" >"$out/fsck2.txt" 2>&1
echo $? >"$out/fsck2.status"
cleanup
trap - EXIT
cp -c "$image" "$out/after.img"
