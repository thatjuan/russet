#!/usr/bin/env bash
# Read-write mounts of copies of plain-cs-100 driven to the main free queue's bound and
# to the free-space floor (issue 127). Linux only, run on spider as an unprivileged user:
#
#   cargo xtask spider -- tests/mount/bound.sh
#
# Each case logs every operation that answered success. When the mount stops taking
# changes, `russet unmount` must succeed, since the mount commits what it has before
# the bound refuses a commit; every logged operation must then be on the image, which
# `russet check` must find clean with block 0 current, and `russet info` must refuse a
# read-write mount. RUSSET=<binary> tests that binary instead of a debug build.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
# shellcheck source-path=SCRIPTDIR source=write-retries.sh
source "$root/tests/mount/write-retries.sh"
if [[ -n ${RUSSET:-} ]]; then
    russet=$(realpath "$RUSSET")
else
    cargo build -q -p russet --manifest-path "$root/Cargo.toml"
    russet="$root/target/debug/russet"
fi
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-bound.XXXXXX")
mnt="$work/mnt"
img="$work/plain-cs-100.img"
mkdir "$mnt"
failures=0

cleanup() {
    if mountpoint -q "$mnt"; then fusermount3 -u -z "$mnt" 2>/dev/null || true; fi
    pkill -f "russet mount $work/" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*"
    failures=$((failures + 1))
}

mount_rw() {
    mount_with_retry_log "$russet" "$img" "$mnt" "$work/mount.err" || {
        fail "the read-write mount failed"
        exit 1
    }
}

fresh() {
    gunzip -c "$root/fixtures/out/plain-cs-100.img.gz" | cp --sparse=always /dev/stdin "$img"
    rm -f "$img.russet-rollback"
    mount_rw
}

# After the mount stopped: unmount, then everything in $work/done must be there.
finish() {
    local what=$1 why retries
    if "$russet" unmount "$mnt" 2>"$work/unmount.err"; then
        wait "$retry_mount_pid" || fail "$what: the mount exited with an error"
    else
        cat "$work/unmount.err"
        fail "$what: russet unmount"
        exit 1
    fi
    retries=$(write_room_retries "$work/mount.err") || fail "$what: missing write room retry count"
    echo "$what: ${retries:-unknown} write room retries"
    [[ $what == "the floor" || $retries == 0 ]] || fail "$what: reached the write room fallback"
    "$russet" check "$img" | tail -1 | grep -q '^0 findings' || fail "$what: russet check"
    "$russet" info "$img" >"$work/info.txt"
    grep -q 'not cleanly unmounted' "$work/info.txt" && fail "$what: block 0 is behind"
    why=$(grep -o 'writable: .*' "$work/info.txt")
    [[ $why == "writable: no"* ]] || fail "$what: still writable after the mount stopped ($why)"
    if [[ $what == "the queue's bound" && $why != "writable: no (the main free queue"* ]]; then
        fail "$what: stopped for a different reason ($why)"
    fi
    echo "$what: $why"
    "$russet" mount "$img" "$mnt" 2>/dev/null
    local missing=0
    while read -r kind path sum; do
        case $kind in
        d) [[ -d $mnt/$path ]] ;;
        f) [[ -f $mnt/$path ]] ;;
        l) [[ -L $mnt/$path ]] ;;
        s) [[ $(sha256sum <"$mnt/$path" | cut -d' ' -f1) == "$sum" ]] ;;
            x) [[ ! -e $mnt/$path ]] ;;
        esac || missing=$((missing + 1))
    done <"$work/done"
    [[ $missing -eq 0 ]] || fail "$what: $missing of $(wc -l <"$work/done") operations that answered success are missing"
    echo "$what: $(wc -l <"$work/done") operations, all on the image"
    fusermount3 -u "$mnt"
    sleep 0.5
}

echo "== pinned retirements until the main free queue's bound"
fresh
# Large embedded attributes occupy separate catalog leaves. Interleave those leaves
# with ones that stay live, so removals queue starting metadata in separate runs.
pin_count=900
python3 - "$mnt" "$pin_count" <<'PY'
from pathlib import Path
import os
import sys

root = Path(sys.argv[1])
victims, kept = root / "victims", root / "kept"
victims.mkdir()
kept.mkdir()
value = b"x" * 3000
for i in range(int(sys.argv[2])):
    for parent in (victims, kept):
        path = parent / str(i)
        path.touch()
        os.setxattr(path, "user.bound", value)
PY
"$russet" unmount "$mnt"
wait "$retry_mount_pid"
mount_rw
python3 - "$mnt" "$pin_count" >"$work/done" <<'PY'
from pathlib import Path
import errno
import os
import sys

root = Path(sys.argv[1]) / "victims"
fd = os.open(root, os.O_RDONLY)
count = int(sys.argv[2])
for i in range(count):
    try:
        (root / str(i)).unlink()
    except OSError as err:
        if err.errno != errno.EROFS:
            raise
        break
    print(f"x victims/{i}")
    if i % 12 == 11:
        os.fsync(fd)
else:
    raise RuntimeError("the mount deleted every file without reaching the queue bound")
os.close(fd)
for i in range(count):
    print(f"f kept/{i}")
PY
finish "the queue's bound"

echo "== 1 MiB files until the floor"
fresh
: >"$work/done"
n=0
while :; do
    head -c 1048576 /dev/urandom >"$work/data"
    cp "$work/data" "$mnt/data$n" 2>"$work/op.err" || break
    echo "s data$n $(sha256sum <"$work/data" | cut -d' ' -f1)" >>"$work/done"
    n=$((n + 1))
    ((n < 1000)) || { fail "no floor after $n MiB"; break; }
done
grep -Eq "No space left on device|Read-only file system" "$work/op.err" || { cat "$work/op.err"; fail "the copy stopped with something else than ENOSPC"; }
# The mount may take more changes after ENOSPC; it stops once nothing fits.
for i in $(seq 100000); do mkdir "$mnt/after$i" 2>/dev/null || break; echo "d after$i" >>"$work/done"; done
finish "the floor"

echo "== two writers until the floor"
fresh
# Put the mount close to the floor before starting both writers. The one-writer
# case above checks that it can get there from a fresh image.
dd if=/dev/zero of="$mnt/ballast" bs=1M count=30 conv=fsync status=none
: >"$work/done.1"
: >"$work/done.2"
writers=()
for w in 1 2; do
    (
        mkdir "$mnt/w$w" && echo "d w$w" >>"$work/done.$w" || exit 0
        n=0
        while mkdir "$mnt/w$w/d$n" 2>/dev/null; do
            echo "d w$w/d$n" >>"$work/done.$w"
            touch "$mnt/w$w/d$n/f" 2>/dev/null || break
            echo "f w$w/d$n/f" >>"$work/done.$w"
            n=$((n + 1))
        done
    ) &
    writers+=("$!")
done
readers=()
for r in 1 2 3 4; do
    ( while mountpoint -q "$mnt" && [[ ! -e $work/stop ]]; do find "$mnt" -maxdepth 2 >/dev/null 2>&1 || true; done ) &
    readers+=("$!")
done
wait "${writers[@]}"
touch "$work/stop"
wait "${readers[@]}"
cat "$work/done.1" "$work/done.2" >"$work/done"
[[ -s $work/done.1 && -s $work/done.2 ]] || fail "both writers must make progress"
finish "two writers"

if [[ $failures -gt 0 ]]; then
    echo "$failures failures"
    exit 1
fi
echo "all bound tests passed"
