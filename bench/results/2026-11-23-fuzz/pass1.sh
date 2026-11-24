#!/usr/bin/env bash
# Pass 1 of the before/after bench for #15: main 410a044, then thatjuan/issue-15, with
# the russet-2026-11-23 measure.sh. Run on spider from ~/bench-15 after build.sh.
set -euo pipefail
cd ~/bench-15
sudo rm -rf out
B=$HOME/build/apfs-linux/thatjuan/issue-15/bench
M=$B/results/2026-11-23-russet/measure.sh
sudo "$M" "$B" "$HOME/bench-15/before/russet" before "$HOME/bench-15/out" >before.log 2>&1
sudo "$M" "$B" "$HOME/bench-15/after/russet" after "$HOME/bench-15/out" >after.log 2>&1
grep -c FAIL before.log after.log || true
ls out
