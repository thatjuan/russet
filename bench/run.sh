#!/usr/bin/env bash
# Runs the benchmark workloads against a mounted copy of the data set built by
# dataset.sh and writes one result file for report.py. Run it as root: the
# remount command usually needs to drop caches.
#
#   bench/run.sh --mount <dir> --label <name> --out <file.json> --remount <command>
#                [--driver <process name>] [--device <block device>]
#                [--only W1,W4-zlib,...] [--runs 3]
#
# --remount runs before every run of every workload so that each starts cold:
# unmount, `echo 3 > /proc/sys/vm/drop_caches`, mount again.
# --driver names a FUSE daemon; its CPU time is read from /proc/<pid>/stat
# around each run. Without it, the reader's system time stands for the driver.
#
#   W1        fio sequential read of seq/, 1 MiB, buffered, one job     MiB/s
#   W2        read every file under small/, 8 readers                   files/s, MiB/s
#   W3        find tree/ -type f -printf '%s\n'                         entries/s
#   W4-<c>    read every file under comp/<c>/, 8 readers                MiB/s
#   W5        fio random 4 KiB reads of rand/, buffered, 8 jobs, 30 s   IOPS, p50, p99
#             at most; each job reads its own eighth of the file, every
#             block once, so the page cache cannot serve a repeat
#
# A run fails if the tool reports an error or the bytes or files read differ
# from dataset.manifest.json. The failure is recorded in the result file, the
# remaining workloads still run, and the script exits 1.
set -euo pipefail
export LC_ALL=C
source "$(dirname "$0")/lib.sh"

usage() { sed -n '2,/^set /{/^set /d;s/^# \{0,1\}//;p}' "$0" >&2; exit 2; }

ALL=(W1 W2 W3 W4-zlib W4-lzvn W4-lzfse W4-lzbitmap W5)
mount= label= out= remount= driver= device= only= runs=3
while (($#)); do
  case $1 in
    --mount) mount=$2 ;;
    --label) label=$2 ;;
    --out) out=$2 ;;
    --remount) remount=$2 ;;
    --driver) driver=$2 ;;
    --device) device=$2 ;;
    --only) only=$2 ;;
    --runs) runs=$2 ;;
    *) usage ;;
  esac
  shift 2
done
[[ -n $mount && -n $label && -n $out && -n $remount ]] || usage
workloads=("${ALL[@]}")
[[ -z $only ]] || IFS=, read -ra workloads <<<"$only"

readtree=$scratch/readtree
cc -O2 -pthread -o "$readtree" "$bench_dir/readtree.c"

# expect <manifest key> <field> <actual>: fails the run on any difference.
expect() {
  local want
  want=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]][sys.argv[3]])' \
    "$bench_dir/dataset.manifest.json" "$1" "$2")
  [[ $3 == "$want" ]] || die "$label: $1 $2: read $3, manifest lists $want"
}

# The single file in directory $1.
only_file() {
  local f
  f=$(find "$1" -type f)
  [[ -n $f && $f != *$'\n'* ]] || die "$1 should hold exactly one file"
  echo "$f"
}

# Fails the run with readtree's error count and first error.
read_errors() {
  cat "$scratch/err" >&2
  die "$label $w: $(wc -l <"$scratch/err") read errors, first: $(head -1 "$scratch/err")"
}

# Runs workload $1 once, cold, and appends its record. It runs in a subshell,
# so die ends only this run; errexit is off there, so every failure must die.
run_once() {
  local w=$1 run=$2 me=$BASHPID cpu0 cpu1 t0 t1 pid= drv0 drv=null m key file= part
  bash -c "$remount" >&2 || die "remount failed"
  case $w in
    W1) file=$(only_file "$mount/seq") || die "$label W1: no seq/ file" ;;
    W5)
      file=$(only_file "$mount/rand") || die "$label W5: no rand/ file"
      part=$(($(stat -c %s "$file") / 8))
      ;;
  esac
  if [[ -n $driver ]]; then
    pid=$(pgrep -n -x "$driver") || die "no $driver process after remount"
    drv0=$(process_cpu "$pid")
  fi
  cpu0=$(children_cpu "$me")
  t0=${EPOCHREALTIME/./}
  case $w in
    W1)
      fio --name=W1 --filename="$file" --readonly --rw=read --bs=1M \
        --ioengine=psync --direct=0 --numjobs=1 --output-format=json --output="$scratch/out" >&2 || die "$label W1: fio failed"
      ;;
    W2) "$readtree" "$mount/small" 8 >"$scratch/out" 2>"$scratch/err" || read_errors ;;
    W3) find "$mount/tree/" -type f -printf '%s\n' >"$scratch/out" || die "$label W3: find failed" ;;
    W4-*) "$readtree" "$mount/comp/${w#W4-}" 8 >"$scratch/out" 2>"$scratch/err" || read_errors ;;
    W5)
      fio --name=W5 --filename="$file" --readonly --rw=randread --bs=4k --size="$part" \
        --offset_increment="$part" --ioengine=psync --direct=0 --numjobs=8 --runtime=30 --group_reporting \
        --percentile_list=50:99 --output-format=json --output="$scratch/out" >&2 || die "$label W5: fio failed"
      ;;
    *) die "unknown workload $w" ;;
  esac
  t1=${EPOCHREALTIME/./}
  cpu1=$(children_cpu "$me")
  [[ -z $pid ]] || drv=$(($(process_cpu "$pid") - drv0))

  case $w in
    W1)
      m=$(fio_metrics "$scratch/out")
      expect seq bytes "$(field "$m" bytes)"
      ;;
    W2 | W4-*)
      key=small
      [[ $w == W2 ]] || key=comp/${w#W4-}
      m=$(<"$scratch/out")
      expect "$key" files "$(field "$m" files)"
      expect "$key" bytes "$(field "$m" bytes)"
      ;;
    W3)
      m="{\"entries\": $(wc -l <"$scratch/out")}"
      expect tree files "$(field "$m" entries)"
      ;;
    W5)
      expect rand bytes "$(stat -c %s "$file")"
      m=$(fio_metrics "$scratch/out")
      ;;
  esac
  record "$w" "$run" $((t1 - t0)) "$cpu0" "$cpu1" "$drv" "$m"
  say "$label $w run $run: $m"
}

# A workload that fails is recorded with its error and not run again; the
# others still run, and the script exits 1 at the end.
failed=()
for w in "${workloads[@]}"; do
  for ((run = 1; run <= runs; run++)); do
    if ! (run_once "$w" "$run"); then
      failed+=("$w")
      record_error "$w" "$run" "$(cat "$scratch/error" 2>/dev/null || echo "run failed")"
      rm -f "$scratch/error"
      break
    fi
  done
done
desc=unknown
[[ -z $device ]] || desc=$(describe_device "$device")
finish "$out" "$label" "$desc" "$(python3 -c 'import json,sys; print(json.dumps({"mount": sys.argv[1], "remount": sys.argv[2], "driver": sys.argv[3] or None}))' "$mount" "$remount" "$driver")"
((${#failed[@]} == 0)) || { echo "FAIL: $label: ${failed[*]}" >&2; exit 1; }
