#!/bin/bash
# qualify-macos.sh <release>: the macOS side of today's write gates against one more
# macOS release, before its writer identities join
# crates/russet-write/src/eligibility/tested.txt (#243). Run on spider from a clean copy of
# the commit, with RUSSET_COMMIT naming it when the copy has no .git:
#
#   RUSSET_COMMIT=<commit> setsid nohup harness/qualify-macos.sh 15 >qualify.out 2>&1 &
#
# The guest is russet-macos<release>. Each part runs under that guest's harness locks:
#   stamps       the identities newfs_apfs, diskutil (storagekitd) and the kernel extension
#                leave on images made in the guest (guest/stamps.sh), with fsck_apfs's
#                verdict on each and `russet info` of each on this host
#   acceptance   the acceptance experiment (#55), into experiments/acceptance/results/
#   damage       fsck_apfs on every damaged image of harness/damage
#   crash-*      the macOS crash-state samples on gpt and enc-new, plain and with step D's
#                metadata operations
#   compressed, clone, metadata, differential
#                step D's batches
#   large-2tb    one encrypted 2 TB round trip
#   roundtrip    RUSSET_QUALIFY_ROUNDS (1,000) round trips with step D's rules and templates
#   soak         one chain of RUSSET_QUALIFY_SOAK (500) rounds on enc-new-1g
# The Linux-only parts of the gates (fuzzing, Linux crash states, the external suites) do
# not depend on the macOS release, so they are not repeated. Run again at the same commit,
# the script skips each part that passed, so a run stopped by a guest that would not boot
# resumes where it stopped. Results go to target/qualify/<commit>-macos<release>/.
set -uo pipefail
[[ $# -eq 1 && $1 =~ ^[0-9]+$ ]] || { echo "usage: qualify-macos.sh <release>" >&2; exit 2; }
release=$1 vm=russet-macos$1
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
commit=${RUSSET_COMMIT:-$(git -C "$root" rev-parse --short HEAD 2>/dev/null)}
[[ -n $commit ]] || { echo "qualify-macos.sh: set RUSSET_COMMIT" >&2; exit 2; }
out=$root/target/qualify/$commit-macos$release
mkdir -p "$out"
export PATH=$PATH:$HOME/.cargo/bin RUSSET_HARNESS_WAIT=${RUSSET_HARNESS_WAIT:-172800}
(cd "$root" && cargo build -q --release -p russet -p russet-roundtrip -p russet-opfuzz -p russet-probe) || exit 1
bin=$root/target/release
locked=("$here/locked.sh" --wait "$RUSSET_HARNESS_WAIT" --target "$vm")
cd "$root" || exit 1

log() { echo "$(date -u +%FT%TZ) $*" | tee -a "$out/run.log"; }
part() {
	local name=$1 rc=0
	shift
	if grep -q " end $name: exit 0$" "$out/run.log" 2>/dev/null; then
		log "skip $name: passed before"
		return 0
	fi
	log "start $name"
	"$@" >"$out/$name.log" 2>&1 || rc=$?
	log "end $name: exit $rc"
	tail -5 "$out/$name.log" | sed "s/^/  $name: /" | tee -a "$out/run.log"
	return $rc
}

# shellcheck disable=SC2329 # run through bash -c, by its declare -f text
stamps() {
	"$here/vm.sh" revert "$vm" && "$here/vm.sh" run "$vm" harness/stamps.sh &&
		rm -rf "$out/stamps" && "$here/vm.sh" pull "$vm" out/stamps "$out"
	local rc=$?
	"$here/vm.sh" stop "$vm"
	[[ $rc -eq 0 ]] || return "$rc"
	for i in newfs diskutil kext; do
		echo "== $i"
		cat "$out/stamps/$i.fsck.txt"
		"$bin/russet" info "$out/stamps/$i.img"
	done
}

log "qualifying macOS $release ($vm) at $commit"
part stamps "${locked[@]}" bash -c "$(declare -f stamps); here=$here vm=$vm out=$out bin=$bin stamps" || {
	log "stopping: $vm did not boot, or the stamps part failed"
	exit 1
}
status=0
part acceptance "${locked[@]}" "$here/experiments/acceptance/run.sh" "$vm" || status=1
part damage "${locked[@]}" env RUSSET_DAMAGE_VMS="$vm" "$here/damage.sh" || status=1
for spec in gpt:RUSSET_CRASH_FIXTURE=gpt enc-new:RUSSET_CRASH_FIXTURE=enc-new \
	gpt-d:RUSSET_CRASH_FIXTURE=gpt:RUSSET_CRASH_METADATA=1 \
	enc-new-d:RUSSET_CRASH_FIXTURE=enc-new:RUSSET_CRASH_METADATA=1; do
	IFS=: read -r -a env <<<"${spec#*:}"
	part "crash-${spec%%:*}" "${locked[@]}" env "${env[@]}" "$here/crash-macos.sh" "$vm" || status=1
	rm -rf "$out/crash-${spec%%:*}"
	cp -r target/crash-macos "$out/crash-${spec%%:*}" 2>/dev/null
done
for batch in compressed clone metadata; do
	part "$batch" "${locked[@]}" env RUSSET_BIN_DIR="$bin" "$here/$batch-batch.sh" "$vm" || status=1
done
part differential "${locked[@]}" env RUSSET_BIN_DIR="$bin" RUSSET_DIFF_STEP=D RUSSET_DIFF_SEED="$release" \
	"$here/differential.sh" "$vm" || status=1
part large-2tb "${locked[@]}" env RUSSET_BIN="$bin" "$here/large-2tb.sh" "$vm" || status=1
seed=$((release * 1000 + 1))
part roundtrip "$bin/roundtrip" run --rounds "${RUSSET_QUALIFY_ROUNDS:-1000}" --release "$release" \
	--seed "$seed" --step D --templates plain-ci,plain-cs-100,enc-new-100,enc-rolled-100 || status=1
cp "target/roundtrip/$seed/results.jsonl" "$out/roundtrip-results.jsonl" 2>/dev/null
soak=${RUSSET_QUALIFY_SOAK:-500}
part soak "$bin/roundtrip" run --rounds "$soak" --chain "$soak" --release "$release" \
	--seed $((seed + 1)) --step D --templates enc-new-1g || status=1
cp "target/roundtrip/$((seed + 1))/results.jsonl" "$out/soak-results.jsonl" 2>/dev/null
log "done: exit $status"
exit $status
