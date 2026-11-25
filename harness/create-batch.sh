#!/bin/bash
# create-batch.sh [<target>...]: the creation and write checks on the images that
# crates/russet-write/tests/create.rs leaves in target/tmp/create/: 1,000 mixed creations
# on plain-ci and on plain-cs-100, 5,000 files in one directory of plain-ci, and regular
# and sparse writes, including two 200 MiB files. Run on spider:
# cargo xtask spider -- harness/create-batch.sh.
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
template=$dir/large-template.img
formatter=$1

# The stored fixtures cannot hold a 200 MiB file. Format an empty scratch image on
# the first target in this run and keep it in the test build directory on spider.
if [[ ! -f $template ]]; then
	"$here/locked.sh" --target "$formatter" bash -eu -c '
		driver=$1 target=$2 out=$3
		trap '\''"$driver" stop "$target"'\'' EXIT
		"$driver" revert "$target"
		"$driver" run "$target" diskutil image create blank --format RAW --size 400m \
			--volumeName WriteData --fs APFS images/large-template.img
		"$driver" pull "$target" images/large-template.img "$out"
	' bash "$here/vm.sh" "$formatter" "$dir"
fi
(cd "$root" && RUSSET_WRITE_LARGE_FIXTURE=$template cargo test -q -p russet-write --test create \
	writes_200_mib_in_a_handful_of_extents -- --ignored --nocapture)

status=0
for test in batch-plain-ci batch-plain-cs-100 bigdir file-data file-data-200m-1048576 file-data-200m-7001; do
	image=$dir/$test.img manifest=$dir/$test.manifest.json
	echo "== $test"
	"$russet" verify "$image" --manifest "$manifest" | tail -1 || status=1
	"$russet" check "$image" | tail -1 || status=1
	# roundtrip.sh takes the targets' harness locks itself.
	if [[ $test == file-data ]]; then
		RUSSET_STAT_FILE=write-sparse RUSSET_STAT_BLOCKS=8 \
			"$here/roundtrip.sh" "$image" "$manifest" "$@" || status=1
	else
		"$here/roundtrip.sh" "$image" "$manifest" "$@" || status=1
	fi
done
exit $status
