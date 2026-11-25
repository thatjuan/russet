#!/bin/bash
# copy-tree.sh [<target>...]: `cp -r` of a tree of 10,000 files into a read-write mount of
# a copy of plain-ci, then the image checked by russet and on macOS. Run on spider:
#
#   cargo xtask spider -- harness/copy-tree.sh                 # host:main-mac and russet-macos26
#
# The tree is a sequence of russet_model operations: 100 directories of 100 files, one in
# fifty with data, and 100 symlinks. guest/apply-ops.py builds it in a scratch directory,
# `cp -r` copies it into the mount, and `russet unmount` commits. `roundtrip expect`
# gives the manifest the model expects of the image; `russet verify` compares the image
# with it, `russet check` checks it, and harness/roundtrip.sh runs fsck_apfs -n -W,
# mounts it and compares macOS's walk with the same manifest on each target. Results
# go to target/copy-tree/. Exits 1 if anything fails.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
# shellcheck source-path=SCRIPTDIR source=../tests/mount/write-retries.sh
source "$root/tests/mount/write-retries.sh"
[[ $# -gt 0 ]] || set -- host:main-mac russet-macos26
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q -p russet -p russet-roundtrip)
russet=$root/target/debug/russet
out=$root/target/copy-tree
# Never remove a tree through a mount left by an earlier run.
if mountpoint -q "$out/mnt" 2>/dev/null; then
    "$russet" unmount "$out/mnt" || fusermount3 -u -z "$out/mnt"
fi
rm -rf "$out"
trap 'mountpoint -q "$out/mnt" && { "$russet" unmount "$out/mnt" || fusermount3 -u -z "$out/mnt"; }; true' EXIT
mkdir -p "$out/src" "$out/mnt"
umask 022

python3 - "$out/ops.jsonl" <<'PY'
import json, sys
ops = [{"op": "mkdir", "path": "copy", "mode": 0o755}]
for d in range(100):
    ops.append({"op": "mkdir", "path": f"copy/d{d:02}", "mode": 0o755})
    for f in range(100):
        path = f"copy/d{d:02}/f{f:02}"
        ops.append({"op": "create", "path": path, "mode": 0o644})
        if f % 50 == 0:
            ops.append({"op": "write", "path": path, "offset": 0, "len": (d * 100 + f) * 37 % 6000 + 1, "seed": d * 100 + f})
    ops.append({"op": "symlink", "path": f"copy/d{d:02}/link", "target": "f00"})
with open(sys.argv[1], "w") as out:
    out.writelines(json.dumps(op) + "\n" for op in ops)
PY
python3 "$here/guest/apply-ops.py" "$out/src" "$out/ops.jsonl" | sort | uniq -c
gunzip -c "$root/fixtures/out/plain-ci.img.gz" | cp --sparse=always /dev/stdin "$out/copy-tree.img"
image=$out/copy-tree.img
mount_with_retry_log "$russet" "$image" "$out/mnt" "$out/mount.log"
start=$SECONDS
cp -r "$out/src/copy" "$out/mnt/copy"
"$russet" unmount "$out/mnt"
echo "cp -r and russet unmount took $((SECONDS - start)) s"
wait "$retry_mount_pid"
retries=$(write_room_retries "$out/mount.log") || {
    echo "missing write room retry count" >&2
    exit 1
}
echo "copy-tree: $retries write room retries"
[[ $retries == 0 ]]
rm -f "$image.russet-rollback"

"$root/target/debug/roundtrip" expect "$root/fixtures/out/plain-ci.manifest.json" "$out/ops.jsonl" >"$out/copy-tree.manifest.json"
status=0
"$russet" verify "$image" --manifest "$out/copy-tree.manifest.json" | tail -3 || status=1
"$russet" check "$image" | tail -1 || status=1
"$here/roundtrip.sh" "$image" "$out/copy-tree.manifest.json" "$@" || status=1
exit $status
