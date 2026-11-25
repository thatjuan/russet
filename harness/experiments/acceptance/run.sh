#!/bin/bash
# run.sh [<vm>...]: run the acceptance experiment in each VM (default russet-macos27, then
# russet-macos26), one at a time, from spider, under the harness lock:
#
#   harness/locked.sh harness/experiments/acceptance/run.sh
#
# Makes each variant of `accept` from fixtures/out/plain-ci.img.gz into
# target/experiments/acceptance/variants/ and runs `russet check` on it. Then for each VM:
# revert, push guest.sh, check and write every variant on macOS, and make the file-events
# variant: plain-ci mounted read-write and written once on macOS, so that it has a
# .fseventsd log, pulled back, given the base commit here, and checked on macOS with
# guest.sh's "events" step, and the same image without our commit as a control. Pulls ~/out into target/experiments/acceptance/<vm>/ and shuts
# the VM down. analyze.py then writes results/<vm>.txt and .json beside this script.
set -euo pipefail
# A shell started by ssh may not have rustup's cargo on its PATH.
PATH=$PATH:$HOME/.cargo/bin

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
vmsh=$root/harness/vm.sh
work=$root/target/experiments/acceptance
variants=(base noblock0 nostamp many split single empty emptied)

(cd "$root" && cargo build -q -p russet-accept -p russet -p russet-probe)
bin=$root/target/debug
rm -rf "$work/variants"
mkdir -p "$work/variants" "$here/results"
gzip -dc "$root/fixtures/out/plain-ci.img.gz" >"$work/plain-ci.img"
for v in "${variants[@]}"; do
	cp "$work/plain-ci.img" "$work/variants/$v.img"
	"$bin/accept" "$work/variants/$v.img" "$v" >"$work/variants/$v.accept.txt"
	"$bin/russet" check "$work/variants/$v.img" >"$work/variants/$v.check.txt" || true
done

# shellcheck source=../../lock.sh
source "$root/harness/lock.sh"
harness_lock "$@"
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26

for vm in "$@"; do
	out=$work/$vm
	rm -rf "$out"
	mkdir -p "$out"
	"$vmsh" revert "$vm"
	ok=yes
	g=$("$vmsh" push "$vm" "$here/guest.sh") || ok=no
	for v in "${variants[@]}"; do
		[[ $ok == yes ]] || break
		echo "$vm: $v"
		img=$("$vmsh" push "$vm" "$work/variants/$v.img") && "$vmsh" run "$vm" bash "$g" "$img" "$v" || ok=no
	done
	if [[ $ok == yes ]]; then
		echo "$vm: events"
		cp "$work/plain-ci.img" "$out/events-src.img"
		src=$("$vmsh" push "$vm" "$out/events-src.img") &&
			"$vmsh" run "$vm" bash -c 'c=$(~/harness/attach.sh "$1") && m=$(~/harness/mount.sh -w "${c}s1") &&
				echo before | sudo tee "$m/mac-before" >/dev/null && diskutil unmount "$m" >/dev/null && ~/harness/detach.sh "$1"' _ "$src" &&
			"$vmsh" pull "$vm" "$src" "$out/pulled" &&
			cp "$out/pulled/events-src.img" "$out/pulled-src.img" &&
			mv "$out/pulled/events-src.img" "$out/events.img" &&
			"$bin/accept" "$out/events.img" base >"$out/events.accept.txt" &&
			{ "$bin/russet" check "$out/events.img" >"$out/events.check.txt" || true; } &&
			img=$("$vmsh" push "$vm" "$out/events.img") &&
			"$vmsh" run "$vm" bash "$g" "$img" events events || ok=no
		# The control: the same image as macOS left it, without our commit.
		echo "$vm: events-control"
		cp "$out/pulled-src.img" "$out/events-control.img" 2>/dev/null || true
		[[ $ok == yes ]] && img=$("$vmsh" push "$vm" "$out/events-control.img") &&
			"$vmsh" run "$vm" bash "$g" "$img" events-control events || ok=no
	fi
	[[ $ok == yes ]] && { "$vmsh" run "$vm" tar -C out -czf - . | tar -C "$out" -xmzf - || ok=no; }
	"$vmsh" stop "$vm"
	[[ $ok == yes ]] || { echo "run.sh: $vm failed" >&2; exit 1; }
done

for vm in "$@"; do
	python3 "$here/analyze.py" "$work" "$vm" "$here/results/$vm"
done
