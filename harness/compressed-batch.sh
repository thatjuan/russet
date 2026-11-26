#!/bin/bash
# compressed-batch.sh [<vm>...]: change the compressed fixture's files through a read-write
# russet mount, then check them in each VM (default russet-macos27, then russet-macos26),
# for #86. Run on spider with a built russet (RUSSET_BIN_DIR, default target/debug).
#
# Through the mount, the 3 KiB and 200 KiB files of aa-zlib, aa-lzvn, aa-lzfse, aa-lzbitmap
# and aa-copy, each codec inline and in a resource fork, and aa-lzvn/text-5m, decoded in
# several chunks, get one byte appended, except aa-copy/random-200k, which is cut to 4,097
# bytes: each is rewritten as an ordinary file. The other 5 MiB files stay as they are,
# since rewriting them all would take the 100 MiB fixture below the free-space floor.
# ditto/text-200k is opened for writing and closed, and ditto/sub/text-64k gets an empty
# write and a truncate to its own size: these stay compressed too. The script checks every
# file's new content through the mount before and after `russet unmount`, and `russet
# check` must find nothing. In each VM, under the lock, guest/compressed-check.sh runs
# fsck_apfs -n -W and compares every listed file's bytes and compression flag.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
russet=${RUSSET_BIN_DIR:-$root/target/debug}/russet
[[ $# -gt 0 ]] || set -- russet-macos27 russet-macos26
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-compressed.XXXXXX")
mnt=$work/mnt
mkdir "$mnt"
image=$work/compressed.img
active=
cleanup() {
	if mountpoint -q "$mnt"; then fusermount3 -uz "$mnt"; fi
	if [[ -n $active ]]; then "$here/vm.sh" stop "$active"; fi
	rm -rf "$work"
}
trap cleanup EXIT

# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
gzip -dc "$root/fixtures/out/compressed.img.gz" | cp --sparse=always /dev/stdin "$image"
"$russet" mount "$image" "$mnt" --read-write=require
python3 - "$mnt" "$root/fixtures/out/compressed.manifest.json" "$work/expected" <<'PY'
import hashlib, json, os, sys
root, manifest, out = sys.argv[1:]
entries = json.load(open(manifest))["entries"]
compressed = [e["path"] for e in entries if e["decmpfs_type"] is not None]
expected = {}
for path in compressed:
    full = os.path.join(root, path)
    data = open(full, "rb").read()
    if path == "aa-copy/random-200k":
        os.truncate(full, 4097)
        expected[path] = (data[:4097], 0)
    elif path.endswith("-5m") and path != "aa-lzvn/text-5m":
        expected[path] = (data, 1)
    elif path.startswith("aa-"):
        with open(full, "ab") as f:
            f.write(b"!")
        expected[path] = (data + b"!", 0)
    elif path == "ditto/text-200k":
        os.close(os.open(full, os.O_WRONLY))
        expected[path] = (data, 1)
    elif path == "ditto/sub/text-64k":
        fd = os.open(full, os.O_WRONLY)
        os.write(fd, b"")
        os.ftruncate(fd, len(data))
        os.close(fd)
        expected[path] = (data, 1)
for path, (data, _) in expected.items():
    assert open(os.path.join(root, path), "rb").read() == data, path
with open(out, "w") as f:
    for path, (data, flag) in sorted(expected.items()):
        f.write(f"{path} {hashlib.sha256(data).hexdigest()} {flag}\n")
print(f"{len(expected)} compressed files changed or kept through the mount")
PY
"$russet" unmount "$mnt"
"$russet" check "$image"
"$russet" mount "$image" "$mnt"
python3 - "$mnt" "$work/expected" <<'PY'
import hashlib, sys
root, expected = sys.argv[1:]
for line in open(expected):
    path, sha, _ = line.split()
    assert hashlib.sha256(open(f"{root}/{path}", "rb").read()).hexdigest() == sha, path
PY
fusermount3 -u "$mnt"
echo "russet read every file back after the commit"

for vm in "$@"; do
	"$here/vm.sh" revert "$vm"
	active=$vm
	guest_image=$("$here/vm.sh" push "$vm" "$image")
	guest_expected=$("$here/vm.sh" push "$vm" "$work/expected")
	"$here/vm.sh" run "$vm" harness/compressed-check.sh "$guest_image" "$guest_expected"
	"$here/vm.sh" stop "$vm"
	active=
	echo "$vm: fsck_apfs passed and macOS read every file as expected"
done
