#!/bin/bash
# census-russet.sh: compare russet's create, mkdir and symlink, its unlink of each special file
# and its append to and truncate to zero of compressed files, with macOS's. Run after harness/census.sh with those ops, on the same host.
#
# For each VM's results in target/harness/census/<vm>/<op>/, tests/census.rs performs the
# op with russet on a copy of macOS's baseline (russet.img), and `russet census --compare`
# lists every record and field in which russet's change differs from macOS's, leaving out
# block addresses, xids, checksums and times. Results go to <op>/russet-compare.txt.
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
results=$root/target/harness/census
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q -p russet &&
	RUSSET_CENSUS=$results cargo test -q -p russet-write --test census -- --ignored) || exit 1
russet=$root/target/debug/russet
for out in "$results"/*/{create,mkdir,symlink,unlink-fifo,unlink-socket,unlink-chardev,unlink-blockdev,compressed-append-lzvn,compressed-append-zlib,compressed-truncate-zero-lzvn,compressed-truncate-zero-zlib}; do
	[[ -f $out/russet.img ]] || continue
	echo "== ${out#"$results"/}"
	"$russet" census --compare "$out/census.json" "$out/before.img" "$out/russet.img" | tee "$out/russet-compare.txt"
done
