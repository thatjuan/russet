#!/bin/bash
# step-gate.sh: the step A gate (#72), or with RUSSET_GATE_STEP=B the step B gate on
# encrypted volumes (#74), at one commit (WRITE-DESIGN.md "Stages and gates"). Run on
# spider from a clean copy of the commit, with RUSSET_COMMIT naming it when the copy has
# no .git:
#
#   RUSSET_COMMIT=<commit> harness/step-gate.sh
#   RUSSET_COMMIT=<commit> RUSSET_GATE_STEP=B harness/step-gate.sh
#
# Step B runs the same parts on the encrypted templates: round trips on enc-new-100
# and enc-rolled-100, unlocked by passphrase, with macOS's append and rewrite of a file
# russet made and the crypto users compared in every round; fuzzed sequences on enc-new
# and enc-rolled; and their crash states, each also searched for the plaintext its
# workload wrote. The macOS crash-state sample is step A's (crash-macos.sh samples gpt).
#
# 1. 1,000 macOS round trips on each release in parallel (roundtrip run, russet's
#    writer): macOS 27 in russet-macos27 and macOS 26 in russet-macos26. Both VMs walk
#    as root, so every mode and path is covered. RUSSET_GATE_27=host:main-mac runs
#    macOS 27 on the Mac itself instead, where the walk runs as the user and the Linux
#    operations keep directories searchable and stay out of .fseventsd.
# 2. Meanwhile, 1,000,000 fuzzed step A sequences (opfuzz run), with fewer threads so
#    that the round trips' Linux side keeps its pace.
# 3. Then every crash state of every one- and two-operation workload on gpt and plain-cs
#    (opfuzz crash), and the 1,000-state macOS sample (crash-macos.sh), once the round
#    trips have let go of the targets.
# Each part's log and its last lines go to target/step-gate/<commit>/; the script exits
# 1 if any part failed. RUSSET_GATE_ROUNDS, RUSSET_GATE_SEQUENCES and
# RUSSET_GATE_FUZZ_THREADS change the sizes for a trial.
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
commit=${RUSSET_COMMIT:-$(git -C "$root" rev-parse --short HEAD 2>/dev/null || echo unknown)}
export RUSSET_COMMIT=$commit
step=${RUSSET_GATE_STEP:-A}
case $step in
A) templates=plain-ci,plain-cs-100 fuzz=() crash=(gpt plain-cs) ;;
B) templates=enc-new-100,enc-rolled-100 fuzz=(--encrypted) crash=(enc-new enc-rolled) ;;
*) echo "step-gate.sh: RUSSET_GATE_STEP is A or B" >&2; exit 2 ;;
esac
out=$root/target/step-gate/$commit
[[ $step == A ]] || out=$out-$step
mkdir -p "$out"
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q --release -p russet -p russet-roundtrip -p russet-opfuzz) || exit 1
bin=$root/target/release
target27=${RUSSET_GATE_27:-russet-macos27}

stamp() { date -u +%Y-%m-%dT%H:%M:%SZ; }
part() {
	local name=$1
	shift
	echo "$(stamp) start $name" | tee -a "$out/gate.log"
	"$@" >"$out/$name.log" 2>&1
	local rc=$?
	echo "$(stamp) end $name: exit $rc" | tee -a "$out/gate.log"
	tail -5 "$out/$name.log" | sed "s/^/  $name: /" | tee -a "$out/gate.log"
	return $rc
}

seed=$(date +%s)
echo "$(stamp) step $step gate at $commit, round-trip seed $seed, macOS 27 on $target27" | tee "$out/gate.log"
cd "$root" || exit 1
part roundtrip "$bin/roundtrip" run --rounds "${RUSSET_GATE_ROUNDS:-1000}" \
	--release 27 --release 26 --target "27=$target27" --seed "$seed" \
	--step "$step" --templates "$templates" &
roundtrip=$!
part opfuzz "$bin/opfuzz" run --sequences "${RUSSET_GATE_SEQUENCES:-1000000}" --seed 0 \
	--threads "${RUSSET_GATE_FUZZ_THREADS:-24}" --out "$out/opfuzz" "${fuzz[@]+"${fuzz[@]}"}"
status=$?
for fixture in "${crash[@]}"; do
	part "crash-$fixture" "$bin/opfuzz" crash --fixture "$fixture" --out "$out/crash-$fixture" || status=1
done
wait $roundtrip || status=1
if [[ $step == A ]]; then
	part crash-macos "$here/crash-macos.sh" "$target27" russet-macos26 || status=1
fi
cp "$root/target/roundtrip/$seed/results.jsonl" "$out/roundtrip-results.jsonl" 2>/dev/null
echo "$(stamp) gate done: exit $status" | tee -a "$out/gate.log"
exit $status
