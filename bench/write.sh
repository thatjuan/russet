#!/usr/bin/env bash
# write.sh <blank image> [<runs>]: the write benchmark of #72 on a read-write mount, with
# the matching reads, on spider. The image is a blank APFS image of a few GiB (bench/
# make-write-image.sh), on NVMe; every run uses a fresh copy beside it.
#
#   bench/write.sh /srv/russet/bench/write-8g.img
#
# Writes, through `russet mount --read-write`, each timed to the end of `russet unmount`,
# which commits:
#   seq      cp of a 4 GiB file of random bytes from tmpfs                  MiB/s
#   small    cp -r of 100,000 files of 1 to 8 KiB in 100 directories        files/s
#   fsync    1,000 files of 4 KiB, each written, fsync'd and closed          files/s
# Reads, after a read-only remount and dropping the page cache (sudo), of what was
# written:
#   seq      fio sequential read, 1 MiB, buffered, one job                  MiB/s
#   small    read every file, 8 readers (readtree)                          files/s
# Prints the median of <runs> (default 3) as a Markdown table, and every run's figure
# with the one-minute load average at its start, which it waits to fall under 1.
# RUSSET_BENCH_PASSPHRASE_FILE unlocks an encrypted image (make-write-image.sh with a
# passphrase), for the step B figures.
set -euo pipefail
export LC_ALL=C
[[ $# -ge 1 ]] || { sed -n '2,/^set /{/^set /d;s/^# \{0,1\}//;p}' "$0" >&2; exit 2; }
blank=$(realpath "$1")
runs=${2:-3}
root=$(cd "$(dirname "$0")/.." && pwd)
russet=${RUSSET:-$root/target/release/russet}
[[ -x $russet ]] || (cd "$root" && cargo build -q --release -p russet)
readtree=$root/target/readtree
[[ -x $readtree ]] || gcc -O2 -pthread -o "$readtree" "$root/bench/readtree.c"
work=$(dirname "$blank")/write-bench
src=/tmp/russet-write-src
# Ubuntu's AppArmor profile for fusermount3 allows mount points under /tmp, /mnt, /media
# and home folders, not beside an image in /srv. Where the mount point is costs nothing.
mnt=$(mktemp -d /tmp/russet-write-mnt.XXXXXX)
secret=()
[[ -n ${RUSSET_BENCH_PASSPHRASE_FILE:-} ]] && secret=(--passphrase-file "$RUSSET_BENCH_PASSPHRASE_FILE")
mkdir -p "$work"
cleanup() {
    if mountpoint -q "$mnt"; then "$russet" unmount "$mnt" || fusermount3 -u -z "$mnt"; fi
    rm -rf "$src" "$work"
    rmdir "$mnt"
}
trap cleanup EXIT

echo "making the source data in tmpfs" >&2
mkdir -p "$src/small"
head -c $((4 << 30)) /dev/urandom >"$src/seq"
python3 - "$src/small" <<'PY'
import os, random, sys
rng = random.Random(72)
for d in range(100):
    os.mkdir(os.path.join(sys.argv[1], f"d{d:02}"))
    for f in range(1000):
        with open(os.path.join(sys.argv[1], f"d{d:02}", f"f{f:03}"), "wb") as out:
            out.write(os.urandom(rng.randint(1024, 8192)))
PY

now() { date +%s.%N; }
fresh() {
    "$russet" unmount "$mnt" 2>/dev/null || true
    cp --sparse=always "$blank" "$work/image.img"
    rm -f "$work/image.img.russet-rollback"
    "$russet" mount "${secret[@]+"${secret[@]}"}" "$work/image.img" "$mnt" --read-write=require 2>&1 | { grep -v hint: >&2 || true; }
}
reread() {
    "$russet" mount "${secret[@]+"${secret[@]}"}" "$work/image.img" "$mnt" 2>&1 | { grep -v hint: >&2 || true; }
    sudo sh -c 'echo 3 > /proc/sys/vm/drop_caches'
}
declare -A figures
record() { figures[$1]+="$2 "; echo "$1: $2" >&2; }

for run in $(seq "$runs"); do
    # Each run waits, up to ten minutes, for the one-minute load to settle under 1,
    # which the previous run's copying keeps above it for a while.
    for _ in $(seq 120); do
        awk '{exit !($1 < 1)}' /proc/loadavg && break
        sleep 5
    done
    load=$(cut -d' ' -f1 /proc/loadavg)
    echo "== run $run, load $load" >&2
    record load "$load"
    fresh
    t=$(now)
    cp "$src/seq" "$mnt/seq"
    "$russet" unmount "$mnt"
    record write-seq "$(python3 -c "print(round(4096 / ($(now) - $t)))")"
    reread
    got=$(fio --name=seq --filename="$mnt/seq" --rw=read --bs=1M --ioengine=psync \
        --numjobs=1 --output-format=json | python3 -c 'import json,sys; print(round(json.load(sys.stdin)["jobs"][0]["read"]["bw"] / 1024))')
    record read-seq "$got"
    fusermount3 -u "$mnt"
    sleep 0.5

    fresh
    t=$(now)
    cp -r "$src/small" "$mnt/small"
    "$russet" unmount "$mnt"
    record write-small "$(python3 -c "print(round(100000 / ($(now) - $t)))")"
    reread
    t=$(now)
    "$readtree" "$mnt/small" 8 >/dev/null
    record read-small "$(python3 -c "print(round(100000 / ($(now) - $t)))")"
    fusermount3 -u "$mnt"
    sleep 0.5

    fresh
    t=$(now)
    python3 - "$mnt" <<'PY'
import os, sys
block = os.urandom(4096)
os.mkdir(os.path.join(sys.argv[1], "fsync"))
for i in range(1000):
    fd = os.open(os.path.join(sys.argv[1], "fsync", f"f{i}"), os.O_WRONLY | os.O_CREAT, 0o644)
    os.write(fd, block)
    os.fsync(fd)
    os.close(fd)
PY
    record write-fsync "$(python3 -c "print(round(1000 / ($(now) - $t)))")"
    "$russet" unmount "$mnt"
    "$russet" check "${secret[@]+"${secret[@]}"}" "$work/image.img" | tail -1 | grep -q '^0 findings' || { echo "russet check failed" >&2; exit 1; }
done

median() { tr ' ' '\n' <<<"$1" | grep . | sort -n | awk '{v[NR]=$1} END {print v[int((NR+1)/2)]}'; }
echo
echo "| Workload | Write | Read |"
echo "|---|---|---|"
echo "| 4 GiB sequential, MiB/s | $(median "${figures[write-seq]}") | $(median "${figures[read-seq]}") |"
echo "| 100,000 files of 1 to 8 KiB, files/s | $(median "${figures[write-small]}") | $(median "${figures[read-small]}") |"
echo "| 4 KiB file with fsync each, files/s | $(median "${figures[write-fsync]}") | |"
echo
for k in load write-seq read-seq write-small read-small write-fsync; do echo "$k: ${figures[$k]}"; done
