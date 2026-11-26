#!/bin/bash
# large-delete-roundtrip.sh [<target>...]: #161's 2 GiB fragmented delete, made by russet
# in one commit and checked by russet and macOS (#167, #177). Run on spider:
#
#   harness/large-delete-roundtrip.sh                # russet-macos27, then russet-macos26
#
# The image is the base of harness/experiments/large-delete's fragmented layout, which
# macOS made: a 4.5 GiB volume whose /big is 2 GiB in about 60,700 scattered extents,
# taken from RUSSET_LARGE_DELETE_BASE (default the base.img.gz a LARGE_DELETE_KEEP=1 run
# of that experiment leaves under target/experiments/large-delete/<vm>/fragmented/).
# `opfuzz apply` unlinks /big through russet's writer, `russet check` checks the result, and
# probe prints the commits it made, its checkpoint's map blocks and the main queue's shape.
# Then on each target, under its harness lock: guest/roundtrip-guest.sh runs fsck_apfs -n
# -W, a read-only mount and walk, a read-write mount with creates and deletes that make
# macOS commit and release the queue, and fsck_apfs again; then `russet check`, built for
# macOS and taken from target/darwin/, checks what macOS left. Results go to
# target/large-delete-roundtrip/. Exits 1 if anything fails.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q --release -p russet -p russet-opfuzz -p russet-probe)
bin=$root/target/release
out=$root/target/large-delete-roundtrip
base=${RUSSET_LARGE_DELETE_BASE:-$(ls "$root"/target/experiments/large-delete/*/fragmented/base.img.gz | head -1)}
[[ -x $root/target/darwin/russet ]] || { echo "no target/darwin/russet" >&2; exit 1; }
rm -rf "$out"
mkdir -p "$out"
image=$out/frag.img
gzip -dc "$base" | cp --sparse=always /dev/stdin "$image"

shape() {
	"$bin/probe" checkpoints "$1" | python3 -c "$(
		cat <<'PY'
import json, sys
v = json.load(sys.stdin)
c = max((c for c in v["checkpoints"] if c["complete"]), key=lambda c: c["xid"])
print("xid %d: %d map blocks, %d ephemeral objects" % (c["xid"], len(c["map_blocks"]), len(c["mappings"])))
PY
	)"
	"$bin/probe" spaceman "$1" | python3 -c "$(
		cat <<'PY'
import json, sys
q = next(q for q in json.load(sys.stdin)["queues"] if q["name"] == "main")
nodes = q.get("nodes") or []
leaves = [n["nkeys"] for n in nodes if n["level"] == 0]
print("main queue: %d of %d nodes, %d blocks; %d leaves of %d to %d keys"
      % (len(nodes), q["node_limit"], q["count"], len(leaves), min(leaves or [0]), max(leaves or [0])))
PY
	)"
}
echo "before: $(shape "$image" | tr '\n' ' ')"
echo '{"op":"unlink","path":"big"}' >"$out/delete.jsonl"
"$bin/opfuzz" apply "$image" "$out/delete.jsonl" | tee "$out/apply.txt"
grep -q '^Ok' "$out/apply.txt" || { echo "russet refused the delete" >&2; exit 1; }
rm -f "$image.russet-rollback"
"$bin/russet" check "$image" | tail -1
"$bin/russet" check "$image" >/dev/null
echo "after: $(shape "$image" | tr '\n' ' ')"

# macOS's part: enough changes of its own that it commits and releases the queue.
python3 - "$out/ops.jsonl" <<'PY'
import json, sys
ops = [{"op": "mkdir", "path": "mac", "mode": 0o755}]
for i in range(40):
    ops += [{"op": "create", "path": f"mac/f{i}", "mode": 0o644},
            {"op": "write", "path": f"mac/f{i}", "offset": 0, "len": 4096, "seed": i},
            {"op": "fsync", "path": f"mac/f{i}"},
            {"op": "unlink", "path": f"mac/f{i}"}]
with open(sys.argv[1], "w") as f:
    f.writelines(json.dumps(op) + "\n" for op in ops)
PY

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$*" "$0" "$@"
status=0
for vm in "$@"; do
	dir=$out/$vm
	mkdir -p "$dir"
	"$here/vm.sh" revert "$vm"
	guest_image=$("$here/vm.sh" push "$vm" "$image")
	guest_ops=$("$here/vm.sh" push "$vm" "$out/ops.jsonl")
	guest_russet=$("$here/vm.sh" push "$vm" "$root/target/darwin/russet")
	ok=yes
	"$here/vm.sh" run "$vm" harness/roundtrip-guest.sh "$guest_image" frag 0 "$guest_ops" || ok=no
	for suffix in fsck1.txt fsck2.txt ops-results.txt manifest1.json; do
		"$here/vm.sh" pull "$vm" "out/frag.$suffix" "$dir" || true
	done
	"$here/vm.sh" run "$vm" "$guest_russet" check "$guest_image" >"$dir/check-after-macos.txt" 2>&1 || ok=no
	"$here/vm.sh" stop "$vm"
	grep -q '"big"' "$dir/frag.manifest1.json" 2>/dev/null && { echo "$vm: macOS still lists big"; ok=no; }
	echo "$vm: fsck before macOS: $(grep -c 'appears to be OK' "$dir/frag.fsck1.txt" 2>/dev/null || echo 0) OK lines; after: $(grep -c 'appears to be OK' "$dir/frag.fsck2.txt" 2>/dev/null || echo 0); russet check after macOS: $(tail -1 "$dir/check-after-macos.txt")"
	[[ $ok == yes ]] || { echo "$vm: failed" >&2; status=1; }
done
exit $status
