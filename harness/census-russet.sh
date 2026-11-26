#!/bin/bash
# census-russet.sh: compare russet's operations in tests/census.rs with macOS's.
# Run after harness/census.sh on the same host.
#
# For each VM's results in target/harness/census/<vm>/<op>/, tests/census.rs performs the
# op with russet on a copy of macOS's baseline (russet.img), and `russet census --compare`
# lists every record and field in which russet's change differs from macOS's, leaving out
# block addresses, xids, checksums and times. Results go to <op>/russet-compare.txt.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
results=$root/target/harness/census
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q -p russet &&
	RUSSET_CENSUS=$results cargo test -q -p russet-write --test census -- --ignored)
russet=$root/target/debug/russet
# Each op tests/census.rs performs leaves a russet.img; the others are skipped.
for out in "$results"/*/*; do
	[[ -f $out/russet.img ]] || continue
	echo "== ${out#"$results"/}"
	# An enc-* op's volume opens with the passphrase census.sh left beside it.
	unlock=()
	[[ -f $out/passphrase ]] && unlock=(--passphrase-file "$out/passphrase")
	"$russet" census "${unlock[@]}" --compare "$out/census.json" "$out/before.img" "$out/russet.img" |
		tee "$out/russet-compare.txt"
	if [[ -f $out/russet-open.img ]]; then
		printf '%s\n' 'Before the last close:'
		"$russet" census "${unlock[@]}" --compare "$out/census-open.json" "$out/before.img" "$out/russet-open.img" |
			tee "$out/russet-compare-open.txt"
	fi
done
