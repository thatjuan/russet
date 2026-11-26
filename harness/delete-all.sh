#!/bin/bash
# delete-all.sh [<vm>...]: delete every entry of plain-ci with russet, a commit after each
# hundred, and check the result on Linux and in each VM (default russet-macos27, then
# russet-macos26). Run on spider with built russet, opfuzz, roundtrip and probe binaries.
#
# On Linux, `russet check` must find nothing, `russet verify` must match the model's empty
# manifest, and the volume's object counters must be zero. In each VM, under the lock,
# guest/check.sh runs fsck_apfs -n -W and walks the volume, whose manifest must match, and
# guest/fill.sh then has macOS fill the volume with 1 MiB files and checks it again.
# RUSSET_DELETE_LINUX_ONLY=1 stops after the Linux checks.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
bin=${RUSSET_BIN_DIR:-$root/target/debug}
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-delete-all.XXXXXX")
trap 'rm -rf "$work"' EXIT
source=$root/fixtures/out
name=delete-all
image=$work/$name.img

# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
gzip -dc "$source/plain-ci.img.gz" | cp --sparse=always /dev/stdin "$image"
cp "$image" "$work/before.img"
# Every entry but directories, then the directories, deepest first, with a commit after
# each hundred operations.
python3 - "$source/plain-ci.manifest.json" >"$work/ops.jsonl" <<'PY'
import json, sys
entries = json.load(open(sys.argv[1]))["entries"]
dirs = sorted((e["path"] for e in entries if e["type"] == "dir"),
              key=lambda p: (-p.count("/"), p))
ops = [{"op": "unlink", "path": e["path"]} for e in entries if e["type"] != "dir"]
ops += [{"op": "rmdir", "path": p} for p in dirs]
for i, op in enumerate(ops, 1):
    print(json.dumps(op))
    if i % 100 == 0:
        print(json.dumps({"op": "commit"}))
PY
"$bin/roundtrip" expect "$source/plain-ci.manifest.json" "$work/ops.jsonl" --step C >"$work/expected.json"
"$bin/opfuzz" apply "$image" "$work/ops.jsonl" >"$work/out"
[[ $(wc -l <"$work/out") -eq $(wc -l <"$work/ops.jsonl") ]]
! grep -q '^Err' "$work/out" || { grep -m5 '^Err' "$work/out" >&2; exit 1; }
echo "russet applied $(grep -vc commit "$work/ops.jsonl") deletes in $(grep -c commit "$work/ops.jsonl") commits and more"
"$bin/russet" check "$image"
"$bin/russet" verify "$image" --manifest "$work/expected.json"
# The volume's counters, from its census against the fixture.
"$bin/russet" census --json "$work/before.img" "$image" >"$work/census.json"
python3 - "$work/census.json" <<'PY'
import json, sys
changes = json.load(open(sys.argv[1]))["changes"]
volume = next(c for c in changes if c["record"] == "volume superblock")
fields = {f["name"]: (f["before"], f["after"]) for f in volume["fields"]}
for name in ["num_files", "num_directories", "num_symlinks", "num_other_fsobjects",
             "alloc_count", "total_blocks_freed"]:
    print(f"{name}: {fields.get(name, 'unchanged')}")
assert all(fields[n][1] == "0" for n in ["num_files", "num_directories", "num_symlinks",
                                         "num_other_fsobjects"]), fields
PY
"$bin/russet" census "$work/before.img" "$image" | grep -E '^ +(devices\[0\]\.free_count|free_queues)' || true
# The trees' shapes: the catalog is down to its root.
"$bin/probe" trees "$image" | python3 -c '
import json, sys
d = json.load(sys.stdin)
for t in ["catalog", "extentref", "omap"]:
    x = d[t]
    print("%s: height %d, %d records, %d nodes" % (t, x["height"], x["key_count"], x["node_count"]))'
rm "$work/before.img"
[[ ${RUSSET_DELETE_LINUX_ONLY:-0} != 1 ]] || exit 0

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$*" "$image" "$@"
for vm in "$@"; do
	"$here/vm.sh" revert "$vm"
	guest_image=$("$here/vm.sh" push "$vm" "$image")
	"$here/vm.sh" run "$vm" harness/check.sh "$guest_image" "$name" 0
	"$here/vm.sh" pull "$vm" "out/$name.manifest.json" "$work"
	python3 "$here/compare.py" "$work/expected.json" "$work/$name.manifest.json"
	"$here/vm.sh" run "$vm" harness/fill.sh "$guest_image" | tail -1
	"$here/vm.sh" stop "$vm"
	echo "$vm: fsck_apfs passed, the manifest matched and macOS filled the volume"
done
