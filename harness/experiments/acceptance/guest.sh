#!/bin/bash
# guest.sh <image> <name> [events]: the guest's half of the acceptance experiment, for one
# variant image. Writes into ~/out/<name>/:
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
# .fseventsd listing before and after, fseventsd's log lines, and an mdfind for our file
# after turning indexing on for the volume. Finder is not asked: the harness has no GUI
# session, and its AppleEvent only times out. Runs as the harness account (passwordless sudo).
set -uo pipefail
[[ $# -ge 2 ]] || { echo "usage: guest.sh <image> <name> [events]" >&2; exit 2; }
image=$1 name=$2 events=${3:-}
h=$HOME/harness
out=$HOME/out/$name
mkdir -p "$out"
mnt=$HOME/mnt/$name

container=$("$h/attach.sh" "$image") || { echo "attach failed" >"$out/fsck1.txt"; exit 1; }
vol=${container}s1
"$h/fsck.sh" "$container" >"$out/fsck1.txt" 2>&1
echo $? >"$out/fsck1.status"
start=$(date '+%Y-%m-%d %H:%M:%S')
{
	mnt=$("$h/mount.sh" -w "$vol" "$mnt") && echo "mounted at $mnt"
	echo "--- /"; sudo ls -la "$mnt"
	[[ -d $mnt/split ]] && { echo "--- /split"; sudo ls "$mnt/split" | wc -l; }
	[[ -n $events ]] && { echo "--- .fseventsd before"; sudo ls -la "$mnt/.fseventsd"; }
} >"$out/mount.txt" 2>&1
sudo python3 - "$mnt" >"$out/write.txt" 2>&1 <<'PY'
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
if [[ -n $events ]]; then
	{
		echo "--- mdutil"; sudo mdutil -i on "$mnt" 2>&1; sleep 20
		echo "--- mdfind russet-accept"; mdfind -onlyin "$mnt" -name russet-accept 2>&1
		echo "--- mdfind mac-new"; mdfind -onlyin "$mnt" -name mac-new 2>&1
		echo "--- .fseventsd after"; sudo ls -la "$mnt/.fseventsd"
		# Indexing left on keeps the volume busy, and the VM's shutdown waits for it.
		sudo mdutil -i off "$mnt" >/dev/null 2>&1
	} >"$out/events.txt" 2>&1
fi
diskutil unmount "$mnt" >>"$out/write.txt" 2>&1 || diskutil unmount force "$mnt" >>"$out/write.txt" 2>&1
if [[ -n $events ]]; then
	log show --start "$start" --predicate 'process == "fseventsd" OR (process == "kernel" AND eventMessage CONTAINS[c] "apfs")' --style compact >"$out/log.txt" 2>&1
fi
"$h/fsck.sh" "$container" >"$out/fsck2.txt" 2>&1
echo $? >"$out/fsck2.status"
"$h/detach.sh" "$image"
cp -c "$image" "$out/after.img"
