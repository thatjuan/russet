#!/bin/bash
# crash-macos.sh [<target>...]: send a sample of 1,000 crash states of the crash gate's
# workloads to macOS (#71), on each target in parallel (default host:main-mac, which runs
# macOS 27, and russet-macos26).
#
#   harness/crash-macos.sh
#   RUSSET_CRASH_FIXTURE=enc-new harness/crash-macos.sh russet-macos27 russet-macos26
#
# Builds the sample with `opfuzz crash-sample` on RUSSET_CRASH_FIXTURE (default gpt; half
# of it around each commit's superblock; step C's workloads with RUSSET_CRASH_DELETE=1,
# step D's data changes with RUSSET_CRASH_OVERWRITE=1, all of step D's with
# RUSSET_CRASH_METADATA=1),
# or, with RUSSET_CRASH_MAP=1, with `opfuzz crash-map` on plain-ci-1g grown to a checkpoint
# map of several blocks (#167), then on each target, under its harness lock:
# reverts it, pushes the template and states.bin, runs guest/crash-states.py (fsck_apfs
# -n -W, a read-only mount and macOS's walk of each state, each unlocked first with the
# fixture's passphrase if it is encrypted), pulls the results and shuts it down. On this
# host, crash-verdicts.py accepts a state only as the earlier or the later state of its
# commit, and counts apart the two torn-write hazards the writer shares with macOS.
# Results go to target/crash-macos/<target>/. Exits 1 if any target rejects a state.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
out=$root/target/crash-macos
[[ $# -gt 0 ]] || set -- host:main-mac russet-macos26
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q --release -p russet-opfuzz)
rm -rf "$out"
if [[ ${RUSSET_CRASH_MAP:-0} == 1 ]]; then
	fixture=plain-ci-1g
	"$root/target/release/opfuzz" crash-map --count "${RUSSET_CRASH_SAMPLE:-200}" --out "$out/sample"
else
	fixture=${RUSSET_CRASH_FIXTURE:-gpt}
	delete=()
	[[ ${RUSSET_CRASH_DELETE:-0} == 1 ]] && delete=(--delete)
	[[ ${RUSSET_CRASH_OVERWRITE:-0} == 1 ]] && delete=(--overwrite)
	[[ ${RUSSET_CRASH_METADATA:-0} == 1 ]] && delete=(--metadata)
	"$root/target/release/opfuzz" crash-sample --fixture "$fixture" "${delete[@]+"${delete[@]}"}" \
		--count "${RUSSET_CRASH_SAMPLE:-1000}" --out "$out/sample"
fi
manifest=$root/fixtures/out/$fixture.manifest.json
offset=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["container_offset"])' "$manifest")
passphrase=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["volume"].get("passphrase") or "")' "$manifest")

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$*" "$0" "$@"

check() {
	local target=$1 dir=$out/${1//:/-}
	mkdir -p "$dir"
	"$here/vm.sh" revert "$target"
	local template bundle
	template=$("$here/vm.sh" push "$target" "$out/sample/template.img")
	bundle=$("$here/vm.sh" push "$target" "$out/sample/states.bin")
	local start=$SECONDS
	"$here/vm.sh" run "$target" python3 harness/crash-states.py "$template" "$bundle" "$offset" ${passphrase:+"$passphrase"} ||
		echo "$target: crash-states.py failed" >&2
	echo "$target: $((SECONDS - start)) s for the states"
	"$here/vm.sh" pull "$target" out/crash "$dir"
	"$here/vm.sh" stop "$target"
	local status=0
	python3 "$here/crash-verdicts.py" "$out/sample" "$dir/crash" >"$dir/verdicts.txt" 2>&1 || status=$?
	sed "s/^/$target: /" "$dir/verdicts.txt"
	return "$status"
}

pids=()
for target in "$@"; do
	check "$target" &
	pids+=("$!")
done
status=0
for pid in "${pids[@]}"; do
	wait "$pid" || status=1
done
exit $status
