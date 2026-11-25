#!/bin/bash
# queue-drain.sh <target> [<template>]: whether macOS releases the blocks russet's writer
# put on the main free queue (#72). Run on spider:
#
#   harness/queue-drain.sh russet-macos27
#
# The round trips' macOS sessions are a few transactions long, and in them macOS releases
# nothing from the main free queue, its own entries included. This runs a longer one. On
# a copy of the template (default plain-ci) russet applies 60 generated operations. Then on
# <target>, under its harness lock, macOS mounts the volume read-write, writes and
# deletes 2 MiB thirty times with a sync after each, idles two minutes, unmounts and runs
# fsck_apfs -n -W. Prints the queue's blocks before and after, all of them and those
# freed by russet's transactions, and exits 1 if fsck_apfs or russet check complains.
set -euo pipefail
[[ $# -ge 1 && $# -le 2 ]] || { echo "usage: queue-drain.sh <target> [<template>]" >&2; exit 2; }
target=$1 template=${2:-plain-ci}
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q --release -p russet -p russet-roundtrip -p russet-opfuzz)
bin=$root/target/release
# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$target" "$0" "$@"

work=$root/target/queue-drain/${target//:/-}
rm -rf "$work"
mkdir -p "$work"
gunzip -c "$root/fixtures/out/$template.img.gz" | cp --sparse=always /dev/stdin "$work/q.img"
xid() { "$bin/russet" info "$1" | sed -n 's/.* xid \([0-9]*\)$/\1/p'; }
first=$(xid "$work/q.img")
"$bin/roundtrip" ops "$root/fixtures/out/$template.manifest.json" 1 --count 60 >"$work/ops.jsonl"
"$bin/opfuzz" apply "$work/q.img" "$work/ops.jsonl" >"$work/applied.txt"
last=$(xid "$work/q.img")

# queue <image>: the queue's blocks, and those freed by russet's xids, first+1 to last.
queue() {
	"$bin/roundtrip" queue "$1" | awk -v a="$first" -v b="$last" '
		NR == 1 { total = $1 }
		NR > 1 { x = $2 + 0; if (x > a && x <= b) ours += $3; if (!oldest) oldest = x }
		END { printf "%d blocks, %d of them freed by russet (xids %d to %d), oldest xid %d\n", total, ours, a + 1, b, oldest }'
}
echo "after russet: $(queue "$work/q.img")"

"$here/vm.sh" revert "$target"
guest=$("$here/vm.sh" push "$target" "$work/q.img")
# shellcheck disable=SC2016 # expanded in the guest
"$here/vm.sh" run "$target" /bin/bash -c '
	set -euo pipefail
	c=$(harness/attach.sh "$1")
	m=$(harness/mount.sh -w "${c}s1")
	for i in $(seq 1 30); do
		sudo dd if=/dev/urandom of="$m/fill$i" bs=1m count=2 status=none
		sync
		sudo rm "$m/fill$i"
		sync
		sleep 2
	done
	sleep 120
	diskutil unmount "$m" >/dev/null
	harness/fsck.sh "$c" >"$1.fsck.txt" || status=$?
	harness/detach.sh "$1"
	exit "${status:-0}"' _ "$guest" || failed=1
"$here/vm.sh" pull "$target" "$guest" "$work/after"
"$here/vm.sh" pull "$target" "$guest.fsck.txt" "$work/after"
"$here/vm.sh" stop "$target"
echo "after macOS ($target, xid $(xid "$work/after/q.img")): $(queue "$work/after/q.img")"
tail -1 "$work/after/q.img.fsck.txt"
"$bin/russet" check "$work/after/q.img" | tail -1
"$bin/russet" check "$work/after/q.img" >/dev/null || failed=1
exit "${failed:-0}"
