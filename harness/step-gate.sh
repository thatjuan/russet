#!/bin/bash
# step-gate.sh: the step A gate (#72), with RUSSET_GATE_STEP=B the step B gate on
# encrypted volumes (#74), with RUSSET_GATE_STEP=C the step C gate on deletes (#82), or with
# RUSSET_GATE_STEP=D the step D gate on overwrites (#87),
# at one commit (WRITE-DESIGN.md "Stages and gates"). Run on spider from a clean copy of
# the commit, with RUSSET_COMMIT naming it when the copy has no .git:
#
#   RUSSET_COMMIT=<commit> harness/step-gate.sh
#   RUSSET_COMMIT=<commit> RUSSET_GATE_STEP=B harness/step-gate.sh
#   RUSSET_COMMIT=<commit> RUSSET_GATE_STEP=C setsid nohup harness/step-gate.sh >gate.out 2>&1 &
#   RUSSET_COMMIT=<commit> RUSSET_GATE_STEP=D setsid nohup harness/step-gate.sh >gate.out 2>&1 &
#
# Step B runs the same parts on the encrypted templates: round trips on enc-new-100
# and enc-rolled-100, unlocked by passphrase, with macOS's append and rewrite of a file
# russet made and the crypto users compared in every round; fuzzed sequences on enc-new
# and enc-rolled; and their crash states, each also searched for the plaintext its
# workload wrote. The macOS crash-state sample is step A's (crash-macos.sh samples gpt).
#
# Step C deletes on both sides: the Linux side follows step C's rules, deleting what
# existed before the mount and releasing main-queue entries from F+2, on all four
# templates, plain and encrypted, in turn. The fuzzer runs half its sequences with
# --delete on the plain fixtures and half on the encrypted ones, and the crash states
# cover step C's vocabulary, deletes of pre-existing entries included, on gpt, plain-cs,
# enc-new and enc-rolled; each workload's log also proves the release order: writes only
# to blocks free in the durable checkpoint before, releases from F+2, and the starting
# checkpoint's metadata pinned (russet_write::crash::release_order). After the round trips: the macOS crash-state sample of step C's
# workloads on gpt, pjdfstest's unlink and rmdir tests through the mount (pjdfstest.sh),
# the delete cases (delete-batch.sh, delete-all.sh), the byte checks of delete sessions
# (delete-session.sh: a no-change mount, .fseventsd and the writer's stamp, rollback), and
# the soak, one chain of RUSSET_GATE_SOAK rounds (500) on one image per release,
# plain-ci-1g on macOS 27 and enc-new-1g on 26. Every round's line records the blocks
# queued, pinned and cleared on each side (roundtrip's results.jsonl).
#
# Step D changes existing files and entries: overwrites, clones and compressed files
# included, #85's renames over names, links, attributes and ownership, and FIFOs, sockets
# and device nodes (#187). The round trips follow RUSSET_GATE_D_RULES (D; Overwrite for
# the data changes alone) on all four templates, and every round compares whole files with
# the model, which knows the templates' bytes. The fuzzer runs half its sequences with --metadata on
# the plain fixtures and half on the encrypted ones, then 20,000 on the compressed fixture
# and 100,000 on damaged images, where no block the original allocates may change. The
# crash states cover step D's vocabulary on gpt, plain-cs, enc-new, enc-rolled and
# compressed, plus RUSSET_GATE_TRIPLES (2,000) sampled three-operation workloads on each.
# After the round trips: the macOS sample of step D crash states, compressed-batch.sh,
# clone-batch.sh, metadata-batch.sh, the same-seed differential run against macOS (differential.sh), fsx for
# RUSSET_GATE_FSX_SECONDS (an hour) on plain-ci and enc-new-100, all of pjdfstest against
# pjdfstest-expected-d.txt, the generic group of fstests less fstests-exclude.txt, all in
# the suites image (suites.sh), and the soak.
#
# 1. 1,000 macOS round trips on each release in parallel (roundtrip run, russet's
#    writer): macOS 27 in russet-macos27 and macOS 26 in russet-macos26. Both VMs walk
#    as root, so every mode and path is covered. RUSSET_GATE_27=host:main-mac runs
#    macOS 27 on the Mac itself instead, where the walk runs as the user and the Linux
#    operations keep directories searchable and stay out of .fseventsd.
# 2. Meanwhile, 1,000,000 fuzzed sequences (opfuzz run), with fewer threads so that the
#    round trips' Linux side keeps its pace.
# 3. Then every crash state of every one- and two-operation workload (opfuzz crash), and
#    the step's parts on the VMs once the round trips have let go of them.
# Each part's log and its last lines go to target/step-gate/<commit>[-<step>]/; the
# script exits 1 if any part failed. RUSSET_GATE_ROUNDS, RUSSET_GATE_SEQUENCES,
# RUSSET_GATE_FUZZ_THREADS, RUSSET_GATE_SOAK and RUSSET_GATE_CRASH (the crash fixtures)
# change the sizes for a trial.
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
commit=${RUSSET_COMMIT:-$(git -C "$root" rev-parse --short HEAD 2>/dev/null || echo unknown)}
export RUSSET_COMMIT=$commit
step=${RUSSET_GATE_STEP:-A}
sequences=${RUSSET_GATE_SEQUENCES:-1000000}
# Each fuzz part: its name and opfuzz's options.
case $step in
A)
	templates=plain-ci,plain-cs-100 crash=(gpt plain-cs) crash_args=()
	fuzz=("opfuzz:--sequences $sequences --seed 0")
	;;
