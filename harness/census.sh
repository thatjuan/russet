#!/bin/bash
# census.sh [<op>...]: perform each operation on macOS and take the census of what it wrote
# (`russet census`), in each VM (RUSSET_CENSUS_VMS, default russet-macos27 then
# russet-macos26). With no ops, every op guest/census-op.sh lists.
#
#   harness/census.sh create rename-across
#
# For each VM, under the harness lock: revert it to "clean", run guest/census-op.sh for each
# op (a fresh image, the baseline, the op, a copy of each state, fsck_apfs of each), pull the
# two states, and shut it down. Then, on this host, `russet census` of each pair as a table
# and as JSON. Results go to target/harness/census/<vm>/<op>/: before.img, after.img, their
# fsck output, census.txt and census.json. An open.img also gets census-open.txt and
# census-open.json, covering the state before the open descriptor was closed.
# Exits 1 if any op failed.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
results=$root/target/harness/census
read -r -a vms <<<"${RUSSET_CENSUS_VMS:-russet-macos27 russet-macos26}"
if [[ $# -eq 0 ]]; then
	# shellcheck disable=SC2046 # one op per word
	set -- $("$here/guest/census-op.sh" 2>&1 | awk 'NR > 1 { print $1 }')
fi

# Built before the lock is taken, so the VMs wait for nothing but the census itself. A
# shell started by ssh may not have rustup's cargo on its PATH.
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q -p russet)
russet=$root/target/debug/russet

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "${vms[*]}" "$@"

status=0
for vm in "${vms[@]}"; do
	"$here/vm.sh" revert "$vm"
	for op in "$@"; do
		out=$results/$vm/$op
		rm -rf "$out"
		mkdir -p "$results/$vm"
		if "$here/vm.sh" run "$vm" harness/census-op.sh "$op" >/dev/null &&
			"$here/vm.sh" pull "$vm" "census/$op" "$results/$vm"; then
			echo "$vm: $op done"
		else
			echo "$vm: $op FAILED" >&2
			status=1
		fi
	done
	"$here/vm.sh" stop "$vm"
	for op in "$@"; do
		out=$results/$vm/$op
		[[ -f $out/after.img ]] || continue
		# An enc-* op's volume opens with census-op.sh's passphrase.
		unlock=()
		if [[ $op == enc-* ]]; then
			printf census-passphrase >"$out/passphrase"
			unlock=(--passphrase-file "$out/passphrase")
		fi
		"$russet" census "${unlock[@]}" "$out/before.img" "$out/after.img" >"$out/census.txt"
		"$russet" census "${unlock[@]}" --json "$out/before.img" "$out/after.img" >"$out/census.json"
		if [[ -f $out/open.img ]]; then
			"$russet" census "${unlock[@]}" "$out/before.img" "$out/open.img" >"$out/census-open.txt"
			"$russet" census "${unlock[@]}" --json "$out/before.img" "$out/open.img" >"$out/census-open.json"
		fi
	done
done
exit $status
