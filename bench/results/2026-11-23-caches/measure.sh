#!/usr/bin/env bash
# Runs W2 and W3 against russet mount, before and after #13, plus W3 with
# --cache-mb 16. Records each server's VmHWM just before it is unmounted.
#   sudo measure.sh <bench dir> <before binary> <after binary> <out dir>
set -euo pipefail
bench=$1 before=$2 after=$3 out=$4
mnt=/mnt/russet-bench
img=/srv/russet/bench/bench-plain.img
mkdir -p "$out" "$mnt"
dev=$(losetup --direct-io=on -r -P -f --show "$img")p1
udevadm settle
cleanup() {
  umount "$mnt" 2>/dev/null || true
  while pgrep -x russet >/dev/null; do sleep 0.1; done
  losetup -j "$img" | cut -d: -f1 | xargs -r -n1 losetup -d
}
trap cleanup EXIT

# measure <name> <binary> <workload> [mount options...]
measure() {
  local name=$1 bin=$2 w=$3
  shift 3
  local hwm=$out/$name-$w.hwm
  : >"$hwm"
  local remount="pid=\$(pgrep -n -x russet) && grep VmHWM /proc/\$pid/status >>$hwm
    umount $mnt 2>/dev/null; while pgrep -x russet >/dev/null; do sleep 0.1; done
    echo 3 > /proc/sys/vm/drop_caches; $bin mount $dev $mnt $*"
  "$bench/run.sh" --mount "$mnt" --label "russet $name" --driver russet --device "$dev" \
    --only "$w" --remount "$remount" --out "$out/$name-$w.json"
  grep VmHWM "/proc/$(pgrep -n -x russet)/status" >>"$hwm"
  umount "$mnt"
  while pgrep -x russet >/dev/null; do sleep 0.1; done
}

for w in W2 W3; do
  measure before "$before" "$w"
  measure after "$after" "$w"
done
measure after-16 "$after" W3 --cache-mb 16
