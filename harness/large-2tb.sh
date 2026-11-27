#!/bin/bash
# Run one 2 TB round trip on spider (encrypted by default):
#   harness/locked.sh --target russet-macos27 harness/large-2tb.sh russet-macos27
#   harness/locked.sh --target russet-macos26 harness/large-2tb.sh russet-macos26
# Pass plain as the second argument for an unencrypted volume. RUSSET_BIN names a folder
# of release binaries built elsewhere (russet, opfuzz, roundtrip, probe), to skip the build.
# Results stay in target/large-2tb/roundtrip-<vm>/. The sparse images are removed.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
vm=${1:?pass the locked macOS VM}
kind=${2:-encrypted}
out=$root/target/large-2tb/roundtrip-$vm
case $kind in
	encrypted) ;;
	plain) out+=-plain ;;
	*) echo "expected plain or encrypted, got $kind" >&2; exit 2 ;;
esac
bin=${RUSSET_BIN:-$root/target/release}
PATH=$PATH:$HOME/.cargo/bin
mkdir -p "$out"
[[ -n ${RUSSET_BIN:-} ]] ||
	(cd "$root" && cargo build -q --release -p russet -p russet-opfuzz -p russet-roundtrip -p russet-probe)

# This credential belongs only to the temporary fixture.
passphrase=
unlock=()
if [[ $kind == encrypted ]]; then
	passphrase=russet-2tb-fixture
	printf '%s\n' "$passphrase" >"$out/passphrase"
	unlock=(--passphrase-file "$out/passphrase")
fi
cleanup() {
	"$here/vm.sh" run "$vm" rm -f images/blank-2tb.img images/written-2tb.img images/mac.ops.jsonl || true
	"$here/vm.sh" stop "$vm" || true
	rm -f "$out/blank-2tb.img" "$out/written-2tb.img" "$out/written-2tb.img.russet-rollback" "$out/passphrase"
}
trap cleanup EXIT
"$here/vm.sh" revert "$vm"
"$here/vm.sh" run "$vm" sw_vers | tee "$out/version.txt"
"$here/vm.sh" run "$vm" /bin/bash harness/large-blank.sh blank-2tb "$((488370192 * 4096))" ${passphrase:+"$passphrase"}
"$here/vm.sh" pull "$vm" images/blank-2tb.img "$out"
"$here/vm.sh" pull "$vm" out/blank-2tb.manifest.json "$out"
"$here/vm.sh" pull "$vm" out/blank-2tb.fsck.txt "$out"
"$bin/probe" spaceman "$out/blank-2tb.img" >"$out/blank-2tb.space.json"
"$bin/russet" check "$out/blank-2tb.img" ${unlock[@]+"${unlock[@]}"}

# Twenty commits consume forty slots, enough to wrap the 32-block bitmap ring.
python3 -c '
import json
for i in range(20):
    path = f"russet-{i:02}.bin"
    for op in (dict(op="create", path=path, mode=0o644),
               dict(op="write", path=path, offset=0, len=65537, seed=i),
               dict(op="fsync", path=path)):
        print(json.dumps(op))
' >"$out/linux.ops.jsonl"
printf '%s\n' '{"op":"create","path":"macos.bin","mode":420}' \
	'{"op":"write","path":"macos.bin","offset":0,"len":8193,"seed":42}' \
	'{"op":"fsync","path":"macos.bin"}' >"$out/mac.ops.jsonl"

image=$out/written-2tb.img
mv "$out/blank-2tb.img" "$image"
"$bin/opfuzz" apply "$image" "$out/linux.ops.jsonl" ${unlock[@]+"${unlock[@]}"} >"$out/linux.results.txt"
[[ $(grep -c '^Ok(()) ' "$out/linux.results.txt") == 60 ]]
"$bin/roundtrip" expect "$out/blank-2tb.manifest.json" "$out/linux.ops.jsonl" >"$out/linux.expected.json"
"$bin/russet" verify "$image" --manifest "$out/linux.expected.json" ${unlock[@]+"${unlock[@]}"}
"$bin/russet" check "$image" ${unlock[@]+"${unlock[@]}"}
"$bin/probe" spaceman "$image" >"$out/linux.space.json"
"$bin/probe" checkpoints "$image" >"$out/linux.checkpoints.json"

guest_image=$("$here/vm.sh" push "$vm" "$image")
guest_ops=$("$here/vm.sh" push "$vm" "$out/mac.ops.jsonl")
"$here/vm.sh" run "$vm" /bin/bash harness/roundtrip-guest.sh "$guest_image" written-2tb 0 "$guest_ops" ${passphrase:+"$passphrase"}
for file in fsck1.txt fsck2.txt manifest1.json manifest2.json ops-results.txt; do
	"$here/vm.sh" pull "$vm" "out/written-2tb.$file" "$out"
done
[[ $(grep -cx ok "$out/written-2tb.ops-results.txt") == 3 ]]
python3 "$here/compare.py" "$out/linux.expected.json" "$out/written-2tb.manifest1.json"
"$bin/roundtrip" expect "$out/linux.expected.json" "$out/mac.ops.jsonl" >"$out/mac.expected.json"
python3 "$here/compare.py" "$out/mac.expected.json" "$out/written-2tb.manifest2.json"

"$here/vm.sh" pull "$vm" "$guest_image" "$out"
"$bin/russet" verify "$image" --manifest "$out/written-2tb.manifest2.json" ${unlock[@]+"${unlock[@]}"}
"$bin/russet" check "$image" ${unlock[@]+"${unlock[@]}"}
"$bin/probe" spaceman "$image" >"$out/mac.space.json"
echo "$vm: $kind 2 TB round trip passed"