B)
	templates=enc-new-100,enc-rolled-100 crash=(enc-new enc-rolled) crash_args=()
	fuzz=("opfuzz:--sequences $sequences --seed 0 --encrypted")
	;;
C)
	templates=plain-ci,plain-cs-100,enc-new-100,enc-rolled-100
	crash=(gpt plain-cs enc-new enc-rolled) crash_args=(--delete)
	half=$((sequences / 2))
	fuzz=("opfuzz-plain:--sequences $half --seed 0 --delete"
		"opfuzz-encrypted:--sequences $((sequences - half)) --seed $half --delete --encrypted")
	;;
D)
	# All of step D: data changes and #85's renames, links, attributes and ownership.
	# RUSSET_GATE_D_RULES=Overwrite limits every part to the data changes.
	rules=${RUSSET_GATE_D_RULES:-D}
	if [[ $rules == D ]]; then kind=--metadata; else kind=--overwrite; fi
	templates=plain-ci,plain-cs-100,enc-new-100,enc-rolled-100
	crash=(gpt plain-cs enc-new enc-rolled compressed)
	crash_args=("$kind" --triples "${RUSSET_GATE_TRIPLES:-2000}" --seed 87)
	half=$((sequences / 2))
	fuzz=("opfuzz-plain:--sequences $half --seed 0 $kind"
		"opfuzz-encrypted:--sequences $((sequences - half)) --seed $half $kind --encrypted"
		"opfuzz-compressed:--sequences ${RUSSET_GATE_COMPRESSED_SEQUENCES:-20000} --seed 0 $kind --fixture compressed"
		"opfuzz-damaged:--sequences ${RUSSET_GATE_DAMAGED_SEQUENCES:-100000} --seed 0 $kind --damaged")
	;;
*) echo "step-gate.sh: RUSSET_GATE_STEP is A, B, C or D" >&2; exit 2 ;;
esac
rules=${rules:-$step}
[[ -z ${RUSSET_GATE_CRASH:-} ]] || read -r -a crash <<<"$RUSSET_GATE_CRASH"
out=$root/target/step-gate/$commit
[[ $step == A ]] || out=$out-$step
mkdir -p "$out"
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q --release -p russet -p russet-roundtrip -p russet-opfuzz -p russet-probe) || exit 1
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
	--step "$rules" --templates "$templates" &
