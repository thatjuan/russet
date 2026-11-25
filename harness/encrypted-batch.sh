#!/bin/bash
# encrypted-batch.sh [<target>...]: the step B checks on the encrypted images that
# crates/russet-write/tests/create.rs leaves in target/tmp/create/: 1,000 mixed creations
# and the regular and sparse writes, each on enc-new and enc-rolled. Run on spider:
# cargo xtask spider -- harness/encrypted-batch.sh.
#
#   harness/encrypted-batch.sh                       # russet-macos27 and russet-macos26
#
# For each image: `russet verify` against the model's manifest and `russet check`, both
# unlocked with the fixture's passphrase, then
# harness/roundtrip.sh on each target, which unlocks the volume, runs fsck_apfs -n -W
# (never -F), mounts it read-only and compares macOS's walk, every file's hash included,
# with the same manifest. Exits 1 if anything fails. That no plaintext reaches the disk
# is tests/encrypted.rs's to check, by searching a raw image for a marker.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q -p russet &&
	cargo test -q -p russet-write --test create enc_ &&
	cargo test -q -p russet-write --test encrypted)
russet=$root/target/debug/russet
dir=$root/target/tmp/create

status=0
for test in batch-enc-new batch-enc-rolled file-data-enc-new file-data-enc-rolled; do
	image=$dir/$test.img manifest=$dir/$test.manifest.json
	echo "== $test"
	secret=(--passphrase-file "$dir/$test.passphrase")
	"$russet" verify "${secret[@]}" "$image" --manifest "$manifest" | tail -1 || status=1
	"$russet" check "${secret[@]}" "$image" | tail -1 || status=1
	# roundtrip.sh unlocks with the manifest's passphrase and takes the targets' locks.
	"$here/roundtrip.sh" "$image" "$manifest" "$@" || status=1
done
exit $status
