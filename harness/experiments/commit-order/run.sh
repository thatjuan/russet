#!/bin/bash
# run.sh [<vm>...]: run the commit-order experiment in each VM (default russet-macos27, then
# russet-macos26), one at a time, from spider or main-mac, under the harness lock:
#
#   harness/locked.sh harness/experiments/commit-order/run.sh
#
# For each VM: revert it to "clean", push guest.py, run it twice (plain, then with fs_usage
# tracing), pull both run folders back as one archive, shut the VM down, and unpack into
# target/experiments/commit-order/<vm>/{plain,trace}/. Then analyze.py summarizes each run
# into results/<vm>-<run>.json and .txt beside this script.
set -euo pipefail
# A shell started by ssh may not have rustup's cargo on its PATH.
PATH=$PATH:$HOME/.cargo/bin

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
vmsh=$root/harness/vm.sh
# shellcheck source=../../lock.sh
source "$root/harness/lock.sh"
harness_lock "$@"
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26

for vm in "$@"; do
	out=$root/target/experiments/commit-order/$vm
	rm -rf "$out"
	mkdir -p "$out"
	"$vmsh" revert "$vm"
	ok=yes
	guest=$("$vmsh" push "$vm" "$here/guest.py") &&
		"$vmsh" run "$vm" python3 "$guest" exp/plain &&
		"$vmsh" run "$vm" python3 "$guest" exp/trace --trace &&
		"$vmsh" run "$vm" tar -C exp -czf - plain trace | tar -C "$out" -xmzf - ||
		ok=no
	"$vmsh" stop "$vm"
	[[ $ok == yes ]] || { echo "run.sh: $vm failed" >&2; exit 1; }
done

cd "$root"
cargo build -q -p russet-probe -p russet
mkdir -p "$here/results"
for vm in "$@"; do
	for run in plain trace; do
		python3 "$here/analyze.py" "target/experiments/commit-order/$vm/$run" \
			"$here/results/$vm-$run"
	done
done
