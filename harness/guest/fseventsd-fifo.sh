#!/bin/bash
# fseventsd-fifo.sh <enc-new-100.img>: whether macOS's own unmount hangs after a FIFO is
# renamed over the newest log in .fseventsd (#74). It runs on copies of the macOS-made
# fixture, mounted as the round trip mounts it, with a regular file first as a control.
# No russet code is involved. On macOS 27.2.1 the control unmounted in 10 s and the FIFO's
# unmount was still waiting, with fseventsd in uninterruptible sleep, when stopped. Run
# from spider, where the VM must be stopped afterwards since the unmount never returns:
#
#   harness/locked.sh --target russet-macos27 bash -c 'harness/vm.sh revert russet-macos27 &&
#     g=$(harness/vm.sh push russet-macos27 enc-new-100.img) &&
#     harness/vm.sh run russet-macos27 /bin/bash harness/fseventsd-fifo.sh "$g";
#     harness/vm.sh stop russet-macos27'
#
# The volume's passphrase is enc-new-100's.
set -u
here=$(cd "$(dirname "$0")" && pwd)
try() { # try <kind>
	local img=$HOME/images/fifo-$1.img
	cp "$src" "$img"
	local container; container=$("$here/attach.sh" "$img")
	local volume=${container}s1
	diskutil apfs unlockVolume "$volume" -user disk -passphrase test-passphrase-5 -nomount >/dev/null
	local mnt; mnt=$("$here/mount.sh" -w "$volume")
	sudo ls -la "$mnt/.fseventsd" | tail -n +4
	if [[ $1 == fifo ]]; then sudo mkfifo "$mnt/x"; else sudo touch "$mnt/x"; fi
	# The fixture's newest log, as macOS left it.
	sudo mv "$mnt/x" "$mnt/.fseventsd/00000000002eb777" && echo "$1: moved"
	diskutil unmount "$mnt" & local pid=$!
	for i in $(seq 180); do
		kill -0 $pid 2>/dev/null || { echo "$1: unmount returned after ${i}s"; "$here/detach.sh" "$img"; return 0; }
		sleep 1
	done
	echo "$1: unmount still running after 180s"
	ps -o pid,stat,etime,command -p "$(pgrep -d, -f 'fseventsd|diskutil unmount')"
	return 1
}
src=$1
try file && try fifo
