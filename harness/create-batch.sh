#!/bin/bash
# create-batch.sh [<target>...]: the checks of issue 66 on the images that
# crates/russet-write/tests/create.rs leaves in target/tmp/create/: 1,000 mixed creations
# on plain-ci and on plain-cs-100, and 5,000 files in one directory of plain-ci. Run on
# spider: cargo xtask spider -- harness/create-batch.sh.
#
#   harness/create-batch.sh                          # host:main-mac and russet-macos26
#   harness/create-batch.sh russet-macos27
#
# For each image: `russet verify` against the model's manifest and `russet check` here,
# then harness/roundtrip.sh on each target, which runs fsck_apfs -n -W, mounts the volume
# read-only and compares macOS's walk (every name, and a lookup of each in its other case
# and normalisation form) with the same manifest. Exits 1 if anything fails.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
[[ $# -gt 0 ]] || set -- host:main-mac russet-macos26
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q -p russet && cargo test -q -p russet-write --test create)
russet=$root/target/debug/russet
dir=$root/target/tmp/create

status=0
for test in batch-plain-ci batch-plain-cs-100 bigdir; do
	image=$dir/$test.img manifest=$dir/$test.manifest.json
	echo "== $test"
	"$russet" verify "$image" --manifest "$manifest" | tail -1 || status=1
	"$russet" check "$image" | tail -1 || status=1
	# roundtrip.sh takes the targets' harness locks itself.
	"$here/roundtrip.sh" "$image" "$manifest" "$@" || status=1
done
exit $status
