#!/bin/bash
# guest.sh <image> <name> <passphrase> <patched path> <container offset>: the guest's half of
# the encrypted-extent experiment, for one variant image. Writes <name>.* into ~/out/:
#
#   unlock.txt               diskutil's answer to unlocking the volume
#   fsck1.txt, fsck1.status  fsck_apfs -n -W -l on the container, volume unlocked, before any write
#   manifest1.json           the read-only walk (fixtures/manifest.py), or manifest1.err
#   write.txt                what happened when macOS wrote: a mount read-write, a new
#                            5000-byte file new.txt, and 4 bytes overwritten in place at the
#                            start of the patched file, then unmount
#   fsck2.txt, fsck2.status  fsck_apfs again after macOS wrote
#   manifest2.json           the walk after macOS wrote, or manifest2.err
#   after.img                the image after all of it, kept for encpatch
#
# Every step runs whatever the one before it did, so a variant macOS rejects still reports
# each verdict. Runs as the harness account, which has passwordless sudo; the walks and the
# writes run as root, since the volume's stored owners are not the harness account and
# macOS's own .fseventsd is root's.
set -uo pipefail
[[ $# -eq 5 ]] || { echo "usage: guest.sh <image> <name> <passphrase> <patched path> <offset>" >&2; exit 2; }
image=$1 name=$2 pass=$3 target=$4 offset=$5
h=$HOME/harness
out=$HOME/out/$name
mkdir -p "$out"
mnt=$HOME/mnt/$name

container=$("$h/attach.sh" "$image") || { echo "attach failed" >"$out/unlock.txt"; exit 1; }
vol=${container}s1
diskutil apfs unlockVolume "$vol" -user disk -passphrase "$pass" -nomount >"$out/unlock.txt" 2>&1
echo "exit $?" >>"$out/unlock.txt"

# Unmounting relocks the volume, so every check and mount unlocks it first.
unlock() { diskutil apfs unlockVolume "$vol" -user disk -passphrase "$pass" -nomount >/dev/null 2>&1 || true; }

check() { # check <n>: fsck, then a read-only walk
	unlock
	"$h/fsck.sh" "$container" >"$out/fsck$1.txt" 2>&1
	echo $? >"$out/fsck$1.status"
	mkdir -p "$mnt"
	unlock
	if diskutil mount readOnly nobrowse -mountOptions owners -mountPoint "$mnt" "$vol" >"$out/mount$1.txt" 2>&1; then
		sudo python3 "$h/manifest.py" --image "$name" --root "$mnt" --device "$vol" --container-offset "$offset" \
			--passphrase "$pass" -o "$out/manifest$1.json" 2>"$out/manifest$1.err" || true
		# The patched file once more, alone, in case the walk stopped before it.
		{ sudo shasum -a 256 "$mnt$target" || echo "read failed: $?"; } >"$out/target$1.txt" 2>&1
		diskutil unmount "$mnt" >/dev/null 2>&1 || diskutil unmount force "$mnt" >/dev/null 2>&1
	fi
}

check 1
{
	unlock
	if diskutil mount nobrowse -mountOptions owners -mountPoint "$mnt" "$vol"; then
		sudo python3 - "$mnt" "$target" <<-'PY'
			import fcntl, os, sys
			mnt, target = sys.argv[1], sys.argv[2]
			fd = os.open(os.path.join(mnt, "new.txt"), os.O_WRONLY | os.O_CREAT, 0o644)
			os.write(fd, bytes(range(256)) * 19 + bytes(136))
			fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
			os.close(fd)
			try:
			    fd = os.open(mnt + target, os.O_WRONLY)
			    print("pwrite", os.pwrite(fd, b"RUSS", 0))
			    fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
			    os.close(fd)
			except OSError as e:
			    print("write to the patched file failed:", e)
		PY
		diskutil unmount "$mnt" || diskutil unmount force "$mnt"
	else
		echo "read-write mount failed"
	fi
} >"$out/write.txt" 2>&1
check 2
"$h/detach.sh" "$image"
cp -c "$image" "$out/after.img"
