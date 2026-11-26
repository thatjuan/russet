#!/bin/bash
# run.sh [<vm>...]: run guest.py in each VM (default russet-macos27, then russet-macos26)
# under the harness lock, and write its lines to results/<vm>.jsonl beside this script.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
vmsh=$root/harness/vm.sh
# shellcheck source=../../lock.sh
source "$root/harness/lock.sh"
harness_lock "$@"
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
mkdir -p "$here/results"
for vm in "$@"; do
	"$vmsh" revert "$vm"
	guest=$("$vmsh" push "$vm" "$here/guest.py")
	"$vmsh" run "$vm" python3 "$guest" exp >"$here/results/$vm.jsonl" || { "$vmsh" stop "$vm"; exit 1; }
	"$vmsh" run "$vm" sw_vers -productVersion >"$here/results/$vm.version"
	"$vmsh" stop "$vm"
done
