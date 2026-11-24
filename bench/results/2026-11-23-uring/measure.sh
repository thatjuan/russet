#!/usr/bin/env bash
# Runs all five workloads on both images with one russet binary in four setups: each
# transport with reads answered on the receiving thread, and with a pool of 16 read
# threads. The kernel's io_uring transport is switched on for the run and restored after:
#   sudo measure.sh <bench dir> <russet binary> <out dir> [passes]
# Pass N writes <out>/<setup>N-{plain,enc}.json. The binary must be a release build of
# the branch thatjuan/issue-16-uring-prototype, which has --transport and --read-threads.
set -euo pipefail
bench=$1 bin=$2 out=$3 passes=${4:-1}
measure=$(dirname "$0")/../2026-11-23-russet/measure.sh
param=/sys/module/fuse/parameters/enable_uring
was=$(cat "$param")
trap 'echo "$was" >"$param"' EXIT
echo Y >"$param"
for pass in $(seq "$passes"); do
  "$measure" "$bench" "$bin" "devfuse$pass" "$out" "" --transport dev-fuse
  "$measure" "$bench" "$bin" "devfuse-pool$pass" "$out" "" --transport dev-fuse --read-threads 16
  "$measure" "$bench" "$bin" "uring$pass" "$out" "" --transport uring
  "$measure" "$bench" "$bin" "uring-pool$pass" "$out" "" --transport uring --read-threads 16
done
