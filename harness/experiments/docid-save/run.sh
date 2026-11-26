#!/bin/bash
# run.sh [<vm>...]: an editor's safe save through a read-write russet mount, over a file
# with a document id, and what each macOS release then reads (#186). Run on spider with
# russet built, under the harness lock.
#
# For each VM (default russet-macos27, then russet-macos26), guest.sh makes an image whose
# a/file has a document id. On spider russet mounts a copy read-write, and the save writes
# a/.file.tmp and renames it over a/file. `russet check` must pass, and `russet census`
# lists what changed. Then guest.sh fsck_apfs-checks both images in the VM and reads
# a/file's document id from each. Results go to results/<vm>.jsonl and
# results/<vm>.census.txt beside this script.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
vmsh=$root/harness/vm.sh
russet=$root/target/debug/russet
# shellcheck source=../../lock.sh
source "$root/harness/lock.sh"
harness_lock "$@"
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-docid-save.XXXXXX")
mnt=$work/mnt
cleanup() {
	if mountpoint -q "$mnt"; then sudo fusermount3 -u -z "$mnt" 2>/dev/null || true; fi
	sudo rm -rf "$work"
}
trap cleanup EXIT
mkdir -p "$here/results" "$mnt"
for vm in "$@"; do
	"$vmsh" revert "$vm"
	script=$("$vmsh" push "$vm" "$here/guest.sh")
	"$vmsh" run "$vm" bash "$script" make images/original.img
	"$vmsh" pull "$vm" images/original.img "$work"
	saved=$work/saved.img
	cp --sparse=always "$work/original.img" "$saved"
	sudo "$russet" mount --read-write=require --allow-other "$saved" "$mnt"
	printf 'saved by an editor\n' | sudo tee "$mnt/a/.file.tmp" >/dev/null
	sudo mv "$mnt/a/.file.tmp" "$mnt/a/file"
	sudo "$russet" unmount "$mnt"
	"$russet" check "$saved"
	"$russet" census "$work/original.img" "$saved" >"$here/results/$vm.census.txt"
	pushed=$("$vmsh" push "$vm" "$saved")
	"$vmsh" run "$vm" bash "$script" read images/original.img "$pushed" >"$here/results/$vm.jsonl" ||
		{ "$vmsh" stop "$vm"; exit 1; }
	"$vmsh" run "$vm" sw_vers -productVersion >"$here/results/$vm.version"
	"$vmsh" stop "$vm"
	rm -f "$work/original.img" "$saved"
done
