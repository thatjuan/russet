#!/bin/bash
# differential.sh [<vm>...]: the same seeded operations applied by russet and by macOS to two
# copies of one image, in each VM (default russet-macos27, then russet-macos26), for the
# step D gate (#87). Run on spider with built russet, opfuzz and roundtrip binaries
# (RUSSET_BIN_DIR, default target/release).
#
# `roundtrip ops --accepted` draws RUSSET_DIFF_OPS operations (default 60) from
# RUSSET_DIFF_SEED under RUSSET_DIFF_STEP's rules (default D; Overwrite for data changes),
# keeping those the model accepts, on RUSSET_DIFF_TEMPLATE (default plain-cs-100), with
# set-id bits taken out of new objects' modes, which macOS drops on creation. russet
# applies them to one copy, every one must succeed, and `russet check` must find nothing.
# In the VM macOS walks that copy, applies the same operations to the other with
# apply-ops.py, every one succeeding, and walks it. The two walks must agree in every
# entry's path, type, mode (but a symlink's), size, content, links, attributes and
# symlink target, and a device's numbers; inode numbers and times differ by nature.
#
# Then the compressed files the decision keeps: on copies of the compressed fixture, russet
# and macOS each open ditto/text-200k and ditto/sub/text-64k for writing and truncate
# them to their sizes. Both must read the same bytes as before; russet's stay compressed
# and macOS's are rewritten, as the census found (docs/format/census/compressed-open-lzvn.md).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
bin=${RUSSET_BIN_DIR:-$root/target/release}
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
template=${RUSSET_DIFF_TEMPLATE:-plain-cs-100}
seed=${RUSSET_DIFF_SEED:-$(date +%s)}
step=${RUSSET_DIFF_STEP:-D}
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-differential.XXXXXX")
mnt=$work/mnt
mkdir "$mnt"
active=
cleanup() {
	if mountpoint -q "$mnt"; then fusermount3 -uz "$mnt"; fi
	if [[ -n $active ]]; then "$here/vm.sh" stop "$active"; fi
	rm -rf "$work"
}
trap cleanup EXIT
source=$root/fixtures/out

"$bin/roundtrip" ops "$source/$template.manifest.json" "$seed" --count "${RUSSET_DIFF_OPS:-60}" \
	--step "$step" --accepted | grep -v '"\.fseventsd' >"$work/generated.jsonl" || true
# macOS's open(2) and mkdir(2) drop the set-user-ID and set-group-ID bits of a new file's
# mode, even for root, where Linux and russet keep them: both sides create without them.
python3 - "$work/generated.jsonl" >"$work/ops.jsonl" <<'PY'
import json, sys
for line in open(sys.argv[1]):
    op = json.loads(line)
    if op["op"] in ("create", "mkdir"):
        op["mode"] &= ~0o6000
    print(json.dumps(op, separators=(",", ":")))
PY
echo "seed $seed: $(wc -l <"$work/ops.jsonl") operations under $step's rules on $template"
# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
gzip -dc "$source/$template.img.gz" | cp --sparse=always /dev/stdin "$work/russet.img"
cp --sparse=always "$work/russet.img" "$work/macos.img"
"$bin/opfuzz" apply --step "$step" "$work/russet.img" "$work/ops.jsonl" >"$work/applied"
! grep -v '^Ok' "$work/applied" || { echo "russet refused an operation the model accepts" >&2; exit 1; }
"$bin/russet" check "$work/russet.img"

# The compressed part, russet's side.
gzip -dc "$source/compressed.img.gz" | cp --sparse=always /dev/stdin "$work/compressed-russet.img"
cp --sparse=always "$work/compressed-russet.img" "$work/compressed-macos.img"
"$bin/russet" mount "$work/compressed-russet.img" "$mnt" --read-write=require 2>/dev/null
python3 - "$mnt" "$work/keep-russet" "$work/keep-macos" <<'PY'
import hashlib, os, sys
root, russet, macos = sys.argv[1:]
lines = {}
for path in ["ditto/text-200k", "ditto/sub/text-64k"]:
    full = os.path.join(root, path)
    data = open(full, "rb").read()
    fd = os.open(full, os.O_WRONLY)
    os.ftruncate(fd, len(data))
    os.close(fd)
    assert open(full, "rb").read() == data, path
    lines[path] = hashlib.sha256(data).hexdigest()
