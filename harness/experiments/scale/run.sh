#!/bin/bash
# run.sh: run the scale experiment in russet-macos27, from spider, under the harness lock:
#
#   harness/locked.sh harness/experiments/scale/run.sh
#
# Reverts the VM, pushes guest.py, runs its four jobs (format at 1 GiB to 8 TiB, the 20 GiB
# chunk-info run, the 4 GiB fill, the 8 TiB run near the end), pulls the copies back
# (sparse, compressed) into target/experiments/scale/, shuts the VM down, and has
# analyze.py write results/scale.json and .txt beside this script.
set -euo pipefail
# A shell started by ssh may not have rustup's cargo on its PATH.
PATH=$PATH:$HOME/.cargo/bin

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
vmsh=$root/harness/vm.sh
# shellcheck source=../../lock.sh
source "$root/harness/lock.sh"
harness_lock "$@"
vm=russet-macos27
out=$root/target/experiments/scale

rm -rf "$out"
mkdir -p "$out"
"$vmsh" revert "$vm"
ok=yes
g=$("$vmsh" push "$vm" "$here/guest.py") || ok=no
for job in "format 1g 20g 200g 2t 8t" cibs fill end; do
	[[ $ok == yes ]] || break
	echo "$vm: $job"
	# shellcheck disable=SC2086 # the job's words are its arguments
	"$vmsh" run "$vm" python3 "$g" exp $job || ok=no
done
# bsdtar stores the holes it finds, and GNU tar restores them.
[[ $ok == yes ]] && { "$vmsh" run "$vm" tar -C exp --exclude '*.mnt' --exclude '*.backing' -czf - . | tar -C "$out" -xmzf - || ok=no; }
"$vmsh" stop "$vm"
[[ $ok == yes ]] || { echo "run.sh: failed" >&2; exit 1; }

cd "$root"
cargo build -q -p russet-probe -p russet
mkdir -p "$here/results"
python3 "$here/analyze.py" "$out" "$here/results/scale"
