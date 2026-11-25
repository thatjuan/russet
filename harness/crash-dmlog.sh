#!/bin/bash
# crash-dmlog.sh [<workload>...]: check that what RecordingDevice records is what reaches
# the kernel (#71). Run on spider from the repository root; it needs sudo.
#
#   cargo xtask spider -- harness/crash-dmlog.sh
#
# For each crash workload, copies the gpt fixture
# to a loop device, puts a dm-log-writes target in front of it with a second loop device
# for the log, runs the workload with `opfuzz device-log` on the dm device, removes the
# target and compares the two logs with dmlog.py. The writer runs on the block device
# through FileDevice, as a mount's writes do: `russet mount --read-write` refuses block
# devices in stage 1, and an image on a file system would mix that file system's own
# writes into the log.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q --release -p russet-opfuzz)
opfuzz=$root/target/release/opfuzz
# By default ten that write: single creations, mkdir and symlink with fsync, a file
# created then written with and without an fsync between, the case collision of A and a,
# and a large write into the second directory.
[[ $# -gt 0 ]] || set -- 0 1 3 5 66 67 68 69 361 999

work=$(mktemp -d)
name=russet-dmlog-$$
cleanup() {
	sudo dmsetup remove "$name" 2>/dev/null || true
	for dev in ${data:-} ${log:-}; do sudo losetup -d "$dev" 2>/dev/null || true; done
	rm -rf "$work"
}
trap cleanup EXIT
gzip -dc "$root/fixtures/out/gpt.img.gz" >"$work/template.img"
status=0
for workload in "$@"; do
	cp "$work/template.img" "$work/data.img"
	rm -f "$work/log.img"
	truncate -s 256M "$work/log.img"
	data=$(sudo losetup -f --show "$work/data.img")
	log=$(sudo losetup -f --show "$work/log.img")
	sudo dmsetup create "$name" --table "0 $(sudo blockdev --getsz "$data") log-writes $data $log"
	sudo "$opfuzz" device-log "/dev/mapper/$name" --workload "$workload" >"$work/recorded.jsonl"
	# udev may still be probing the new device.
	sudo udevadm settle
	sudo dmsetup remove --retry "$name"
	sudo losetup -d "$data" "$log"
	data="" log=""
	if verdict=$(python3 "$here/dmlog.py" "$work/recorded.jsonl" "$work/log.img"); then
		echo "workload $workload: $verdict"
	else
		echo "workload $workload: DIFFERS" >&2
		status=1
	fi
done
exit $status