open(russet, "w").write("".join(f"{p} {s} 1\n" for p, s in lines.items()))
open(macos, "w").write("".join(f"{p} {s} 0\n" for p, s in lines.items()))
PY
"$bin/russet" unmount "$mnt"
"$bin/russet" check "$work/compressed-russet.img"

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
harness_lock_for "$*" "$work/russet.img" "$@"
for vm in "$@"; do
	"$here/vm.sh" revert "$vm"
	active=$vm
	a=$("$here/vm.sh" push "$vm" "$work/russet.img")
	b=$("$here/vm.sh" push "$vm" "$work/macos.img")
	ops=$("$here/vm.sh" push "$vm" "$work/ops.jsonl")
	: >"$work/none.jsonl"
	none=$("$here/vm.sh" push "$vm" "$work/none.jsonl")
	# Both walks run as root, as the round trip's do: step D's chmod and chown can leave
	# entries the guest's user may not read.
	"$here/vm.sh" run "$vm" harness/roundtrip-guest.sh "$a" diff-russet 0 "$none"
	"$here/vm.sh" run "$vm" harness/roundtrip-guest.sh "$b" diff-macos 0 "$ops"
	mkdir -p "$work/$vm"
	for f in diff-russet.manifest1.json diff-macos.manifest2.json diff-macos.ops-results.txt; do
		"$here/vm.sh" pull "$vm" "out/$f" "$work/$vm"
	done
	# apply-ops.py skips a remount, which changes nothing on disk.
	if paste -d '\t' "$work/$vm/diff-macos.ops-results.txt" "$work/ops.jsonl" | grep -vE '^(ok|skipped)\s' >&2; then
		echo "$vm: macOS refused an operation russet applied" >&2
		exit 1
	fi
	python3 - "$work/$vm/diff-russet.manifest1.json" "$work/$vm/diff-macos.manifest2.json" <<'PY'
import json, sys
keys = ["type", "mode", "size", "sha256", "nlink", "flags", "symlink_target", "decmpfs_type", "xattrs", "rdev"]
def entries(path):
    out = {}
    for e in json.load(open(path))["entries"]:
        if e["path"].startswith(".fseventsd"):
            continue
        entry = {k: e.get(k) for k in keys}
        # Neither system uses a symlink's mode. russet gives its symlinks 0755; macOS
        # gives them 0777 less the umask, which is 0 in the guest.
        if entry["type"] == "symlink":
            entry.pop("mode")
        out[e["path"]] = entry
    return out
russet, macos = entries(sys.argv[1]), entries(sys.argv[2])
bad = [p for p in sorted(set(russet) | set(macos)) if russet.get(p) != macos.get(p)]
for p in bad[:20]:
    print(f"{p}: russet {russet.get(p)}, macOS {macos.get(p)}")
print(f"differential: {len(russet)} entries, {len(bad)} differ")
sys.exit(1 if bad else 0)
PY
	a=$("$here/vm.sh" push "$vm" "$work/compressed-russet.img")
	b=$("$here/vm.sh" push "$vm" "$work/compressed-macos.img")
	k=$("$here/vm.sh" push "$vm" "$work/keep-russet")
	"$here/vm.sh" run "$vm" harness/compressed-check.sh "$a" "$k"
	k=$("$here/vm.sh" push "$vm" "$work/keep-macos")
	"$here/vm.sh" run "$vm" harness/compressed-check.sh "$b" "$k" keep
	"$here/vm.sh" stop "$vm"
	active=
	echo "$vm: both walks agree, and the kept compressed files read alike, russet's compressed and macOS's rewritten"
done
