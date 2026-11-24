#!/usr/bin/env bash
# Runs bench/run.sh against russet mount on both images and writes
# <out>/<name>-plain.json and <out>/<name>-enc.json.
#   sudo measure.sh <bench dir> <russet binary> <name> <out dir> [run.sh --only list] [mount options...]
# The --only list may be empty ("") for every workload.
set -euo pipefail
bench=$1 bin=$2 name=$3 out=$4 only=${5:-}
shift $(($# < 5 ? $# : 5))
mnt=/mnt/russet-bench
mkdir -p "$out" "$mnt"
pass=$(mktemp)
echo bench-passphrase >"$pass"
devs=()
cleanup() {
  umount "$mnt" 2>/dev/null || true
  while pgrep -x russet >/dev/null; do sleep 0.1; done
  for d in "${devs[@]}"; do losetup -d "$d"; done
  rm -f "$pass"
}
trap cleanup EXIT

for image in plain enc; do
  loop=$(losetup --direct-io=on -r -P -f --show "/srv/russet/bench/bench-$image.img")
  devs+=("$loop")
  udevadm settle
  dev=${loop}p1
  secret=
  [[ $image == plain ]] || secret="--passphrase-file $pass"
  remount="umount $mnt 2>/dev/null; while pgrep -x russet >/dev/null; do sleep 0.1; done
    echo 3 > /proc/sys/vm/drop_caches; $bin mount $dev $mnt $secret $*"
  "$bench/run.sh" --mount "$mnt" --label "russet $name $image" --driver russet --device "$dev" \
    ${only:+--only "$only"} --remount "$remount" --out "$out/$name-$image.json" || true
  umount "$mnt"
  while pgrep -x russet >/dev/null; do sleep 0.1; done
done
