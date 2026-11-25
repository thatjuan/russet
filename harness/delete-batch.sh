#!/bin/bash
# Apply the Step C cases and check them on Linux and both macOS releases.
# Run on spider with built russet, opfuzz and roundtrip binaries.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
bin=${RUSSET_BIN_DIR:-$root/target/debug}
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-delete.XXXXXX")
trap 'rm -rf "$work"' EXIT

case_image() {
	local template=$1 image="$work/$2.img" expected="$work/$2.json"
	shift 2
	local source="$root/fixtures/out"
	# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
	gzip -dc "$source/$template.img.gz" | cp --sparse=always /dev/stdin "$image"
	python3 - "$@" >"$work/ops.jsonl" <<'PY'
import json, sys
for argument in sys.argv[1:]:
    op, _, path = argument.partition(":")
    item = dict(op=op)
    if op == "close":
        item["handle"] = int(path)
    elif path:
        item["path"] = path
    print(json.dumps(item))
PY
	"$bin/roundtrip" expect "$source/$template.manifest.json" "$work/ops.jsonl" --step C >"$expected"
	"$bin/opfuzz" apply "$image" "$work/ops.jsonl" | tee "$work/out"
	[[ $(wc -l <"$work/out") -eq $(wc -l <"$work/ops.jsonl") ]]
	! grep -q '^Err' "$work/out" || exit 1
	"$bin/russet" check "$image"
	"$bin/russet" verify "$image" --manifest "$expected"
	if [[ ${RUSSET_DELETE_LINUX_ONLY:-0} != 1 ]]; then
		"$here/roundtrip.sh" "$image" "$expected" "${targets[@]}"
	fi
	rm -f "$image"
}

targets=("$@")
case_image plain-ci delete-ordinary \
	open:files/size-4097 unlink:files/size-4097 commit close:0 \
	unlink:sparse/8m-hole unlink:symlinks/dangling rmdir:empty \
	unlink:xattrs/big unlink:rsrc/file unlink:links/a/file unlink:clones/original commit \
	unlink:clones/clone
case_image plain-cs-100 delete-sharing \
	unlink:clones/diverged unlink:links/a/file commit unlink:links/b/file
case_image compressed delete-compressed \
	unlink:aa-lzvn/text-3k unlink:aa-lzvn/text-5m unlink:aa-zlib/text-3k unlink:aa-zlib/text-5m

cross_delete() (
	local vm=$1 source="$root/fixtures/out" name=delete-cross
	local image="$work/$name.img" linux_ops="$work/linux.jsonl" mac_ops="$work/mac.jsonl"
	# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
	gzip -dc "$source/plain-cs-100.img.gz" | cp --sparse=always /dev/stdin "$image"
	printf '%s\n' '{"op":"create","path":"from-linux","mode":420}' >"$linux_ops"
	printf '%s\n' '{"op":"unlink","path":"from-linux"}' \
		'{"op":"create","path":"from-macos","mode":420}' \
		'{"op":"link","from":"from-macos","to":"macos-alias"}' >"$mac_ops"
	[[ $("$bin/opfuzz" apply "$image" "$linux_ops") == 'Ok(()) '* ]]
	"$bin/roundtrip" expect "$source/plain-cs-100.manifest.json" "$linux_ops" --step C >"$work/linux.json"
	"$here/vm.sh" revert "$vm"
	trap '"$here/vm.sh" stop "$vm"' EXIT
	local guest_image guest_ops
	guest_image=$("$here/vm.sh" push "$vm" "$image")
	guest_ops=$("$here/vm.sh" push "$vm" "$mac_ops")
	"$here/vm.sh" run "$vm" harness/roundtrip-guest.sh "$guest_image" "$name" 0 "$guest_ops"
	"$here/vm.sh" pull "$vm" "out/$name.manifest1.json" "$work"
	"$here/vm.sh" pull "$vm" "out/$name.manifest2.json" "$work"
	"$here/vm.sh" pull "$vm" "out/$name.ops-results.txt" "$work"
	python3 "$here/compare.py" "$work/linux.json" "$work/$name.manifest1.json"
	[[ $(cat "$work/$name.ops-results.txt") == $'ok\nok\nok' ]]
	python3 -c '
import json, sys
entries = json.load(open(sys.argv[1]))["entries"]
if not any(entry["path"].startswith(".fseventsd/") for entry in entries):
    sys.exit("the writable macOS mount left no FSEvents records to check")
' "$work/$name.manifest2.json"
	"$here/vm.sh" pull "$vm" "$guest_image" "$work"
	printf '%s\n' '{"op":"unlink","path":"from-macos"}' >"$linux_ops"
	"$bin/roundtrip" expect "$work/$name.manifest2.json" "$linux_ops" --step C >"$work/after-mac.json"
	[[ $("$bin/opfuzz" apply "$image" "$linux_ops") == 'Ok(()) '* ]]
	"$bin/russet" check "$image"
	# Unlike compare.py, russet verify also checks the FSEvents paths and their hashes.
	"$bin/russet" verify "$image" --manifest "$work/after-mac.json"
	printf '%s\n' '{"op":"unlink","path":"macos-alias"}' >"$linux_ops"
	[[ $("$bin/opfuzz" apply "$image" "$linux_ops") == 'Ok(()) '* ]]
	"$bin/russet" check "$image"
	guest_image=$("$here/vm.sh" push "$vm" "$image")
	"$here/vm.sh" run "$vm" harness/check.sh "$guest_image" "$name" 0
	"$here/vm.sh" pull "$vm" "out/$name.manifest.json" "$work"
	python3 "$here/compare.py" "$source/plain-cs-100.manifest.json" "$work/$name.manifest.json"
	"$here/vm.sh" run "$vm" rm -f "$guest_image" "$guest_ops"
	echo "$vm: macOS deleted the russet file and russet deleted the macOS file"
)

if [[ ${RUSSET_DELETE_LINUX_ONLY:-0} != 1 ]]; then
	for target in "${targets[@]}"; do
		cross_delete "$target"
	done
fi
