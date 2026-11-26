#!/bin/bash
# run.sh [<vm>...]: run the empty-parent capture in each VM (default russet-macos27, then
# russet-macos26), one at a time, from spider or main-mac, under the harness lock:
#
#   harness/locked.sh harness/experiments/empty-parent/run.sh
#
# For each VM: revert it to "clean", run guest/empty-parent.sh, pull its five images and
# their fsck_apfs output into target/experiments/empty-parent/<vm>/, and shut the VM down.
# Then `probe trees` describes each image's trees, and analyze.py summarizes them in
# results/<vm>.json and results/<vm>.txt beside this script.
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
	out=$root/target/experiments/empty-parent/$vm
	rm -rf "$out"
	mkdir -p "$out"
	"$vmsh" revert "$vm"
	ok=yes
	"$vmsh" run "$vm" harness/empty-parent.sh >/dev/null &&
		"$vmsh" pull "$vm" empty-parent "$out" || ok=no
	"$vmsh" stop "$vm"
	[[ $ok == yes ]] || { echo "run.sh: $vm failed" >&2; exit 1; }
done

cd "$root"
cargo build -q -p russet-probe
mkdir -p "$here/results"
for vm in "$@"; do
	dir=target/experiments/empty-parent/$vm/empty-parent
	for state in base index root pair single; do
		target/debug/probe trees "$dir/$state.img" >"$dir/$state.trees.json"
	done
	python3 "$here/analyze.py" "$dir" "$here/results/$vm"
done
