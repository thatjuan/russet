#!/bin/bash
# damage.sh [<fault>...]: what fsck_apfs says of each damaged copy of plain-cs that
# harness/damage makes (all of them when none is named), and what `russet check` says,
# in each VM (RUSSET_DAMAGE_VMS, default russet-macos27 then russet-macos26).
#
#   harness/damage.sh
#
# Makes the damaged images and the checker's report of each on this host, then, under the
# harness lock, reverts each VM, runs guest/fsck-image.sh on the clean image and every
# damaged one, and shuts it down. Results go to target/damage/: <fault>.img, <fault>.check
# (russet check's output) and <vm>/<fault>.fsck.txt.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
out=$root/target/damage
read -r -a vms <<<"${RUSSET_DAMAGE_VMS:-russet-macos27 russet-macos26}"
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q -p russet-damage -p russet)
damage=$root/target/debug/damage
russet=$root/target/debug/russet
if [[ $# -eq 0 ]]; then
	# shellcheck disable=SC2046 # one fault name per word
	set -- $("$damage" list | cut -f1)
fi

rm -rf "$out"
mkdir -p "$out"
gzip -dc "$root/fixtures/out/plain-cs.img.gz" >"$out/raw.img"
cp --sparse=always "$out/raw.img" "$out/clean.img" 2>/dev/null || cp "$out/raw.img" "$out/clean.img"
rm "$out/raw.img"
"$russet" check "$out/clean.img" >"$out/clean.check" || true
for fault in "$@"; do
	"$damage" "$out/clean.img" "$fault" "$out/$fault.raw"
	cp --sparse=always "$out/$fault.raw" "$out/$fault.img" 2>/dev/null || mv "$out/$fault.raw" "$out/$fault.img"
	rm -f "$out/$fault.raw"
	"$russet" check "$out/$fault.img" >"$out/$fault.check" || true
done

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "${vms[*]}" "$@"
for vm in "${vms[@]}"; do
	mkdir -p "$out/$vm"
	"$here/vm.sh" revert "$vm"
	for name in clean "$@"; do
		guest_image=$("$here/vm.sh" push "$vm" "$out/$name.img")
		"$here/vm.sh" run "$vm" harness/fsck-image.sh "$guest_image" >"$out/$vm/$name.fsck.txt" 2>&1 || true
		"$here/vm.sh" run "$vm" rm -f "$guest_image"
		echo "$vm: $name: $(tail -1 "$out/$vm/$name.fsck.txt")"
	done
	"$here/vm.sh" stop "$vm"
done
