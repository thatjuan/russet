#!/bin/bash
# run.sh [<vm>...]: run the large-delete experiment in each VM (default russet-macos27, then
# russet-macos26), one at a time, under the harness lock:
#
#   harness/locked.sh harness/experiments/large-delete/run.sh
#
# The guest examines its own images with russet and probe built for macOS, which must be in
# target/darwin/ (`cargo build --release -p russet -p russet-probe` on a Mac, then copy
# target/release/{russet,probe} there), so that only JSON leaves the VM.
#
# For each VM: revert it to "clean", push guest.py and the two binaries, run both layouts,
# pull their folders back, shut the VM down and unpack into
# target/experiments/large-delete/<vm>/<layout>/. Then analyze.py summarizes each run into
# results/<vm>-<layout>.json and .txt beside this script. LARGE_DELETE_KEEP=1 also brings back
# each layout's image before the deletes (base.img.gz) and the mid-delete checkpoints of each
# case that `russet check` flags only for invariant 7, and those whose main free queue passed
# its node limit (<case>-<xid>.img.gz), for running russet on them.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
vmsh=$root/harness/vm.sh
# shellcheck source=../../lock.sh
source "$root/harness/lock.sh"
harness_lock "$@"
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
for bin in russet probe; do
	[[ -x $root/target/darwin/$bin ]] || { echo "run.sh: no target/darwin/$bin" >&2; exit 1; }
done

layouts=(${RUSSET_LARGE_DELETE_LAYOUTS:-contiguous fragmented small})

for vm in "$@"; do
	out=$root/target/experiments/large-delete/$vm
	for layout in "${layouts[@]}"; do rm -rf "${out:?}/$layout"; done
	mkdir -p "$out"
	"$vmsh" revert "$vm"
	ok=yes
	guest=$("$vmsh" push "$vm" "$here/guest.py") || ok=no
	for bin in russet probe; do
		[[ $ok == yes ]] && { "$vmsh" push "$vm" "$root/target/darwin/$bin" >/dev/null || ok=no; }
	done
	for layout in "${layouts[@]}"; do
		[[ $ok == yes ]] || break
		echo "$vm: $layout"
		"$vmsh" run "$vm" env LARGE_DELETE_KEEP="${LARGE_DELETE_KEEP:-0}" python3 "$guest" "exp/$layout" "$layout" images || ok=no
	done
	[[ $ok == yes ]] && { "$vmsh" run "$vm" tar -C exp --exclude mnt -czf - . | tar -C "$out" -xmzf - || ok=no; }
	"$vmsh" stop "$vm"
	[[ $ok == yes ]] || { echo "run.sh: $vm failed" >&2; exit 1; }
done

mkdir -p "$here/results"
for vm in "$@"; do
	for layout in "${layouts[@]}"; do
		python3 "$here/analyze.py" "$root/target/experiments/large-delete/$vm/$layout" "$here/results/$vm-$layout"
	done
done
