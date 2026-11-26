#!/bin/bash
# run.sh [<vm>...]: run the checkpoint-map experiment in each VM (default russet-macos27,
# then russet-macos26), one at a time, under the harness lock:
#
#   harness/experiments/checkpoint-map/run.sh
#
# The guest examines its images with russet and probe built for macOS, which must be in
# target/darwin/ (`cargo build --release -p russet -p russet-probe` on a Mac, then copy
# target/release/{russet,probe} there). For each VM: revert it to "clean", push guest.py and
# the binaries, run guest.py, pull its folder back into
# target/experiments/checkpoint-map/<vm>-<size>/, and shut the VM down. analyze.py then writes
# results/<vm>-<size>.json and .txt beside this script. KEEP=1 also brings back the image before
# the deletes and every checkpoint with more than one map block, gzipped.
# CPM_SIZE (default 4g) and CPM_FILES (default 70000) set the image and the file count;
# PARTIAL=0 skips the commits cut short before their flush.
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

for vm in "$@"; do
	out=$root/target/experiments/checkpoint-map/$vm-${CPM_SIZE:-4g}
	rm -rf "$out"
	mkdir -p "$out"
	"$vmsh" revert "$vm"
	ok=yes
	guest=$("$vmsh" push "$vm" "$here/guest.py") || ok=no
	for bin in russet probe; do
		[[ $ok == yes ]] && { "$vmsh" push "$vm" "$root/target/darwin/$bin" >/dev/null || ok=no; }
	done
	[[ $ok == yes ]] && { "$vmsh" run "$vm" env KEEP="${KEEP:-0}" PARTIAL="${PARTIAL:-1}" python3 "$guest" exp "${CPM_SIZE:-4g}" "${CPM_FILES:-70000}" images || ok=no; }
	[[ $ok == yes ]] && { "$vmsh" run "$vm" tar -C exp --exclude mnt -cf - . | tar -C "$out" -xmf - || ok=no; }
	"$vmsh" stop "$vm"
	[[ $ok == yes ]] || { echo "run.sh: $vm failed" >&2; exit 1; }
done

mkdir -p "$here/results"
for vm in "$@"; do
	python3 "$here/analyze.py" "$root/target/experiments/checkpoint-map/$vm-${CPM_SIZE:-4g}" "$here/results/$vm-${CPM_SIZE:-4g}"
done
