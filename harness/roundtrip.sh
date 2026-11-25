#!/bin/bash
# roundtrip.sh <image> <expected manifest> [<vm>...]: check one image in each VM against its
# manifest, one VM at a time (default russet-macos27, then russet-macos26).
#
#   harness/roundtrip.sh fixtures/out/plain-ci.img.gz fixtures/out/plain-ci.manifest.json
#
# For each VM: revert it to "clean" (which starts it and copies guest/ in), push the image
# (gunzipped first if it ends in .gz), run guest/check.sh there (attach, fsck_apfs, read-only
# mount, manifest, detach), pull its fsck output and manifest back, shut the VM down and
# compare the manifest with compare.py. Results go to target/harness/<vm>/. Prints how long
# the revert, the round trip itself (push to pull) and the shutdown took, and exits 1 if any
# VM failed. It holds the harness lock (lock.sh) for the whole run.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
results=$(cd "$here/.." && pwd)/target/harness
[[ $# -ge 2 ]] || {
	echo "usage: roundtrip.sh <image> <expected manifest> [<vm>...]" >&2
	exit 2
}
image=$1 expected=$2
shift 2
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$*" "$image" "$@"

name=$(basename "$image")
name=${name%.gz}
name=${name%.img}
read -r offset passphrase < <(python3 -c '
import json, sys
m = json.load(open(sys.argv[1]))
print(m["container_offset"], m["volume"]["passphrase"] or "")' "$expected")

work=$(mktemp -d "${TMPDIR:-/tmp}/russet-roundtrip.XXXXXX")
trap 'rm -rf "$work"' EXIT
if [[ $image == *.gz ]]; then
	gzip -dc "$image" >"$work/$name.img"
	image=$work/$name.img
fi

now() { python3 -c 'import time; print(time.time())'; }
took() { python3 -c 'import sys; print(f"{float(sys.argv[2]) - float(sys.argv[1]):.1f}s")' "$1" "$2"; }

status=0
for vm in "$@"; do
	out=$results/$vm
	mkdir -p "$out"
	t0=$(now)
	"$here/vm.sh" revert "$vm"
	t1=$(now)
	# A chain, not a block: set -e does not apply inside a list that ends in ||.
	ok=yes
	guest_image=$("$here/vm.sh" push "$vm" "$image") &&
		"$here/vm.sh" run "$vm" env RUSSET_STAT_FILE="${RUSSET_STAT_FILE:-}" \
			RUSSET_STAT_BLOCKS="${RUSSET_STAT_BLOCKS:-}" \
			harness/check.sh "$guest_image" "$name" "$offset" ${passphrase:+"$passphrase"} &&
		"$here/vm.sh" pull "$vm" "out/$name.fsck.txt" "$out" &&
		"$here/vm.sh" pull "$vm" "out/$name.manifest.json" "$out" ||
		ok=no
	t2=$(now)
	"$here/vm.sh" stop "$vm"
	t3=$(now)
	if [[ $ok == yes ]] && python3 "$here/compare.py" "$expected" "$out/$name.manifest.json"; then
		echo "$vm: $name passed (revert $(took "$t0" "$t1"), round trip $(took "$t1" "$t2"), shut down $(took "$t2" "$t3"))"
	else
		echo "$vm: $name FAILED, see $out" >&2
		status=1
	fi
done
exit $status
