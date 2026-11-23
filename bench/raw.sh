#!/usr/bin/env bash
# Measures the ceiling of a block device with O_DIRECT, in the same result
# format as run.sh so that report.py puts it beside the tools:
#
#   W1  sequential 1 MiB reads of the first 8 GiB, libaio, queue depth 16   MiB/s
#   W5  random 4 KiB reads, 8 jobs of psync, 30 s                          IOPS, p50, p99
#
#   bench/raw.sh --label <name> --out <file.json> [--runs 3] <device>
#
# Read-only, but run it as root to open the device.
set -euo pipefail
export LC_ALL=C
source "$(dirname "$0")/lib.sh"

label= out= runs=3
while (($# > 1)); do
  case $1 in
    --label) label=$2 ;;
    --out) out=$2 ;;
    --runs) runs=$2 ;;
    *) sed -n '2,10p' "$0" >&2; exit 2 ;;
  esac
  shift 2
done
dev=${1:-}
[[ -b $dev && -n $label && -n $out ]] || { sed -n '2,10p' "$0" >&2; exit 2; }

for w in W1 W5; do
  for ((run = 1; run <= runs; run++)); do
    if [[ $w == W1 ]]; then
      args=(--rw=read --bs=1M --size=8g --ioengine=libaio --iodepth=16 --numjobs=1)
    else
      args=(--rw=randread --bs=4k --ioengine=psync --numjobs=8 --time_based --runtime=30
        --group_reporting --percentile_list=50:99)
    fi
    cpu0=$(children_cpu "$$")
    t0=${EPOCHREALTIME/./}
    fio --name="raw-$w" --filename="$dev" --readonly --direct=1 "${args[@]}" \
      --output-format=json --output="$scratch/out" >&2 || die "$label $w: fio failed"
    t1=${EPOCHREALTIME/./}
    cpu1=$(children_cpu "$$")
    m=$(fio_metrics "$scratch/out")
    record "$w" "$run" $((t1 - t0)) "$cpu0" "$cpu1" null "$m"
    say "$label $w run $run: $m"
  done
done
finish "$out" "$label" "$(describe_device "$dev")" '{"raw": true}'
