#!/usr/bin/env bash
# Mounts one image with russet in the foreground, runs one workload cold under
# `perf record -g` of the server, then logs the server's counters (SIGUSR1)
# and unmounts. Writes <out>/<name>.perf.txt (top symbols) and <name>.log.
#   sudo profile.sh <bench dir> <russet binary> <plain|enc> <W1|W2|W3|W4-<codec>|W5> <name> <out dir> [mount options...]
set -euo pipefail
bench=$1 bin=$2 image=$3 w=$4 name=$5 out=$6
shift 6
mnt=/mnt/russet-bench
mkdir -p "$out" "$mnt"
pass=$(mktemp)
echo bench-passphrase >"$pass"
loop=$(losetup --direct-io=on -r -P -f --show "/srv/russet/bench/bench-$image.img")
udevadm settle
cleanup() {
  umount "$mnt" 2>/dev/null || true
  while pgrep -x russet >/dev/null; do sleep 0.1; done
  losetup -d "$loop"
  rm -f "$pass"
}
trap cleanup EXIT
secret=()
[[ $image == plain ]] || secret=(--passphrase-file "$pass")
echo 3 >/proc/sys/vm/drop_caches
RUST_LOG=info "$bin" mount "${loop}p1" "$mnt" "${secret[@]}" --foreground "$@" 2>"$out/$name.log" &
until mountpoint -q "$mnt"; do sleep 0.1; done
pid=$(pgrep -n -x russet)
cc -O2 -pthread -o /tmp/readtree "$bench/readtree.c"
perf record -g -o "$out/$name.perf.data" -p "$pid" 2>/dev/null &
perf_pid=$!
sleep 0.5
case $w in
  W1) fio --name=W1 --filename="$(find "$mnt/seq" -type f)" --readonly --rw=read --bs=1M \
        --ioengine=psync --direct=0 --numjobs=1 --output-format=terse | cut -d';' -f7 ;;
  W2) /tmp/readtree "$mnt/small" 8 ;;
  W3) find "$mnt/tree/" -type f -printf '%s\n' | wc -l ;;
  W4-*) /tmp/readtree "$mnt/comp/${w#W4-}" 8 ;;
  W5) f=$(find "$mnt/rand" -type f); part=$(($(stat -c %s "$f") / 8))
      fio --name=W5 --filename="$f" --readonly --rw=randread --bs=4k --size="$part" \
        --offset_increment="$part" --ioengine=psync --direct=0 --numjobs=8 --runtime=30 \
        --group_reporting --output-format=terse | cut -d';' -f8 ;;
esac
kill -INT "$perf_pid"; wait "$perf_pid" || true
kill -USR1 "$pid"; sleep 0.5
perf report -i "$out/$name.perf.data" --no-children --sort symbol --stdio 2>/dev/null \
  | grep -E "^ +[0-9]" | head -15 >"$out/$name.perf.txt" || true
rm -f "$out/$name.perf.data"
cat "$out/$name.perf.txt"
grep -E "read requests|caches:" "$out/$name.log" || true