roundtrip=$!
status=0
for spec in "${fuzz[@]}"; do
	# shellcheck disable=SC2086 # the options split into words
	part "${spec%%:*}" "$bin/opfuzz" run ${spec#*:} \
		--threads "${RUSSET_GATE_FUZZ_THREADS:-24}" --out "$out/${spec%%:*}" || status=1
done
for fixture in "${crash[@]}"; do
	part "crash-$fixture" "$bin/opfuzz" crash --fixture "$fixture" "${crash_args[@]+"${crash_args[@]}"}" \
		--out "$out/crash-$fixture" || status=1
done
wait $roundtrip || status=1
cp "$root/target/roundtrip/$seed/results.jsonl" "$out/roundtrip-results.jsonl" 2>/dev/null
case $step in
A) part crash-macos "$here/crash-macos.sh" "$target27" russet-macos26 || status=1 ;;
C)
	part crash-macos env RUSSET_CRASH_DELETE=1 "$here/crash-macos.sh" "$target27" russet-macos26 || status=1
	cp -r "$root/target/crash-macos" "$out/crash-macos" 2>/dev/null
	part pjdfstest env RUSSET_BIN="$bin/russet" "$here/pjdfstest.sh" unlink rmdir || status=1
	cp -r "$root/target/pjdfstest/plain-ci" "$out/pjdfstest" 2>/dev/null
	part delete-batch env RUSSET_BIN_DIR="$bin" "$here/delete-batch.sh" "$target27" russet-macos26 || status=1
	part delete-all env RUSSET_BIN_DIR="$bin" "$here/delete-all.sh" "$target27" russet-macos26 || status=1
	part delete-session env RUSSET_BIN_DIR="$bin" "$here/delete-session.sh" plain-ci enc-new-100 || status=1
	;;
D)
	if [[ $rules == D ]]; then sample=RUSSET_CRASH_METADATA=1; else sample=RUSSET_CRASH_OVERWRITE=1; fi
	part crash-macos env "$sample" "$here/crash-macos.sh" "$target27" russet-macos26 || status=1
	cp -r "$root/target/crash-macos" "$out/crash-macos" 2>/dev/null
	part compressed-batch env RUSSET_BIN_DIR="$bin" "$here/compressed-batch.sh" "$target27" russet-macos26 || status=1
	part clone-batch env RUSSET_BIN_DIR="$bin" "$here/clone-batch.sh" "$target27" russet-macos26 || status=1
	if [[ $rules == D ]]; then
		part metadata-batch env RUSSET_BIN_DIR="$bin" "$here/metadata-batch.sh" "$target27" russet-macos26 || status=1
	fi
	part differential env RUSSET_BIN_DIR="$bin" RUSSET_DIFF_STEP="$rules" RUSSET_DIFF_SEED="$seed" \
		"$here/differential.sh" "$target27" russet-macos26 || status=1
	# The external suites, in the suites image (harness/suites.sh).
	for fixture in plain-ci enc-new-100; do
		part "fsx-$fixture" "$here/suites.sh" fsx "$fixture" "${RUSSET_GATE_FSX_SECONDS:-3600}" "$seed" || status=1
	done
	part pjdfstest env RUSSET_PJD_OWNER=disk "$here/suites.sh" pjdfstest plain-ci harness/pjdfstest-expected-d.txt all || status=1
	part fstests "$here/suites.sh" fstests plain-ci-1g -g generic -E "$here/fstests-exclude.txt" || status=1
	cp -r "$root/target/suites" "$out/suites" 2>/dev/null
	;;
esac
if [[ $step == C || $step == D ]]; then
	soak=${RUSSET_GATE_SOAK:-500}
	part soak-27 "$bin/roundtrip" run --rounds "$soak" --chain "$soak" --release 27 \
		--target "27=$target27" --seed $((seed + 27)) --step "$rules" --templates plain-ci-1g &
	soak27=$!
	part soak-26 "$bin/roundtrip" run --rounds "$soak" --chain "$soak" --release 26 \
		--seed $((seed + 26)) --step "$rules" --templates enc-new-1g || status=1
	wait $soak27 || status=1
	for r in 27 26; do
		cp "$root/target/roundtrip/$((seed + r))/results.jsonl" "$out/soak-$r-results.jsonl" 2>/dev/null
	done
fi
echo "$(stamp) gate done: exit $status" | tee -a "$out/gate.log"
exit $status
