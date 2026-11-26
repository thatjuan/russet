#!/bin/bash
# large-images.sh [<target>...]: the stage 1 gate's large images (#75), written by russet
# and checked by russet and macOS. Run on spider:
#
#   harness/large-images.sh                      # checked on russet-macos27 and russet-macos26
#
# macOS 27 in russet-macos27 formats two blank sparse containers, as the scale experiment
# of #51 did (guest/large-blank.sh): large-8g of 8 GiB and large-1t of 1 TiB, whose 66
# chunk-info blocks of 126 chunks of 128 MiB each are listed directly in the space manager.
# Their images come back sparse with the walk of each blank volume. `opfuzz apply` then
# writes, through russet's writer, with a commit every 2,000 operations:
#   large-8g  400,000 files in 400 directories, one in fifty with up to 6,000 bytes, and
#             four files of 300 MiB, each crossing 128 MiB chunk boundaries;
#   large-1t  20 files of 1 GiB, 20 GiB in all, past the first chunk-info block's
#             15.75 GiB into the second, and 1,000 small files.
# `roundtrip expect` gives the manifest the model expects. `russet verify` compares each
# image with it and `russet check` checks it. harness/roundtrip.sh then runs fsck_apfs -n
# -W, mounts the volume and compares macOS's walk with the same manifest on each target.
# Results go to target/large-images/. Exits 1 if anything fails. A trial on 2026-11-26 took
# 19 minutes; the writer applied large-8g in 130 s and large-1t in 156 s, and large-1t's
# data reached the second chunk-info block.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
PATH=$PATH:$HOME/.cargo/bin
(cd "$root" && cargo build -q --release -p russet -p russet-opfuzz -p russet-roundtrip)
bin=$root/target/release
out=$root/target/large-images
maker=russet-macos27
rm -rf "$out"
mkdir -p "$out"

# shellcheck source-path=SCRIPTDIR source=lock.sh
source "$here/lock.sh"
locks=$(printf '%s\n' "$maker" "$@" | sort -u | tr '\n' ' ')
harness_lock_for "$locks" "$0" "$@"

"$here/vm.sh" revert "$maker"
for spec in large-8g:8g large-1t:1t; do
	name=${spec%%:*}
	"$here/vm.sh" run "$maker" /bin/bash harness/large-blank.sh "$name" "${spec#*:}"
	"$here/vm.sh" pull "$maker" "images/$name.img" "$out"
	"$here/vm.sh" pull "$maker" "out/$name.manifest.json" "$out"
	"$here/vm.sh" pull "$maker" "out/$name.fsck.txt" "$out"
done
"$here/vm.sh" stop "$maker"

python3 - "$out" <<'PY'
import json, os, sys
out = sys.argv[1]
def write(name, ops):
    with open(os.path.join(out, f"{name}.ops.jsonl"), "w") as f:
        n = 0
        for op in ops:
            f.write(json.dumps(op) + "\n")
            n += 1
            if n % 2000 == 0:
                f.write('{"op":"commit"}\n')
        f.write('{"op":"commit"}\n')

def small(top, dirs, files):
    yield {"op": "mkdir", "path": top, "mode": 0o755}
    for d in range(dirs):
        yield {"op": "mkdir", "path": f"{top}/d{d:03}", "mode": 0o755}
        for f in range(files):
            path = f"{top}/d{d:03}/f{f:04}"
            yield {"op": "create", "path": path, "mode": 0o644}
            if f % 50 == 0:
                n = d * files + f
                yield {"op": "write", "path": path, "offset": 0, "len": n * 37 % 6000 + 1, "seed": n}

def big(top, count, size, piece, seed):
    yield {"op": "mkdir", "path": top, "mode": 0o755}
    for i in range(count):
        path = f"{top}/b{i:02}"
        yield {"op": "create", "path": path, "mode": 0o644}
        for at in range(0, size, piece):
            yield {"op": "write", "path": path, "offset": at, "len": piece, "seed": seed + i * 1000 + at // piece}
        yield {"op": "commit"}

write("large-8g", [*small("many", 400, 1000), *big("big", 4, 300 << 20, 100 << 20, 1 << 40)])
write("large-1t", [*big("big", 20, 1 << 30, 256 << 20, 1 << 41), *small("many", 10, 100)])
PY

status=0
for name in large-8g large-1t; do
	image=$out/$name.img
	start=$SECONDS
	"$bin/opfuzz" apply "$image" "$out/$name.ops.jsonl" >"$out/$name.applied.txt"
	echo "$name: russet applied $(wc -l <"$out/$name.ops.jsonl") operations in $((SECONDS - start)) s"
	if grep -qv '^Ok(())' "$out/$name.applied.txt"; then
		echo "$name: the writer refused operations:" >&2
		grep -v '^Ok(())' "$out/$name.applied.txt" | head >&2
		status=1
		continue
	fi
	rm -f "$image.russet-rollback"
	"$bin/roundtrip" expect "$out/$name.manifest.json" "$out/$name.ops.jsonl" >"$out/$name.expected.json"
	"$bin/russet" verify "$image" --manifest "$out/$name.expected.json" | tail -3 || status=1
	"$bin/russet" check "$image" | tail -1 || status=1
	"$here/roundtrip.sh" "$image" "$out/$name.expected.json" "$@" || status=1
done
exit $status
