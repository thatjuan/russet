#!/bin/bash
# Break the fixtures' clones from both sides and check that only the written inode changes.
# On plain-ci and enc-new-100: russet writes inside the clone, and separately truncates the
# source to zero, and each macOS release checks the image and hashes both files; each macOS
# release writes inside the clone, and russet checks the image and hashes both files.
# Run on spider with a built russet, under harness/locked.sh for the VMs given (default both).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
russet=${RUSSET_BIN_DIR:-$root/target/debug}/russet
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-clone.XXXXXX")
mnt=$work/mnt
mkdir "$mnt"
active=
cleanup() {
	if mountpoint -q "$mnt"; then "$russet" unmount "$mnt" || fusermount3 -uz "$mnt"; fi
	if [[ -n $active ]]; then "$here/vm.sh" stop "$active"; fi
	rm -rf "$work"
}
trap cleanup EXIT

# edit <image> <hashes file> <python body>: mount <image> read-write, run the body with
# `root`, `base` (the fixture's bytes of clones/original) and `patched(at, bytes)` in scope,
# then write the expected hashes of clones/clone and clones/original to <hashes file>.
edit() {
	"$russet" mount "${opts[@]}" "$1" "$mnt" --read-write=require
	python3 - "$mnt" "$2" "$3" <<'PY'
import hashlib, os, sys
from pathlib import Path
root, out, body = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
base = (root / "clones/original").read_bytes()
assert (root / "clones/clone").read_bytes() == base
def patched(at, patch):
    return base[:at] + patch + base[at + len(patch):]
expected = {}
exec(body)
for name in ("clone", "original"):
    assert (root / "clones" / name).read_bytes() == expected[name], name
out.write_text("".join(hashlib.sha256(expected[n]).hexdigest() + "\n" for n in ("clone", "original")))
PY
	"$russet" unmount "$mnt"
	"$russet" check "${opts[@]}" "$1"
}

# shellcheck disable=SC2034 # The bodies run in edit's Python.
write_clone='
with (root / "clones/clone").open("r+b", buffering=0) as f:
    f.seek(65535)
    f.write(b"russet partial write")
    os.fsync(f.fileno())
expected = {"clone": patched(65535, b"russet partial write"), "original": base}
'
# shellcheck disable=SC2034
truncate_source='
os.truncate(root / "clones/original", 0)
expected = {"clone": base, "original": b""}
'

for fixture in plain-ci enc-new-100; do
	source=$root/fixtures/out/$fixture
	pass=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["volume"]["passphrase"] or "")' "$source.manifest.json")
	opts=()
	if [[ -n $pass ]]; then
		printf '%s\n' "$pass" >"$work/passphrase"
		opts=(--passphrase-file "$work/passphrase")
	fi
	# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
	gzip -dc "$source.img.gz" | cp --sparse=always /dev/stdin "$work/$fixture.img"
	for case in write_clone truncate_source; do
		cp --sparse=always "$work/$fixture.img" "$work/$fixture-$case.img"
		edit "$work/$fixture-$case.img" "$work/$fixture-$case.sha" "${!case}"
		echo "$fixture: russet $case passed its own check"
	done
	"$russet" mount "${opts[@]}" "$work/$fixture.img" "$mnt"
	python3 - "$mnt" "$work/$fixture-macos.sha" <<'PY'
import hashlib, sys
from pathlib import Path
root, out = Path(sys.argv[1]), Path(sys.argv[2])
base = (root / "clones/original").read_bytes()
patch = b"macOS partial write"
clone = base[:65535] + patch + base[65535 + len(patch):]
out.write_text(hashlib.sha256(clone).hexdigest() + "\n" + hashlib.sha256(base).hexdigest() + "\n")
PY
	fusermount3 -u "$mnt"
done

for vm in "$@"; do
	"$here/vm.sh" revert "$vm"
	active=$vm
	for fixture in plain-ci enc-new-100; do
		pass=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["volume"]["passphrase"] or "")' "$root/fixtures/out/$fixture.manifest.json")
		for case in write_clone truncate_source; do
			image=$("$here/vm.sh" push "$vm" "$work/$fixture-$case.img")
			"$here/vm.sh" run "$vm" harness/clone-edit.sh "$image" "$pass" hash | diff - "$work/$fixture-$case.sha"
			"$here/vm.sh" run "$vm" rm -f "$image"
			echo "$vm: $fixture after russet $case passed fsck_apfs with the expected hashes"
		done
		cp --sparse=always "$work/$fixture.img" "$work/$fixture-macos.img"
		image=$("$here/vm.sh" push "$vm" "$work/$fixture-macos.img")
		"$here/vm.sh" run "$vm" harness/clone-edit.sh "$image" "$pass" write
		"$here/vm.sh" pull "$vm" "$image" "$work"
		"$here/vm.sh" run "$vm" rm -f "$image"
		opts=()
		if [[ -n $pass ]]; then
			printf '%s\n' "$pass" >"$work/passphrase"
			opts=(--passphrase-file "$work/passphrase")
		fi
		"$russet" check "${opts[@]}" "$work/$fixture-macos.img"
		"$russet" mount "${opts[@]}" "$work/$fixture-macos.img" "$mnt"
		sha256sum "$mnt/clones/clone" "$mnt/clones/original" | awk '{print $1}' | diff - "$work/$fixture-macos.sha"
		fusermount3 -u "$mnt"
		rm "$work/$fixture-macos.img"
		echo "$vm: russet read $fixture after the macOS clone write with the expected hashes"
	done
	"$here/vm.sh" stop "$vm"
	active=
done
echo "all clone round trips passed"
