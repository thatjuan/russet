#!/bin/bash
# metadata-batch.sh [<vm>...]: step D's renames, links, attribute, mode and time changes of
# pre-existing objects (#85), and renames over files with document ids (#186), checked on
# Linux and on each macOS release (default both).
# Run on spider with built russet, opfuzz and roundtrip binaries, under harness/locked.sh.
#
# Each case applies its operations to a copy of a fixture with `opfuzz apply --step D`, then
# `russet check` and `russet verify` against the model's manifest, and harness/roundtrip.sh,
# where fsck_apfs and macOS's walk, link counts and attribute hashes included, must agree.
# The cross case has macOS link a file russet linked, and set a large attribute, then russet
# removes the links again; both sides check the image after each change.
# RUSSET_METADATA_LINUX_ONLY=1 stops before the VMs.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
bin=${RUSSET_BIN_DIR:-$root/target/debug}
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
targets=("$@")
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-metadata.XXXXXX")
trap 'rm -rf "$work"' EXIT

# secret <template>: russet's options to unlock a copy of <template>, in the array `secret`.
secret() {
	local pass
	pass=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["volume"]["passphrase"] or "")' \
		"$root/fixtures/out/$1.manifest.json")
	secret=()
	if [[ -n $pass ]]; then
		printf '%s\n' "$pass" >"$work/$1.passphrase"
		secret=(--passphrase-file "$work/$1.passphrase")
	fi
}

# apply <image> <ops> [<russet options>...]: apply the ops as the mount would; every one must
# succeed.
apply() {
	local image=$1 ops=$2 out
	shift 2
	out=$("$bin/opfuzz" apply --step D "$@" "$image" "$ops")
	printf '%s\n' "$out"
	[[ $(wc -l <<<"$out") -eq $(grep -c . "$ops") ]] && ! grep -q '^Err' <<<"$out"
}

# case_image <template> <name>: apply the operations on stdin, one JSON op per line.
case_image() {
	local template=$1 image="$work/$2.img" expected="$work/$2.json" source="$root/fixtures/out"
	cat >"$work/ops.jsonl"
	secret "$template"
	# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
	gzip -dc "$source/$template.img.gz" | cp --sparse=always /dev/stdin "$image"
	"$bin/roundtrip" expect "$source/$template.manifest.json" "$work/ops.jsonl" --step D >"$expected"
	apply "$image" "$work/ops.jsonl" "${secret[@]}"
	"$bin/russet" check "${secret[@]}" "$image"
	"$bin/russet" verify "${secret[@]}" "$image" --manifest "$expected"
	if [[ ${RUSSET_METADATA_LINUX_ONLY:-0} != 1 ]]; then
		"$here/roundtrip.sh" "$image" "$expected" "${targets[@]}"
	fi
	rm -f "$image"
}

for template in plain-ci enc-new-100; do
	case_image "$template" "metadata-$template" <<-'OPS'
		{"op":"link","from":"files/size-1","to":"links/b/extra"}
		{"op":"link","from":"links/a/file","to":"files/third"}
		{"op":"rename","from":"links/a/file","to":"links/a/renamed"}
		{"op":"rename","from":"links/b/file","to":"files/moved"}
		{"op":"commit"}
		{"op":"rename","from":"files/size-0","to":"files/size-4097"}
		{"op":"setxattr","path":"xattrs/big","name":"user.big","len":12289,"seed":85}
		{"op":"setxattr","path":"xattrs/small","name":"user.small","len":3805,"seed":86}
		{"op":"setxattr","path":"files/size-1","name":"user.added","len":20,"seed":87}
		{"op":"chmod","path":"files/size-1","mode":384}
		{"op":"utimens","path":"links/b/extra","atime_ns":946782245000000000,"mtime_ns":946782245000000000}
		{"op":"commit"}
		{"op":"unlink","path":"files/third"}
	OPS
done

