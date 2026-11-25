#!/bin/bash
# release-queue.sh [<target>]: an image left at the main free queue's bound by a
# read-write mount, released by macOS (issue 127). Default target host:main-mac, which
# runs macOS 27. Run on spider: cargo xtask spider -- harness/release-queue.sh
#
# A copy of plain-cs-100 is mounted read-write and filled with directories until the
# mount stops taking changes; `russet info` must then refuse a read-write mount. On the
# target, guest/roundtrip-guest.sh checks the image with fsck_apfs -n -W, mounts it
# read-write and creates and removes a few files, which makes macOS commit and release
# the queued blocks, and checks it again. Back here `russet check` must be clean and
# `russet info` must show the volume writable. Results go to target/release-queue/.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
vm=${1:-host:main-mac}
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q -p russet)
russet=$root/target/debug/russet
out=$root/target/release-queue
if mountpoint -q "$out/mnt" 2>/dev/null; then fusermount3 -u -z "$out/mnt"; fi
rm -rf "$out"
mkdir -p "$out/mnt"
image=$out/bound.img
gunzip -c "$root/fixtures/out/plain-cs-100.img.gz" | cp --sparse=always /dev/stdin "$image"

"$russet" mount "$image" "$out/mnt" --read-write=require 2>/dev/null
n=0
while mkdir "$out/mnt/d$n" 2>/dev/null; do n=$((n + 1)); done
"$russet" unmount "$out/mnt"
rm -f "$image.russet-rollback"
echo "the mount stopped after $n directories"
"$russet" info "$image" | grep 'writable:'
"$russet" info "$image" | grep -q 'writable: no (the main free queue' || { echo "not refused for the queue"; exit 1; }

# macOS's part: a few changes of its own, so that it commits.
python3 - "$out/ops.jsonl" <<'PY'
import json, sys
ops = [{"op": "mkdir", "path": "mac", "mode": 0o755}]
for i in range(20):
    ops += [{"op": "create", "path": f"mac/f{i}", "mode": 0o644},
            {"op": "write", "path": f"mac/f{i}", "offset": 0, "len": 4096, "seed": i},
            {"op": "fsync", "path": f"mac/f{i}"},
            {"op": "unlink", "path": f"mac/f{i}"}]
with open(sys.argv[1], "w") as f:
    f.writelines(json.dumps(op) + "\n" for op in ops)
PY
# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$vm" "$image"
"$here/vm.sh" revert "$vm"
status=0
guest_image=$("$here/vm.sh" push "$vm" "$image")
guest_ops=$("$here/vm.sh" push "$vm" "$out/ops.jsonl")
"$here/vm.sh" run "$vm" harness/roundtrip-guest.sh "$guest_image" bound 0 "$guest_ops" || status=1
for suffix in fsck1.txt fsck2.txt ops-results.txt; do
    "$here/vm.sh" pull "$vm" "out/bound.$suffix" "$out" || true
done
"$here/vm.sh" pull "$vm" "$guest_image" "$out" || status=1
"$here/vm.sh" stop "$vm"
grep -h "appears to be OK\|error\|warning" "$out"/bound.fsck*.txt || true
[[ $status -eq 0 ]] || { echo "the macOS side failed"; exit 1; }

released=$out/$(basename "$guest_image")
"$russet" check "$released" | tail -1
"$russet" info "$released" | grep 'writable:'
"$russet" info "$released" | grep -q 'writable: yes' || { echo "still not writable after macOS"; exit 1; }
echo "macOS released the queue; the volume is writable again"
