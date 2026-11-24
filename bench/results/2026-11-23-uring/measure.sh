#!/usr/bin/env bash
# Runs all five workloads on both images over both transports with one russet binary,
# with the kernel's io_uring transport switched on for the run and restored after:
#   sudo measure.sh <bench dir> <russet binary> <out dir> [passes]
# Each pass writes <out>/devfuse<N>-{plain,enc}.json and <out>/uring<N>-{plain,enc}.json.
set -euo pipefail
bench=$1 bin=$2 out=$3 passes=${4:-1}
measure=$(dirname "$0")/../2026-11-23-russet/measure.sh
param=/sys/module/fuse/parameters/enable_uring
was=$(cat "$param")
trap 'echo "$was" >"$param"' EXIT
echo Y >"$param"
for pass in $(seq "$passes"); do
  "$measure" "$bench" "$bin" "devfuse$pass" "$out" "" --transport dev-fuse
  "$measure" "$bench" "$bin" "uring$pass" "$out" "" --transport uring
done
