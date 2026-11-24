#!/usr/bin/env bash
# Pass 1 of the before/after bench for #11: main 40a5c0d, then thatjuan/issue-11 396b101,
# with the russet-2026-11-23 measure.sh. Run on spider from ~/bench-11.
set -euo pipefail
cd ~/bench-11
mkdir -p before after
[[ -f russet-before ]] && mv russet-before before/russet
[[ -f russet-after ]] && mv russet-after after/russet
sudo rm -rf out
B=$HOME/build/apfs-linux/bench-main/bench
M=$B/results/2026-11-23-russet/measure.sh
sudo "$M" "$B" "$HOME/bench-11/before/russet" before "$HOME/bench-11/out" >before.log 2>&1
sudo "$M" "$B" "$HOME/bench-11/after/russet" after "$HOME/bench-11/out" >after.log 2>&1
grep -c FAIL before.log after.log || true
ls out
