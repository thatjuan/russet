#!/bin/bash
# run.sh [<vm>...]: run the free-queue experiment in each VM (default russet-macos27, then
# russet-macos26), one at a time, under the harness lock:
#
#   harness/locked.sh harness/experiments/free-queues/run.sh
#
# For each VM: revert it to "clean", push guest.py, run the workloads below, pull their
# folders back as one archive, shut the VM down and unpack into
# target/experiments/free-queues/<vm>/<run>/. Then analyze.py summarizes each run into
# results/<vm>-<run>.json and .txt beside this script.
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

# name, image size, workload, count, copy every, pause after each step (seconds)
runs=(
	"small-churn 40m churn 200 1 0"
	"pool-churn 1200m churn 200 1 0"
	"slow-churn 1200m churn 40 1 0.5"
	"full-churn 40m fill-churn 200 1 0"
	"small-create 40m create 2000 5 0"
	"pool-create 1200m create 2000 10 0"
)

for vm in "$@"; do
	out=$root/target/experiments/free-queues/$vm
	rm -rf "$out"
	mkdir -p "$out"
	"$vmsh" revert "$vm"
	ok=yes
	guest=$("$vmsh" push "$vm" "$here/guest.py") || ok=no
	for r in "${runs[@]}"; do
		read -r name size workload count every pause <<<"$r"
		[[ $ok == yes ]] || break
		echo "$vm: $name"
		"$vmsh" run "$vm" python3 "$guest" "exp/$name" "$size" "$workload" "$count" "$every" "$pause" || ok=no
	done
	[[ $ok == yes ]] && { "$vmsh" run "$vm" tar -C exp --exclude mnt -czf - . | tar -C "$out" -xmzf - || ok=no; }
	"$vmsh" stop "$vm"
	[[ $ok == yes ]] || { echo "run.sh: $vm failed" >&2; exit 1; }
done

cd "$root"
cargo build -q -p russet-probe
mkdir -p "$here/results"
for vm in "$@"; do
	for r in "${runs[@]}"; do
		read -r name _ <<<"$r"
		python3 "$here/analyze.py" "target/experiments/free-queues/$vm/$name" "$here/results/$vm-$name"
	done
done
