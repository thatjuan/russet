#!/bin/bash
# run.sh [<vm>...]: run the encrypted-extent experiment in each VM (default russet-macos27,
# then russet-macos26), one at a time, from spider, under the harness lock:
#
#   harness/locked.sh harness/experiments/encrypted-extents/run.sh
#
# Makes the variants from fixtures/out/enc-new.img.gz with encpatch, into
# target/experiments/encrypted-extents/variants/:
#
#   base   unchanged
#   A      /files/size-4097: crypto_id = its block + 1000, data left as it is
#   B      the same, with the data re-encrypted for the new tweak
#   B4     crypto_id = 4 (CRYPTO_SW_ID, as the reference's page 37 says), data re-encrypted
#   C      /files/size-1: extent flag 0x01 cleared
#   D      /sparse/8m-hole: flag 0x01 set on the hole extent
#   E      the unchanged container moved 1 MiB into a GPT disk, so that device blocks and
#          container blocks differ by 256
#
# Then for each VM: revert, push guest.sh and the variants, run guest.sh on each, pull ~/out
# back into target/experiments/encrypted-extents/<vm>/, shut down. analyze.py then writes
# results/<vm>.json and .txt beside this script.
set -euo pipefail
# A shell started by ssh may not have rustup's cargo on its PATH.
PATH=$PATH:$HOME/.cargo/bin

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
vmsh=$root/harness/vm.sh
# shellcheck source=../../lock.sh
source "$root/harness/lock.sh"
harness_lock "$@"
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26

pass=test-passphrase-1
work=$root/target/experiments/encrypted-extents
var=$work/variants
cd "$root"
cargo build -q -p russet-encpatch -p russet
encpatch=$root/target/debug/encpatch
rm -rf "$var"
mkdir -p "$var"
gzip -dc fixtures/out/enc-new.img.gz >"$var/base.img"
for v in A B B4 C D; do cp "$var/base.img" "$var/$v.img"; done
block=$("$encpatch" "$var/base.img" "$pass" list |
	python3 -c 'import json, sys; print(next(r["phys"] for r in json.load(sys.stdin) if r["path"] == "/files/size-4097"))')
"$encpatch" "$var/A.img" "$pass" set-crypto /files/size-4097 0 $((block + 1000))
"$encpatch" "$var/B.img" "$pass" set-crypto /files/size-4097 0 $((block + 1000)) --reencrypt
"$encpatch" "$var/B4.img" "$pass" set-crypto /files/size-4097 0 4 --reencrypt
"$encpatch" "$var/C.img" "$pass" flag /files/size-1 0 off
"$encpatch" "$var/D.img" "$pass" flag /sparse/8m-hole 0 on
# E: a GPT disk with one APFS partition from sector 2048 holding the container unchanged.
truncate -s 48M "$var/E.img"
# Not -q: with it, sgdisk 1.0 writes no partition.
sgdisk -n 1:2048:+40M -t 1:7C3457EF-0000-11AA-AA11-00306543ECAC "$var/E.img" >/dev/null
dd if="$var/base.img" of="$var/E.img" bs=1M seek=1 conv=notrunc,sparse status=none

# variant, patched path, container offset in bytes
variants=(
	"base /files/size-4097 0"
	"A /files/size-4097 0"
	"B /files/size-4097 0"
	"B4 /files/size-4097 0"
	"C /files/size-1 0"
	"D /sparse/8m-hole 0"
	"E /files/size-4097 1048576"
)

for vm in "$@"; do
	out=$work/$vm
	rm -rf "$out"
	mkdir -p "$out"
	"$vmsh" revert "$vm"
	ok=yes
	g=$("$vmsh" push "$vm" "$here/guest.sh") || ok=no
	for line in "${variants[@]}"; do
		[[ $ok == yes ]] || break
		read -r v path offset <<<"$line"
		echo "$vm: $v"
		img=$("$vmsh" push "$vm" "$var/$v.img") &&
			"$vmsh" run "$vm" bash "$g" "$img" "$v" "$pass" "$path" "$offset" || ok=no
	done
	[[ $ok == yes ]] && { "$vmsh" run "$vm" tar -C out -czf - . | tar -C "$out" -xmzf - || ok=no; }
	"$vmsh" stop "$vm"
	[[ $ok == yes ]] || { echo "run.sh: $vm failed" >&2; exit 1; }
done

mkdir -p "$here/results"
for vm in "$@"; do
	python3 "$here/analyze.py" "$work" "$vm" "$here/results/$vm"
done
