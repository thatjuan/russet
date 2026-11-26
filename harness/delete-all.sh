#!/bin/bash
# delete-all.sh [<vm>...]: two large deletes on plain-ci with russet, a commit after each
# hundred, checked on Linux and in each VM (default russet-macos27, then russet-macos26).
# Run on spider with built russet, opfuzz, roundtrip and probe binaries.
#
#   delete-bigdir  every file of bigdir/, 5,000 of the fixture's 5,109 entries: whole leaves
#                  and index nodes of the catalog empty while the rest of it stays
#   delete-all     every entry, directories last and deepest first: the catalog is left
#                  with its root alone
#
# On Linux, `russet check` must find nothing and `russet verify` must match the model's
# manifest, and the blocks the volume gave up must all be free or on the main queue; after
# delete-all, the volume's object counters must be zero. Each case prints
# the counters and the trees' shapes. In each VM, under the lock, guest/check.sh runs
# fsck_apfs -n -W on each image and walks it, and the walk must match the model; then
# guest/fill.sh has macOS fill the emptied volume with 1 MiB files and checks it again.
# RUSSET_DELETE_LINUX_ONLY=1 stops after the Linux checks.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
bin=${RUSSET_BIN_DIR:-$root/target/debug}
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-delete-all.XXXXXX")
trap 'rm -rf "$work"' EXIT
source=$root/fixtures/out

# shape <image>: each tree's height and counts.
shape() {
	"$bin/probe" trees "$1" | python3 -c '
import json, sys
d = json.load(sys.stdin)
for t in ["catalog", "extentref", "omap"]:
    x = d[t]
    levels = {}
    for n in x["nodes"]:
        levels[n["level"]] = levels.get(n["level"], 0) + 1
    per = ", ".join("%d at level %d" % (levels[k], k) for k in sorted(levels, reverse=True))
    print("  %s: height %d, %d records, %d nodes: %s" % (t, x["height"], x["key_count"], x["node_count"], per))'
}

# run_case <name> <all|bigdir>: apply the case's deletes to a copy of plain-ci and check it.
run_case() {
	local name=$1 which=$2 image="$work/$1.img"
	# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
	gzip -dc "$source/plain-ci.img.gz" | cp --sparse=always /dev/stdin "$image"
	python3 - "$source/plain-ci.manifest.json" "$which" >"$work/$name.jsonl" <<'PY'
import json, sys
entries, which = json.load(open(sys.argv[1]))["entries"], sys.argv[2]
if which == "bigdir":
    ops = [{"op": "unlink", "path": e["path"]} for e in entries
           if e["path"].startswith("bigdir/")]
else:
    dirs = sorted((e["path"] for e in entries if e["type"] == "dir"),
                  key=lambda p: (-p.count("/"), p))
    ops = [{"op": "unlink", "path": e["path"]} for e in entries if e["type"] != "dir"]
    ops += [{"op": "rmdir", "path": p} for p in dirs]
for i, op in enumerate(ops, 1):
    print(json.dumps(op))
    if i % 100 == 0:
        print(json.dumps({"op": "commit"}))
PY
	"$bin/roundtrip" expect "$source/plain-ci.manifest.json" "$work/$name.jsonl" --step C >"$work/$name.json"
	"$bin/opfuzz" apply "$image" "$work/$name.jsonl" >"$work/out"
	[[ $(wc -l <"$work/out") -eq $(wc -l <"$work/$name.jsonl") ]]
	! grep -q '^Err' "$work/out" || { grep -m5 '^Err' "$work/out" >&2; exit 1; }
	echo "$name: $(grep -vc commit "$work/$name.jsonl") deletes, $(grep -c commit "$work/$name.jsonl") commits between them"
	"$bin/russet" check "$image"
	"$bin/russet" verify "$image" --manifest "$work/$name.json"
	gzip -dc "$source/plain-ci.img.gz" | cp --sparse=always /dev/stdin "$work/before.img"
	"$bin/russet" census --json "$work/before.img" "$image" | python3 -c '
import json, sys
changes = json.load(sys.stdin)["changes"]
volume = next(c for c in changes if c["record"] == "volume superblock")
fields = {f["name"]: (f["before"], f["after"]) for f in volume["fields"]}
counts = ["num_files", "num_directories", "num_symlinks", "num_other_fsobjects"]
for name in counts + ["alloc_count", "total_blocks_freed"]:
    print("  %s: %s" % (name, " -> ".join(fields.get(name, ("unchanged",)))))
assert sys.argv[1] != "all" or all(fields[n][1] == "0" for n in counts), fields
# Every block the volume gave up is free or waits on the main queue.
space = next(c for c in changes if c["record"] == "space manager")
space = {f["name"]: (int(f["before"]), int(f["after"])) for f in space["fields"]
         if f["name"] in ("devices[0].free_count", "free_queues[1].count")}
free, queued = space["devices[0].free_count"], space["free_queues[1].count"]
released = int(fields["alloc_count"][0]) - int(fields["alloc_count"][1])
print("  free blocks: %d -> %d; main queue: %d -> %d blocks" % (free + queued))
assert free[1] + queued[1] - free[0] - queued[0] == released, space' "$which"
	rm "$work/before.img"
	echo "  before:"
	gzip -dc "$source/plain-ci.img.gz" | cp --sparse=always /dev/stdin "$work/before.img"
	shape "$work/before.img"
	rm "$work/before.img"
	echo "  after:"
	shape "$image"
}

run_case delete-bigdir bigdir
run_case delete-all all
[[ ${RUSSET_DELETE_LINUX_ONLY:-0} != 1 ]] || exit 0

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$*" "$work/delete-all.img" "$@"
for vm in "$@"; do
	"$here/vm.sh" revert "$vm"
	mkdir -p "$work/$vm"
	for name in delete-bigdir delete-all; do
		guest_image=$("$here/vm.sh" push "$vm" "$work/$name.img")
		"$here/vm.sh" run "$vm" harness/check.sh "$guest_image" "$name" 0
		"$here/vm.sh" pull "$vm" "out/$name.manifest.json" "$work/$vm"
		python3 "$here/compare.py" "$work/$name.json" "$work/$vm/$name.manifest.json"
	done
	"$here/vm.sh" run "$vm" harness/fill.sh "$guest_image" | tail -1
	"$here/vm.sh" stop "$vm"
	echo "$vm: fsck_apfs passed and the walks matched on both, and macOS filled the emptied volume"
done
