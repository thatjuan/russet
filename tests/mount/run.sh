#!/usr/bin/env bash
# Mounts every fixture with `russet mount` and checks the mounted tree against its
# manifest. Linux only, run on spider as an unprivileged user with passwordless sudo:
#
#   cargo xtask spider -- tests/mount/run.sh
#
# For each image in fixtures/out and each of its manifests: decompress it, mount the
# manifest's volume from the image file (passing the passphrase through a file
# descriptor when it has one), run check_mounted.py once and then 16 times in
# parallel, unmount, and confirm the server has exited. Then: a container of several
# volumes without --volume; statfs; --read-write on a refused volume; plain-ci through
# a loop device opened with O_DIRECT, mounted by root with --allow-other, with its
# read-ahead window raised and refused for writing without acknowledgement; a wrong passphrase; unmounting
# during a read; the kernel caches; that the passphrase shows up neither in ps, nor in
# the log, nor in a core dump; and the sandbox.
#
# RUSSET=<binary> tests that binary, a release build for example, instead of building
# the debug one. The sandbox probe exists only in debug builds and is skipped then.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
here="$root/tests/mount"
if [[ -n ${RUSSET:-} ]]; then
    russet=$(realpath "$RUSSET")
else
    cargo build -q -p russet --manifest-path "$root/Cargo.toml"
    russet="$root/target/debug/russet"
fi
"$russet" --version
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-mount.XXXXXX")
mnt="$work/mnt"
mkdir "$mnt"
loop=""
failures=0

cleanup() {
    if mountpoint -q "$mnt"; then fusermount3 -u -z "$mnt" 2>/dev/null || sudo umount -l "$mnt"; fi
    pkill -f "russet mount $work/" 2>/dev/null || true
    if [[ -n $loop ]]; then
        sudo pkill -f "russet mount $loop $mnt" 2>/dev/null || true
        sudo losetup -d "$loop"
    fi
    rm -rf "$work"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*"
    failures=$((failures + 1))
}

# The manifest field $2 of the volume in manifest $1.
volume_field() {
    python3 -c 'import json, sys; v = json.load(open(sys.argv[1]))["volume"][sys.argv[2]]; print(v or "")' "$1" "$2"
}

# Waits up to $2 seconds for process $1 to exit.
wait_gone() {
    local i
    for ((i = 0; i < $2 * 10; i++)); do
        [[ -d /proc/$1 ]] || return 0
        sleep 0.1
    done
    return 1
}

server_pid() {
    pgrep -n -f "russet mount $1 " || true
}

# What opening /etc/passwd from inside the server of the mount gives: "opened" or an
# errno name. Debug builds answer the attribute russet.debug.open-etc-passwd so.
probe() {
    ${1:-} python3 -c '
import errno, os, sys
try:
    os.getxattr(sys.argv[1], "russet.debug.open-etc-passwd")
    print("opened")
except OSError as e:
    print(errno.errorcode[e.errno])' "$mnt"
}

# Checks that the server of the mount is confined: no_new_privs, no capabilities (and,
# when it runs as root, an empty bounding set), and the probe refused. $1 is the
# server's pid, $2 sudo when root mounted.
check_confined() {
    local status sets=(CapInh CapPrm CapEff CapAmb)
    status=$(sudo cat "/proc/$1/status")
    grep -q '^NoNewPrivs:\s*1$' <<<"$status" || fail "server $1 lacks no_new_privs"
    [[ -n ${2:-} ]] && sets+=(CapBnd)
    for set in "${sets[@]}"; do
        grep -q "^$set:\s*0*$" <<<"$status" || fail "server $1 keeps capabilities: $(grep "^$set" <<<"$status")"
    done
    if [[ -z ${RUSSET:-} ]]; then
        local got
        got=$(probe "${2:-}")
        [[ $got == EACCES ]] || fail "the sandboxed server opened /etc/passwd: $got"
    fi
}

# Mounts image $1 described by manifest $2 in the background, as the current user.
mount_image() {
    local img=$1 manifest=$2 pass name
    pass=$(volume_field "$manifest" passphrase)
    name=$(volume_field "$manifest" name)
    if [[ -n $pass ]]; then
        "$russet" mount "$img" "$mnt" --volume "$name" --passphrase-fd 3 3<<<"$pass"
    else
        "$russet" mount "$img" "$mnt" --volume "$name"
    fi
}

