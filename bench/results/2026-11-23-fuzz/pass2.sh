#!/usr/bin/env bash
# Second pass, in reverse order: after first, then before.
set -euo pipefail
cd ~/bench-15
B=$HOME/build/apfs-linux/thatjuan/issue-15/bench
M=$B/results/2026-11-23-russet/measure.sh
sudo "$M" "$B" "$HOME/bench-15/after/russet" after2 "$HOME/bench-15/out" >after2.log 2>&1
sudo "$M" "$B" "$HOME/bench-15/before/russet" before2 "$HOME/bench-15/out" >before2.log 2>&1
grep -c FAIL after2.log before2.log || true
