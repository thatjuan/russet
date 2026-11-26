#!/bin/bash
# large-delete-batch.sh [<vm>...]: macOS's view of russet's batched large delete
# (docs/format/large-delete.md). Run on spider, under harness/locked.sh for the VMs given
# (default both). crates/russet-write/tests/large_delete.rs deletes a file of 1,200
# fragments in batches and keeps the image after the first batch and the final one, in
# a temporary directory. On each VM: fsck_apfs -n -W passes the final image; it passes
# the intermediate one, a writable mount then finishes the delete, and fsck_apfs passes
# again. Back on Linux, `russet check` passes the image macOS finished. Exits 1 if
# anything fails.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
PATH=$PATH:$HOME/.cargo/bin
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-large-delete.XXXXXX")
trap 'rm -rf "$work"' EXIT
dir=$work/images
(cd "$root" && cargo build -q -p russet &&
	RUSSET_LARGE_DELETE_OUT="$dir" cargo test -q -p russet-write --test large_delete)
russet=$root/target/debug/russet
"$russet" check "$dir/intermediate.img" >/dev/null && "$russet" check "$dir/final.img"
for vm in "$@"; do
	(
		"$here/vm.sh" revert "$vm"
		trap '"$here/vm.sh" stop "$vm"' EXIT
		final=$("$here/vm.sh" push "$vm" "$dir/final.img")
		out=$("$here/vm.sh" run "$vm" harness/fsck-image.sh "$final")
		[[ $(tail -1 <<<"$out") == "exit 0" ]] || { echo "$out"; exit 1; }
		cp --sparse=always "$dir/intermediate.img" "$work/partial.img"
		partial=$("$here/vm.sh" push "$vm" "$work/partial.img")
		out=$("$here/vm.sh" run "$vm" harness/finish-delete.sh "$partial")
		[[ $(grep -c '^exit 0$' <<<"$out") == 2 ]] || { echo "$out"; exit 1; }
		"$here/vm.sh" pull "$vm" "$partial" "$work"
		"$here/vm.sh" run "$vm" rm -f "$final" "$partial"
		"$russet" check "$work/partial.img"
		"$russet" census "$dir/intermediate.img" "$work/partial.img" >"$work/recovery.txt"
		grep -Eq 'removed +drec 0x3 "0x[0-9a-f]+-dead"$' "$work/recovery.txt"
		echo "$vm: passed the final image, and finished the partial delete"
	)
done