check() {
    python3 "$here/check_mounted.py" "$mnt" "$1"
}

# Runs the checker 16 times at once on the same mount.
check_parallel() {
    local pids=() i ok=0
    for i in $(seq 16); do
        check "$1" >"$work/parallel.$i" 2>&1 &
        pids+=($!)
    done
    for i in "${!pids[@]}"; do
        wait "${pids[$i]}" || { ok=1; tail -3 "$work/parallel.$((i + 1))"; }
    done
    return $ok
}

unmount_and_wait() {
    fusermount3 -u "$mnt"
    wait_gone "$1" 10 || fail "server $1 still running after unmount"
}

# Each image has one manifest, or one per volume (multi.ci, multi.cs, ...). Images kept for
# a single test, such as the mid-delete checkpoints large-delete-*, have none.
for gz in "$root"/fixtures/out/*.img.gz; do
    name=$(basename "$gz" .img.gz)
    compgen -G "$root/fixtures/out/$name.*manifest.json" >/dev/null || continue
    img="$work/$name.img"
    gunzip -c "$gz" | cp --sparse=always /dev/stdin "$img"
    for manifest in "$root/fixtures/out/$name".*manifest.json; do
        echo "== $(basename "$manifest" .manifest.json)"
        if ! mount_image "$img" "$manifest"; then
            fail "$name: mount failed"
            continue
        fi
        pid=$(server_pid "$img")
        check_confined "$pid"
        check "$manifest" | tail -1 || fail "$name: check"
        check_parallel "$manifest" && echo "16 parallel checks passed" || fail "$name: parallel check"
        df -B4096 --output=size,used,avail,itotal "$mnt" | tail -1
        unmount_and_wait "$pid"
    done
done

echo "== a container of several volumes needs --volume"
status=0
"$russet" mount "$work/multi.img" "$mnt" 2>"$work/multi.err" || status=$?
[[ $status -eq 2 ]] || fail "mount without --volume exited $status, not 2"
grep -q '0 "MultiCI", 1 "MultiCS", 2 "MultiEnc"' "$work/multi.err" || fail "the volumes are not listed: $(cat "$work/multi.err")"
mountpoint -q "$mnt" && fail "mount without --volume left a mount"

echo "== statfs gives the container's blocks and free blocks"
mount_image "$work/plain-cs.img" "$root/fixtures/out/plain-cs.manifest.json"
pid=$(server_pid "$work/plain-cs.img")
# diskutil apfs list on macOS 27: 10240 blocks, 9968 not allocated.
read -r size avail < <(df -B4096 --output=size,avail "$mnt" | tail -1)
[[ $size -eq 10240 && $avail -eq 9968 ]] || fail "plain-cs: df shows $size blocks, $avail free"
unmount_and_wait "$pid"

echo "== --read-write on a refused volume mounts read-only, and =require fails"
img="$work/plain-cs.img"
"$russet" mount "$img" "$mnt" --read-write 2>"$work/rw.err" || fail "plain-cs: --read-write mount failed"
pid=$(server_pid "$img")
cat "$work/rw.err"
grep -q 'mounting volume "PlainCS" read-only, because:' "$work/rw.err" || fail "--read-write gave no reason"
grep -q 'MiB is free, under the floor of 64 MiB' "$work/rw.err" || fail "--read-write did not name the free space"
out=$(touch "$mnt/new" 2>&1) && fail "a write to the read-only mount succeeded"
[[ $out == *"Read-only file system"* ]] || fail "a write gave: $out"
unmount_and_wait "$pid"
status=0
"$russet" mount "$img" "$mnt" --read-write=require 2>"$work/rw.err" || status=$?
[[ $status -eq 6 ]] || fail "--read-write=require exited $status, not 6"
grep -q 'cannot be mounted read-write: .*MiB is free' "$work/rw.err" || fail "=require: $(cat "$work/rw.err")"
mountpoint -q "$mnt" && fail "--read-write=require left a mount"
"$russet" info "$img" | grep -q '  writable: no (.*MiB is free' || fail "info: plain-cs shows as writable"
"$russet" info "$work/plain-ci.img" | grep -q '  writable: yes' || fail "info: plain-ci shows as not writable"

echo "== plain-ci through a loop device, mounted by root"
img="$work/plain-ci.img"
manifest="$root/fixtures/out/plain-ci.manifest.json"
loop=$(sudo losetup --find --show --direct-io=on "$img")
sudo "$russet" mount "$loop" "$mnt" --allow-other
pid=$(pgrep -n -f "russet mount $loop ")
check_confined "$pid" sudo
[[ $(findmnt -rn -o FSTYPE --mountpoint "$mnt") == fuseblk.russet ]] || fail "loop: not fuseblk"
sudo python3 - "$loop" <<'PY' || fail "loop: the kernel did not hold the device"
import errno
import os
import sys

try:
    fd = os.open(sys.argv[1], os.O_RDONLY | os.O_EXCL)
except OSError as exc:
    assert exc.errno == errno.EBUSY, exc
else:
    os.close(fd)
    sys.exit(1)
PY
dev=$(awk -v m="$mnt" '$5 == m { d = $3 } END { print d }' /proc/self/mountinfo)
ra=$(cat "/sys/class/bdi/$dev-fuseblk/read_ahead_kb")
[[ $ra -eq 4096 ]] || fail "loop: the read-ahead window is $ra KiB, not 4096"
# The files belong to the user who ran sudo, who can read them all without it.
[[ $(stat -c %u:%g "$mnt") == "$(id -u):$(id -g)" ]] || fail "loop: the files are not owned by the user who ran sudo"
python3 "$here/check_mounted.py" "$mnt" "$manifest" | tail -1 || fail "loop: check"
sudo umount "$mnt"
wait_gone "$pid" 10 || fail "loop: server still running after umount"
# A qualifying block device still needs explicit acknowledgement at mount time.
sudo "$russet" info "$loop" | grep -q 'writable: yes (with --read-write, --i-have-a-backup' \
    || fail "loop: info did not show that the volume qualifies for writing"
status=0
sudo "$russet" mount "$loop" "$mnt" --read-write=require 2>"$work/loop.err" || status=$?
[[ $status -eq 6 ]] || fail "loop: required writing exited $status, not 6: $(cat "$work/loop.err")"
grep -qF -- '--i-have-a-backup' "$work/loop.err" || fail "loop: the refusal did not name the missing flag"
mountpoint -q "$mnt" && fail "loop: required writing left a mount"

echo "== --no-sandbox leaves the server unconfined"
sudo "$russet" mount "$loop" "$mnt" --read-write --no-sandbox
[[ $(findmnt -rn -o VFS-OPTIONS --mountpoint "$mnt") == ro,* ]] \
    || fail "loop: refusing writing did not fall back to a read-only mount"
pid=$(pgrep -n -f "russet mount $loop ")
sudo grep -q '^CapEff:\s*0*[1-9a-f]' "/proc/$pid/status" || fail "--no-sandbox dropped the capabilities"
if [[ -z ${RUSSET:-} ]]; then
    got=$(probe sudo)
    [[ $got == opened ]] || fail "--no-sandbox: the probe gave $got"
fi
sudo umount "$mnt"
wait_gone "$pid" 10 || fail "--no-sandbox: server still running after umount"
echo "the probe and the capabilities behave"
sudo losetup -d "$loop"
loop=""

echo "== a wrong passphrase"
img="$work/enc-new.img"
status=0
"$russet" mount "$img" "$mnt" --passphrase-fd 3 3<<<"not-the-passphrase" 2>"$work/wrong.err" || status=$?
[[ $status -eq 4 ]] || fail "wrong passphrase exited $status, not 4: $(cat "$work/wrong.err")"
mountpoint -q "$mnt" && fail "wrong passphrase left a mount"
pgrep -f "russet mount $img " >/dev/null && fail "wrong passphrase left a server running"

# The confined server cannot unmount; its unconfined parent, the keeper, does it for
# the server's SIGTERM, for its own, and for a server that died.
echo "== unmounting during a read"
img="$work/plain-ci.img"
slow_read='import sys, time
with open(sys.argv[1], "rb") as f:
    while f.read(65536):
        time.sleep(0.01)'
for how in fusermount signal keeper; do
    mount_image "$img" "$manifest"
    pid=$(server_pid "$img")
    keeper=$(pgrep -o -f "russet mount $img ")
    [[ $keeper != "$pid" ]] || fail "$how: no keeper process"
    python3 -c "$slow_read" "$mnt/sparse/8m-hole" &
    reader=$!
    sleep 0.3
    case $how in
        fusermount) fusermount3 -u -z "$mnt" ;;
        signal) kill -TERM "$pid" ;;
        keeper) kill -TERM "$keeper" ;;
    esac
    wait_gone "$reader" 20 || fail "$how: the reader hangs"
    wait "$reader" || fail "$how: the read failed"
    wait_gone "$pid" 20 || fail "$how: the server hangs"
    wait_gone "$keeper" 5 || fail "$how: the keeper outlives the server"
    mountpoint -q "$mnt" && fail "$how: still mounted"
    echo "$how: reader, server and keeper finished"
done

echo "== a server that dies leaves no mount behind"
mount_image "$img" "$manifest"
pid=$(server_pid "$img")
keeper=$(pgrep -o -f "russet mount $img ")
kill -KILL "$pid"
wait_gone "$keeper" 10 || fail "the keeper outlives a killed server"
mountpoint -q "$mnt" && fail "a killed server left its mount"
echo "the keeper removed the mount"

# FUSE never caches extended attributes, and ls -l lists each file's to show ACLs, so
# those requests are counted apart and only the others must stay at zero.
echo "== the second ls -l of bigdir is served from the kernel caches"
RUST_LOG=russet=info "$russet" mount "$img" "$mnt" --foreground 2>"$work/cache.log" &
pid=$!
until mountpoint -q "$mnt"; do sleep 0.1; done
served() {
    kill -USR1 "$pid"
    sleep 0.3
    grep -o '[0-9]* requests served' "$work/cache.log" | tail -1 | cut -d' ' -f1
}
xattr_served() {
    grep -o '[0-9]* for extended attributes' "$work/cache.log" | tail -1 | cut -d' ' -f1
}
ls -l "$mnt/bigdir" >/dev/null
first=$(served)
ls -l "$mnt/bigdir" >/dev/null
second=$(served)
echo "requests after the first ls -l: $first, after the second: $second" \
    "(and $(xattr_served) for extended attributes)"
# A cold listing with attributes reads each catalog node once, not once per entry.
grep -o 'caches: nodes: [^;]*' "$work/cache.log" | tail -1
misses=$(grep -o 'nodes: [0-9]* hits, [0-9]* misses' "$work/cache.log" | tail -1 | awk '{print $4}')
[[ -n $misses && $misses -lt 1000 ]] || fail "listing bigdir read ${misses:-?} nodes"
[[ $first -gt 0 && $first -eq $second ]] || fail "the second ls -l sent $((second - first)) requests"
unmount_and_wait "$pid"

echo "== the passphrase stays out of ps, the log and core dumps"
img="$work/enc-new.img"
manifest="$root/fixtures/out/enc-new.manifest.json"
pass=$(volume_field "$manifest" passphrase)
RUST_LOG=debug "$russet" mount "$img" "$mnt" --foreground --passphrase-fd 3 3<<<"$pass" 2>"$work/secret.log" &
pid=$!
until mountpoint -q "$mnt"; do sleep 0.1; done
cat "$mnt/marker.txt" >/dev/null
ps -eo args | grep -F -- "$pass" | grep -v grep && fail "the passphrase is in ps"
grep -F -- "$pass" "$work/secret.log" && fail "the passphrase is in the log"
# A process that is not dumpable has its /proc files owned by root and writes no core.
[[ $(stat -c %U "/proc/$pid/environ") == root ]] || fail "the server is dumpable"
unmount_and_wait "$pid"

if [[ $failures -gt 0 ]]; then
    echo "$failures failures"
    exit 1
fi
echo "all mount tests passed"