# Renames and unlinks of tracked files and directories on docid-100 and enc-docid-100.
# Include editor saves, a replacement where both ids exist and the target survives by
# another link, and an unlink committed before the last descriptor closes (#186, #195, #196).
for template in docid-100 enc-docid-100; do
	case_image "$template" "metadata-$template" <<-'OPS'
		{"op":"create","path":"files/save","mode":420}
		{"op":"write","path":"files/save","offset":0,"len":5000,"seed":186}
		{"op":"rename","from":"files/save","to":"files/size-1"}
		{"op":"create","path":"links/a/save","mode":420}
		{"op":"write","path":"links/a/save","offset":0,"len":100,"seed":187}
		{"op":"rename","from":"links/a/save","to":"links/a/file"}
		{"op":"commit"}
		{"op":"rename","from":"modes/0644","to":"files/size-0"}
		{"op":"rename","from":"files/size-4097","to":"xattrs/big"}
		{"op":"link","from":"xattrs/small","to":"xattrs/small-twin"}
		{"op":"rename","from":"files/size-1","to":"xattrs/small"}
		{"op":"link","from":"xattrs/small-twin","to":"xattrs/last"}
		{"op":"unlink","path":"xattrs/small-twin"}
		{"op":"open","path":"xattrs/small"}
		{"op":"unlink","path":"xattrs/small"}
		{"op":"commit"}
		{"op":"close","handle":0}
		{"op":"mkdir","path":"target-dir","mode":493}
		{"op":"rename","from":"empty","to":"moved-dir"}
		{"op":"rename","from":"moved-dir","to":"target-dir"}
		{"op":"mkdir","path":"replacement-dir","mode":493}
		{"op":"rename","from":"replacement-dir","to":"target-dir"}
	OPS
done

# cross_link <vm>: russet links a file and gives it a large attribute; macOS links it again
# and replaces the attribute; russet removes two links. Each side checks the other's image.
cross_link() (
	local vm=$1 source="$root/fixtures/out" name=metadata-cross
	local image="$work/$name.img" linux_ops="$work/linux.jsonl" mac_ops="$work/mac.jsonl"
	# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
	gzip -dc "$source/plain-ci.img.gz" | cp --sparse=always /dev/stdin "$image"
	printf '%s\n' '{"op":"link","from":"files/size-4097","to":"files/russet-link"}' \
		'{"op":"setxattr","path":"files/size-4097","name":"user.large","len":9000,"seed":1}' >"$linux_ops"
	apply "$image" "$linux_ops"
	"$bin/roundtrip" expect "$source/plain-ci.manifest.json" "$linux_ops" --step D >"$work/linux.json"
	printf '%s\n' '{"op":"link","from":"files/russet-link","to":"links/macos-link"}' \
		'{"op":"setxattr","path":"files/size-4097","name":"user.large","len":5000,"seed":2}' >"$mac_ops"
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
	[[ $(cat "$work/$name.ops-results.txt") == $'ok\nok' ]]
	"$here/vm.sh" pull "$vm" "$guest_image" "$work"
	"$bin/russet" check "$image"
	"$bin/russet" verify "$image" --manifest "$work/$name.manifest2.json"
	printf '%s\n' '{"op":"unlink","path":"files/russet-link"}' \
		'{"op":"unlink","path":"links/macos-link"}' >"$linux_ops"
	"$bin/roundtrip" expect "$work/$name.manifest2.json" "$linux_ops" --step D >"$work/after-mac.json"
	apply "$image" "$linux_ops"
	"$bin/russet" check "$image"
	"$bin/russet" verify "$image" --manifest "$work/after-mac.json"
	guest_image=$("$here/vm.sh" push "$vm" "$image")
	"$here/vm.sh" run "$vm" harness/check.sh "$guest_image" "$name" 0
	"$here/vm.sh" pull "$vm" "out/$name.manifest.json" "$work"
	python3 "$here/compare.py" "$work/after-mac.json" "$work/$name.manifest.json"
	"$here/vm.sh" run "$vm" rm -f "$guest_image" "$guest_ops"
	echo "$vm: macOS linked the file russet linked, and russet took both links away again"
)

if [[ ${RUSSET_METADATA_LINUX_ONLY:-0} != 1 ]]; then
	for target in "${targets[@]}"; do
		cross_link "$target"
	done
fi
