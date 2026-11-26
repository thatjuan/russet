#!/bin/bash
# stage1-gate.sh: the stage 1 exit gate (#75) at one commit, on spider from a clean copy of
# the commit, with RUSSET_COMMIT naming it when the copy has no .git:
#
#   RUSSET_COMMIT=<commit> setsid nohup harness/stage1-gate.sh >gate.out 2>&1 &
#
# 1. Fuzzed sequences on each fixture in turn (opfuzz run --fixture), in batches of one
#    million so that the log shows progress, with RUSSET_STAGE1_FUZZ giving each fixture's
#    count. A failure stops its family, plain or encrypted, and the family's count starts
#    again from zero once it is fixed; the other family goes on.
# 2. Meanwhile, round trips on both releases in parallel, RUSSET_STAGE1_ROUNDS on each
#    (10,000), cycling plain-ci, plain-cs-100, enc-new-100 and enc-rolled-100 chain by chain
#    under step B's rules, so half are plain and half encrypted.
# 3. Once the round trips let go of the VMs: the 1,000-state macOS sample on gpt and on
#    enc-new (crash-macos.sh), the large images (large-images.sh), and the soak, one chain
#    of 500 rounds on one image per release: plain-ci-1g on macOS 27 and enc-new-1g on 26.
#    Rounds take about 35 blocks each, so a 100 MiB template would reach the free-space
#    floor near round 240; at 1 GiB the floor is never near.
# Each part's log and last lines go to target/stage1-gate/<commit>/. Exits 1 if any part
# failed. RUSSET_STAGE1_ROUNDS, RUSSET_STAGE1_SOAK, RUSSET_STAGE1_FUZZ and
# RUSSET_STAGE1_BATCH change the sizes for a trial.
#
# The default mix is the 10 million sequences Juan chose for #75 on 2026-11-26: a tenth
# of plain-ci, a fifth each of plain-cs and gpt, a quarter each of enc-new and enc-rolled.
# At the rates measured that day (32 threads alone: plain-ci 64 a second, the others 500
# to 550) it takes about 9 hours, so the round trips, about 17.5 hours, set the gate's
# length; the third part adds about 2 hours.
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
commit=${RUSSET_COMMIT:-$(git -C "$root" rev-parse --short HEAD 2>/dev/null || echo unknown)}
export RUSSET_COMMIT=$commit
mix=${RUSSET_STAGE1_FUZZ:-plain-ci:1000000 plain-cs:2000000 gpt:2000000 enc-new:2500000 enc-rolled:2500000}
batch=${RUSSET_STAGE1_BATCH:-1000000}
soak=${RUSSET_STAGE1_SOAK:-500}
out=$root/target/stage1-gate/$commit
mkdir -p "$out"
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q --release -p russet -p russet-roundtrip -p russet-opfuzz) || exit 1
bin=$root/target/release

stamp() { date -u +%Y-%m-%dT%H:%M:%SZ; }
log() { echo "$(stamp) $*" | tee -a "$out/gate.log"; }
part() {
	local name=$1
	shift
	log "start $name"
	"$@" >"$out/$name.log" 2>&1
	local rc=$?
	log "end $name: exit $rc"
	tail -5 "$out/$name.log" | sed "s/^/  $name: /" | tee -a "$out/gate.log"
	return $rc
}
family() { [[ $1 == enc-* ]] && echo encrypted || echo plain; }

# fuzz: each fixture's count in batches; a failure stops the fixture's family.
fuzz() {
	local spec fixture count ran n seed failed=""
	for spec in $mix; do
		fixture=${spec%%:*} count=${spec#*:}
		if [[ " $failed " == *" $(family "$fixture") "* ]]; then
			log "skip fuzz-$fixture: its family failed"
			continue
		fi
		ran=0
		while ((ran < count)); do
			n=$((count - ran < batch ? count - ran : batch))
			# Seeds apart by fixture, so that no two batches share one.
			seed=$(($(cksum <<<"$fixture" | cut -d' ' -f1) * 1000000000 + ran))
			if ! part "fuzz-$fixture-$ran" "$bin/opfuzz" run --fixture "$fixture" --sequences "$n" \
				--seed "$seed" --threads "${RUSSET_STAGE1_FUZZ_THREADS:-24}" --out "$out/fuzz-$fixture"; then
				failed="$failed $(family "$fixture")"
				break
			fi
			ran=$((ran + n))
		done
	done
	[[ -z $failed ]]
}

seed=$(date +%s)
log "stage 1 gate at $commit, round-trip seed $seed, fuzz mix $mix"
cd "$root" || exit 1
part roundtrip "$bin/roundtrip" run --rounds "${RUSSET_STAGE1_ROUNDS:-10000}" \
	--release 27 --release 26 --seed "$seed" --step B \
	--templates plain-ci,plain-cs-100,enc-new-100,enc-rolled-100 &
roundtrip=$!
fuzz &
fuzzing=$!
status=0
wait $roundtrip || status=1
cp "$root/target/roundtrip/$seed/results.jsonl" "$out/roundtrip-results.jsonl" 2>/dev/null
part crash-macos-gpt env RUSSET_CRASH_FIXTURE=gpt "$here/crash-macos.sh" russet-macos27 russet-macos26 || status=1
cp -r "$root/target/crash-macos" "$out/crash-macos-gpt" 2>/dev/null
part crash-macos-enc-new env RUSSET_CRASH_FIXTURE=enc-new "$here/crash-macos.sh" russet-macos27 russet-macos26 || status=1
cp -r "$root/target/crash-macos" "$out/crash-macos-enc-new" 2>/dev/null
part large-images "$here/large-images.sh" russet-macos27 russet-macos26 || status=1
part soak-27 "$bin/roundtrip" run --rounds "$soak" --chain "$soak" --release 27 --seed $((seed + 27)) \
	--step B --templates plain-ci-1g &
soak27=$!
part soak-26 "$bin/roundtrip" run --rounds "$soak" --chain "$soak" --release 26 --seed $((seed + 26)) \
	--step B --templates enc-new-1g || status=1
wait $soak27 || status=1
for r in 27 26; do
	cp "$root/target/roundtrip/$((seed + r))/results.jsonl" "$out/soak-$r-results.jsonl" 2>/dev/null
done
wait $fuzzing || status=1
log "gate done: exit $status"
exit $status
