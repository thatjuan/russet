#!/bin/bash
# delete-session.sh [<fixture>...]: byte-level checks of delete sessions through the
# read-write mount, for the step C gate (#82). Run on spider (it uses sudo, since the
# fixtures' .fseventsd belongs to root) with built russet and roundtrip binaries
# (RUSSET_BIN_DIR, default target/release). Default fixtures: plain-ci and enc-new-100,
# which has FSEvents logs.
#
# For each fixture, on a copy of it:
# 1. A read-write mount that changes nothing must leave the image byte for byte as it
#    was.
# 2. A delete session: unlink pre-existing files (data, a clone, a streamed attribute, a
#    sparse file, a hard link's name, the FIFO), then twelve cycles of writing 4 MiB,
#    fsync, unlinking it and fsync again, so that step C releases the session's freed
#    blocks from F+2 and the next cycle can reuse them. Afterwards `russet check` must
#    find nothing; every file of .fseventsd must hash as before, read through a
#    read-only mount; and modified_by[0] must name russet. It prints how many blocks the
#    cycles wrote against how many distinct blocks changed, which is smaller once blocks
#    are reused, and how many blocks of the main queue at mount changed, which russet
#    released and reused.
# 3. `russet rollback` must then give back the original image byte for byte.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
bin=$(realpath "${RUSSET_BIN_DIR:-$root/target/release}")
[[ $# -gt 0 ]] || set -- plain-ci enc-new-100
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-delete-session.XXXXXX")
mnt=$work/mnt
mkdir "$mnt"
cleanup() {
	if mountpoint -q "$mnt"; then sudo fusermount3 -u -z "$mnt" 2>/dev/null || true; fi
	sudo rm -rf "$work"
}
trap cleanup EXIT
status=0
fail() {
	echo "FAIL: $*"
	status=1
}

# mount_rw / mount_ro <image>: as root, unlocked when the fixture has a passphrase.
mount_rw() { sudo "$bin/russet" mount --read-write=require "${secret[@]+"${secret[@]}"}" "$1" "$mnt"; }
mount_ro() { sudo "$bin/russet" mount "${secret[@]+"${secret[@]}"}" "$1" "$mnt"; }
fsevents() {
	mount_ro "$1"
	sudo sh -c 'if [ -d "$1/.fseventsd" ]; then cd "$1/.fseventsd" && sha256sum -- *; fi' _ "$mnt"
	sudo fusermount3 -u "$mnt"
}

for fixture in "$@"; do
	orig=$work/$fixture.orig.img
	image=$work/$fixture.img
	# shellcheck disable=SC2216 # cp reads the stream from /dev/stdin.
	gzip -dc "$root/fixtures/out/$fixture.img.gz" | cp --sparse=always /dev/stdin "$orig"
	cp --sparse=always "$orig" "$image"
	passphrase=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["volume"]["passphrase"] or "")' \
		"$root/fixtures/out/$fixture.manifest.json")
	secret=()
	if [[ -n $passphrase ]]; then
		printf '%s\n' "$passphrase" >"$work/passphrase"
		secret=(--passphrase-file "$work/passphrase")
	fi

	# 1. A mount that changes nothing.
	mount_rw "$image"
	sudo "$bin/russet" unmount "$mnt"
	cmp -s "$orig" "$image" || fail "$fixture: a read-write mount without changes altered the image"
	sudo rm -f "$image.russet-rollback"
	echo "$fixture: a mount without changes left the image byte for byte as it was"

	# 2. A delete session.
	fsevents "$image" >"$work/fsevents-before"
	"$bin/roundtrip" queue --entries "$image" | tail -n +2 >"$work/queue-at-mount"
	mount_rw "$image"
	sudo python3 - "$mnt" <<'PY'
import os, sys
root = sys.argv[1]
def synced(path):
    with open(path, "wb") as f:
        f.write(b"commit\n")
        os.fsync(f.fileno())
for path in ["files/size-4097", "clones/original", "xattrs/big", "sparse/8m-hole",
             "links/a/file", "special/fifo"]:
    os.unlink(os.path.join(root, path))
synced(os.path.join(root, "marker"))
for i in range(12):
    path = os.path.join(root, f"cycle-{i}")
    with open(path, "wb") as f:
        f.write(os.urandom(4 << 20))
        os.fsync(f.fileno())
    os.unlink(path)
    synced(os.path.join(root, "marker"))
PY
	sudo "$bin/russet" unmount "$mnt"
	"$bin/russet" check "${secret[@]+"${secret[@]}"}" "$image" || fail "$fixture: russet check after the delete session"
	fsevents "$image" >"$work/fsevents-after"
	if ! cmp -s "$work/fsevents-before" "$work/fsevents-after"; then
		fail "$fixture: .fseventsd changed"
		diff "$work/fsevents-before" "$work/fsevents-after" || true
	fi
	echo "$fixture: .fseventsd kept, $(wc -l <"$work/fsevents-after") files hashed"
	"$bin/russet" census --json "${secret[@]+"${secret[@]}"}" "$orig" "$image" | python3 -c '
import json, sys
changes = json.load(sys.stdin)["changes"]
volume = next(c for c in changes if c["record"] == "volume superblock")
fields = {f["name"]: f["after"] for f in volume["fields"]}
stamp = fields.get("modified_by[0].id", "")
print("%s: modified_by[0] is %s" % (sys.argv[1], stamp))
sys.exit(0 if stamp.startswith("\"russet (") else 1)' "$fixture" || fail "$fixture: no russet stamp"
	python3 - "$orig" "$image" "$work/queue-at-mount" "$fixture" <<'PY'
import sys
orig, image, queue, fixture = sys.argv[1:]
queued = set()
for line in open(queue):
    xid, paddr, length = map(int, line.split())
    queued.update(range(paddr, paddr + length))
changed = set()
with open(orig, "rb") as a, open(image, "rb") as b:
    block = 0
    while True:
        x, y = a.read(4096), b.read(4096)
        if not x and not y:
            break
        if x != y:
            changed.add(block)
        block += 1
written = 12 * (4 << 20) // 4096
print("%s: the cycles wrote %d blocks; %d distinct blocks changed, %d of the %d queued at mount"
      % (fixture, written, len(changed), len(changed & queued), len(queued)))
PY

	# 3. Rollback.
	sudo "$bin/russet" rollback "$image" >/dev/null
	if cmp -s "$orig" "$image"; then
		echo "$fixture: russet rollback gave back the original image byte for byte"
	else
		fail "$fixture: the image after rollback differs from the original"
	fi
	sudo rm -f "$orig" "$image" "$image.russet-rollback"
done
exit $status
