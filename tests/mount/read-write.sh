#!/usr/bin/env bash
# Read-write mounts of copies of plain-ci: what `russet mount --read-write` creates,
# refuses and commits. Linux only, run on spider as an unprivileged user:
#
#   cargo xtask spider -- tests/mount/read-write.sh
#   cargo xtask spider -- env READ_WRITE_FIXTURE=enc-new-100 tests/mount/read-write.sh
#
# READ_WRITE_FIXTURE names another fixture of at least 100 MiB with the small or full
# matrix; an encrypted one is unlocked with the passphrase in its manifest, and `russet
# info`, which judges without a key, must then find it writable but for the lock.
# Covers: creations in new and existing directories, visible at once and with no stale
# negative entry, also under another case; data written through and read back before
# and after the commit; rewrites, truncation, rename, removal and embedded attributes;
# open descriptors across unlink and replacement, including across group commits and
# after remount; removal of a pre-existing file, symlink and directory; step D's mode,
# time, link, rename and attribute changes of what existed before the mount, large
# attributes included, across a remount; FIFO creation;
# a copy of a tree of empty files with cp -r; `russet unmount`
# waiting for the server; a file whose fsync returned surviving SIGKILL of the server
# and its keeper; a copy's closed files surviving SIGKILL after the timer, while another
# file stays open for writing (#224); SIGTERM committing and leaving block 0 current; and two writers with
# eight readers in parallel (READ_WRITE_STRESS seconds, default 60). After each mount,
# `russet check` must find nothing and `russet info` show the volume writable, which
# needs a clean unmount. RUSSET=<binary> tests that binary instead of a debug build.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
# shellcheck source-path=SCRIPTDIR source=write-retries.sh
source "$root/tests/mount/write-retries.sh"
if [[ -n ${RUSSET:-} ]]; then
    russet=$(realpath "$RUSSET")
else
    cargo build -q -p russet --manifest-path "$root/Cargo.toml"
    russet="$root/target/debug/russet"
fi
stress=${READ_WRITE_STRESS:-60}
fixture=${READ_WRITE_FIXTURE:-plain-ci}
work=$(mktemp -d "${TMPDIR:-/tmp}/russet-rw.XXXXXX")
mnt="$work/mnt"
img="$work/$fixture.img"
mkdir "$mnt"
passphrase=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["volume"]["passphrase"] or "")' \
    "$root/fixtures/out/$fixture.manifest.json")
secret=()
writable='  writable: yes'
if [[ -n $passphrase ]]; then
    printf '%s\n' "$passphrase" >"$work/passphrase"
    secret=(--passphrase-file "$work/passphrase")
    writable='  writable: no (the volume is locked; unlock it to write to it)'
fi
failures=0

cleanup() {
    if mountpoint -q "$mnt"; then fusermount3 -u -z "$mnt" 2>/dev/null || true; fi
    pkill -f "russet mount $work/" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*"
    failures=$((failures + 1))
}

fresh() {
    gunzip -c "$root/fixtures/out/$fixture.img.gz" | cp --sparse=always /dev/stdin "$img"
    rm -f "$img.russet-rollback"
}

mount_rw() {
    "$russet" mount "${secret[@]}" "$img" "$mnt" --read-write=require 2>"$work/mount.err" || {
        cat "$work/mount.err"
        fail "the read-write mount failed"
        return 1
    }
}

server_pid() {
    pgrep -n -f "russet mount (--passphrase-file [^ ]+ )?$img " || true
}

wait_gone() {
    local i
    for ((i = 0; i < $2 * 10; i++)); do
        [[ -d /proc/$1 ]] || return 0
        sleep 0.1
    done
    return 1
}

unmount_rw() {
    "$russet" unmount "$mnt"
}

# exited <pid>: waits up to five seconds for a process to exit; a zombie whose parent
# has not reaped it yet counts.
exited() {
    local i state
    for ((i = 0; i < 50; i++)); do
        state=$(ps -o stat= -p "$1" 2>/dev/null || true)
        [[ -z $state || $state == Z* ]] && return 0
        sleep 0.1
    done
    return 1
}

# The image after a session: no checker finding, and block 0 current.
check_image() {
    local what=$1
    "$russet" check "${secret[@]}" "$img" >"$work/check.txt" || {
        tail -5 "$work/check.txt"
        fail "$what: russet check"
    }
    "$russet" info "$img" | grep -qF "$writable" || {
        "$russet" info "$img"
        fail "$what: not writable afterwards (an unclean unmount?)"
    }
}

# errno_of <python expression on path p>: the errno name an operation fails with, or ok.
errno_of() {
    python3 - "$1" "$2" <<'PY'
import errno, os, sys
p = sys.argv[2]
try:
    exec(sys.argv[1])
    print("ok")
except OSError as e:
    print(errno.errorcode[e.errno])
PY
}

echo "== creations are visible at once and commit at russet unmount"
fresh
mount_rw
pid=$(server_pid)
grep -q "russet unmount $mnt" "$work/mount.err" || fail "the mount did not say how to unmount"
[[ $(stat -c %F "$mnt/new" 2>&1) == *"No such file"* ]] || fail "new exists before it is made"
mkdir "$mnt/new"
touch "$mnt/new/file" "$mnt/files/also-new"
ln -s file "$mnt/new/link"
mkdir -p "$mnt/new/a/b/c"
[[ -d $mnt/new/a/b/c ]] || fail "a nested directory is not visible"
[[ $(readlink "$mnt/new/link") == file ]] || fail "the symlink reads $(readlink "$mnt/new/link")"
[[ -f $mnt/NEW/FILE ]] || fail "the new file is not found under another case"
[[ $(ls "$mnt/new" | tr '\n' ' ') == "a file link " ]] || fail "the listing is $(ls "$mnt/new")"
chmod 600 "$mnt/new/file"
touch -d 2001-02-03T04:05:06Z "$mnt/new/file"
[[ $(stat -c '%a %Y' "$mnt/new/file") == "600 981173106" ]] || fail "chmod and touch -d gave $(stat -c '%a %Y' "$mnt/new/file")"
echo "== mode, times, links, renames and attributes of pre-existing files"
python3 - "$mnt" <<'PY'
import os, sys
from pathlib import Path

root = Path(sys.argv[1])
file = root / "files/size-1"
os.chmod(file, 0o600)
os.utime(file, ns=(1_000_000_000, 981_173_106_000_000_000))
st = file.stat()
assert (st.st_mode & 0o7777, st.st_mtime_ns) == (0o600, 981_173_106_000_000_000), st
os.link(file, root / "files/size-1.l")
assert file.stat().st_nlink == 2 and (root / "files/size-1.l").stat().st_ino == st.st_ino
os.rename(root / "files/size-1.l", root / "new/linked")
assert (root / "new/linked").read_bytes() == file.read_bytes()
large = os.urandom(10000)
os.setxattr(file, "user.small", b"1")
os.setxattr(file, "user.large", large)
assert os.getxattr(file, "user.large") == large and os.getxattr(file, "user.small") == b"1"
os.removexattr(file, "user.small")
os.rename(root / "files/size-0", root / "new/size-0")
os.rename(root / "new/size-0", root / "files/size-0")
PY
mkfifo -m 640 "$mnt/new/fifo" || fail "mkfifo failed"
[[ -p $mnt/new/fifo ]] || fail "mkfifo did not create a FIFO"
long=$(printf 'n%.0s' {1..256})
for op in "os.unlink(p)" "os.rmdir(p)" "os.stat(p)"; do
    got=$(errno_of "$op" "$mnt/$long")
    [[ $got == ENAMETOOLONG ]] || fail "$op of a 256-byte name gave $got"
done
echo "== what the writer does not offer answers as on Linux filesystems without it"
python3 - "$mnt" <<'PY' || fail "fallocate, copy_file_range or renameat2 answered wrongly"
import ctypes, errno, os, sys

root = sys.argv[1]
libc = ctypes.CDLL(None, use_errno=True)
libc.fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64]
data = os.urandom(70000)
source, copy = (os.path.join(root, "new", n) for n in ("copy-source", "copy"))
with open(source, "wb") as f:
    f.write(data)
fd = os.open(source, os.O_RDWR)
# fallocate: EOPNOTSUPP, the second time too, when the kernel answers for russet.
for _ in range(2):
    assert libc.fallocate(fd, 0, 0, 1 << 20) == -1, "fallocate succeeded"
    assert ctypes.get_errno() == errno.EOPNOTSUPP, errno.errorcode[ctypes.get_errno()]
# copy_file_range: the kernel's ordinary copy.
out = os.open(copy, os.O_WRONLY | os.O_CREAT, 0o644)
done = 0
while done < len(data):
    n = os.copy_file_range(fd, out, len(data) - done)
    assert n > 0, n
    done += n
os.close(out)
os.close(fd)
with open(copy, "rb") as f:
    assert f.read() == data, "copy_file_range copied other bytes"
# renameat2: exchange and whiteout EINVAL; no-replace keeps the name.
AT_FDCWD = -100
for flag in (2, 4):
    got = libc.renameat2(AT_FDCWD, source.encode(), AT_FDCWD, copy.encode(), flag)
    assert got == -1 and ctypes.get_errno() == errno.EINVAL, (flag, ctypes.get_errno())
got = libc.renameat2(AT_FDCWD, source.encode(), AT_FDCWD, copy.encode(), 1)
assert got == -1 and ctypes.get_errno() == errno.EEXIST, ctypes.get_errno()
os.unlink(copy)
PY
cp "$mnt/new/copy-source" "$mnt/new/copy-by-cp" || fail "cp within the mount failed"
cmp -s "$mnt/new/copy-source" "$mnt/new/copy-by-cp" || fail "cp within the mount copied other bytes"
rm "$mnt/new/copy-source" "$mnt/new/copy-by-cp"
echo "== POSIX ACL attributes are unsupported"
python3 - "$mnt/new" <<'PY' || fail "a POSIX ACL operation did not return EOPNOTSUPP"
import errno, os, struct, sys

directory = sys.argv[1]
# Linux's xattr ACL format, with a named user and mask.
acl = struct.pack("<I", 2)
for tag, permissions, uid in [(1, 7, -1), (2, 4, 65534), (4, 5, -1), (16, 5, -1), (32, 0, -1)]:
    acl += struct.pack("<HHi", tag, permissions, uid)

for name in ("system.posix_acl_access", "system.posix_acl_default"):
    for operation, args in [(os.setxattr, (acl,)), (os.getxattr, ()), (os.removexattr, ())]:
        try:
            operation(directory, name, *args)
        except OSError as error:
            assert error.errno == errno.EOPNOTSUPP, (operation, name, error)
        else:
            raise AssertionError((operation, name, "succeeded"))
    assert name not in os.listxattr(directory)
PY
echo "== data is written through and readable before the commit"
head -c 300000 /dev/urandom >"$work/data"
cp "$work/data" "$mnt/new/data"
cmp -s "$work/data" "$mnt/new/data" || fail "the data read back before the commit differs"
[[ $(stat -c %s "$mnt/new/data") == 300000 ]] || fail "the size before the commit is $(stat -c %s "$mnt/new/data")"
python3 -c 'import os, sys; fd = os.open(sys.argv[1], os.O_RDONLY); os.fsync(fd)' "$mnt/new/data"
echo "== rewrite committed data and shrink and regrow within a block"
printf 'header' | dd of="$mnt/new/data" conv=notrunc status=none
printf 'header' | dd of="$work/data" conv=notrunc status=none
cmp -s "$work/data" "$mnt/new/data" || fail "the rewrite lost untouched data"
truncate -s 4101 "$mnt/new/data"
truncate -s 4101 "$work/data"
truncate -s 1000000 "$mnt/new/data"
truncate -s 1000000 "$work/data"
cmp -s "$work/data" "$mnt/new/data" || fail "regrowth exposed bytes from before the shrink"
echo "== rename, remove and change embedded attributes"
mkdir "$mnt/rsync"
echo hello >"$work/hello"
rsync -a "$work/hello" "$mnt/rsync/" || fail "rsync rename"
python3 - "$mnt" <<'PY'
import errno, os, sys
from pathlib import Path

root = Path(sys.argv[1])
source = root / "rsync/hello"
target = root / "new/saved"
target.write_bytes(b"replace me")
before = source.stat().st_ino
os.setxattr(source, "user.keep", b"new value")
os.setxattr(source, "user.remove", b"old value")
os.removexattr(source, "user.remove")
os.rename(source, target)
assert target.stat().st_ino == before and target.read_bytes() == b"hello\n"
assert not source.exists() and os.listxattr(target) == ["user.keep"]
assert os.getxattr(target, "user.keep") == b"new value"
# A pre-existing name is replaced, and its file goes.
os.rename(root / "files/size-0", root / "files/size-4097")
assert not (root / "files/size-0").exists()
assert (root / "files/size-4097").stat().st_size == 0
assert target.exists()
with target.open("rb") as f:
    os.fsync(f.fileno())
os.setxattr(target, "user.temporary", b"committed")
with target.open("rb") as f:
    os.fsync(f.fileno())
os.removexattr(target, "user.temporary")
discard = root / "new/discard"
discard.write_bytes(b"pending")
discard.unlink()
committed = root / "new/remove-committed"
with committed.open("wb") as f:
    f.write(b"old data")
    os.fsync(f.fileno())
committed.unlink()
os.rmdir(root / "rsync")
assert not discard.exists() and not committed.exists() and not (root / "rsync").exists()
PY
got=$(errno_of "os.mkdir(p)" "$mnt/new/FILE")
[[ $got == EEXIST ]] || fail "mkdir of a case alias gave $got"
time unmount_rw || fail "russet unmount"
wait_gone "$pid" 5 || fail "the server is still running after russet unmount"
mountpoint -q "$mnt" && fail "still mounted after russet unmount"
check_image "the first session"
[[ ! -e $img.russet-rollback ]] && fail "no rollback file"
mount_rw
[[ -L $mnt/new/link && -d $mnt/new/a/b/c && -f $mnt/files/also-new ]] || fail "the creations did not survive a remount"
[[ $(stat -c '%a %Y' "$mnt/new/file") == "600 981173106" ]] || fail "the attributes did not survive"
[[ -p $mnt/new/fifo && $(stat -c %a "$mnt/new/fifo") == 640 ]] || fail "the FIFO did not survive"
cmp -s "$work/data" "$mnt/new/data" || fail "the data did not survive a remount"
cmp -s "$work/hello" "$mnt/new/saved" || fail "the renamed file did not survive"
python3 - "$mnt" <<'PY' || fail "the step D changes did not survive a remount"
import os, sys
from pathlib import Path

root = Path(sys.argv[1])
file = root / "files/size-1"
assert file.stat().st_nlink == 2 and (root / "new/linked").stat().st_ino == file.stat().st_ino
names = os.listxattr(file)
assert "user.large" in names and "user.small" not in names, names
assert len(os.getxattr(file, "user.large")) == 10000
os.removexattr(file, "user.large")
os.unlink(root / "new/linked")
assert file.stat().st_nlink == 1
saved = root / "new/saved"
os.rename(saved, root / "new/saved.x")
os.rename(root / "new/saved.x", saved)
os.removexattr(saved, "user.keep")
PY
echo "== overwrite, truncate and append to a file from a previous mount"
python3 - "$mnt/new/data" <<'PY'
import os, sys
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier

path = Path(sys.argv[1])
old = path.read_bytes()
with path.open("r+b", buffering=0) as f:
    f.seek(4095)
    f.write(b"xy")
    f.truncate(4101)
    f.truncate(8201)
    os.fsync(f.fileno())
barrier = Barrier(2)

def append(record):
    with path.open("ab", buffering=0) as file:
        barrier.wait()
        for _ in range(32):
            assert file.write(record) == len(record)
        os.fsync(file.fileno())

with ThreadPoolExecutor(2) as workers:
    list(workers.map(append, [b"aaaa", b"bbbb"]))
prefix = old[:4095] + b"xy" + old[4097:4101] + bytes(4100)
result = path.read_bytes()
assert result.startswith(prefix)
tail = result[len(prefix):]
assert Counter(tail[i:i+4] for i in range(0, len(tail), 4)) == {b"aaaa": 32, b"bbbb": 32}
PY
echo "== an open pre-existing file survives its last unlink"
python3 - "$mnt" <<PYCODE
import os, sys
from pathlib import Path

root = Path(sys.argv[1])
path = root / "new/saved"
want = path.read_bytes()
with path.open("rb") as handle:
    path.unlink()
    assert not path.exists()
    assert os.fstat(handle.fileno()).st_nlink == 0
    os.fsync(handle.fileno())
    assert handle.read() == want
    assert os.fstat(handle.fileno()).st_nlink == 0
(root / "empty").rmdir()
(root / "symlinks/dangling").unlink()
PYCODE
unmount_rw || fail "russet unmount after remount"

echo "== open descriptors survive unlink and rename-over across commits"
fresh
cp --sparse=always "$img" "$work/before-open-unlink.img"
mount_rw
python3 - "$mnt" <<'PY'
import os, sys
from pathlib import Path

root = Path(sys.argv[1])
path = root / "old"
new = root / "replacement"
parent = os.open(root, os.O_DIRECTORY)
with path.open("w+b", buffering=0) as writer, path.open("rb", buffering=0) as reader:
    writer.write(b"committed")
    os.fsync(writer.fileno())
    os.unlink(path)
    assert not path.exists()
    os.fsync(parent)
    assert os.fstat(reader.fileno()).st_nlink == 0
    assert os.pread(reader.fileno(), 32, 0) == b"committed"
    assert os.pwrite(writer.fileno(), b"changed", 0) == 7
    writer.truncate(7)
    os.fsync(writer.fileno())
    writer.close()
    os.fsync(parent)
    assert os.pread(reader.fileno(), 32, 0) == b"changed"

with path.open("w+b", buffering=0) as old:
    old.write(b"pending")
    new.write_bytes(b"replacement")
    os.replace(new, path)
    assert not new.exists() and path.read_bytes() == b"replacement"
    assert os.fstat(old.fileno()).st_nlink == 0
    assert os.pread(old.fileno(), 32, 0) == b"pending"
    os.fsync(parent)
    assert os.pread(old.fileno(), 32, 0) == b"pending"
    assert os.pwrite(old.fileno(), b"old", 0) == 3
    os.fsync(old.fileno())
    assert os.pread(old.fileno(), 32, 0) == b"oldding"
    assert path.read_bytes() == b"replacement"

old_dir = root / "old-dir"
new_dir = root / "replacement-dir"
old_dir.mkdir(mode=0o711)
new_dir.mkdir()
(new_dir / "marker").touch()
os.fsync(parent)
first = os.open(old_dir, os.O_DIRECTORY)
second = os.open(old_dir, os.O_DIRECTORY)
before = os.fstat(first)
replacement = new_dir.stat().st_ino
os.replace(new_dir, old_dir)
assert old_dir.stat().st_ino == replacement and (old_dir / "marker").is_file()

def check_replaced(fd):
    after = os.fstat(fd)
    assert (after.st_ino, after.st_mode, after.st_nlink) == (before.st_ino, before.st_mode, 0)

check_replaced(first)
os.fsync(second)
os.close(first)
check_replaced(second)
os.close(second)
os.close(parent)
PY
# RELEASE can reach the server after close returns. Force a commit while the
# mount is still live and wait for both private entries to disappear.
for attempt in $(seq 20); do
    python3 -c 'import os, sys; os.fsync(os.open(sys.argv[1], os.O_DIRECTORY))' "$mnt"
    "$russet" census "${secret[@]}" "$work/before-open-unlink.img" "$img" >"$work/open-unlink.census"
    if ! grep -qE 'drec 0x3 "0x[[:xdigit:]]+-dead"' "$work/open-unlink.census"; then
        break
    fi
    sleep 0.1
done
if grep -E 'drec 0x3 "0x[[:xdigit:]]+-dead"' "$work/open-unlink.census"; then
    fail "the last release left a private record for an unlinked file"
fi
unmount_rw || fail "russet unmount after releasing unlinked files"
check_image "open descriptors after unlink and rename-over"
mount_rw
[[ $(cat "$mnt/old") == replacement && ! -e $mnt/replacement ]] || fail "rename-over did not survive remount"
[[ -f $mnt/old-dir/marker && ! -e $mnt/replacement-dir ]] || fail "directory rename-over did not survive remount"
unmount_rw || fail "russet unmount after checking rename-over"

echo "== cp -r of a tree of empty files"
src=$work/src
mkdir -p "$src"
for d in $(seq 0 49); do
    mkdir -p "$src/d$d/sub"
    for f in $(seq 0 99); do : >"$src/d$d/sub/f$f"; done
done
ln -s ../d0 "$src/d1/up"
fresh
mount_rw
pid=$(server_pid)
cp -r "$src" "$mnt/copy" || fail "cp -r"
unmount_rw || fail "russet unmount after cp -r"
"$russet" mount "${secret[@]}" "$img" "$mnt" 2>"$work/ro.err" || { cat "$work/ro.err"; fail "the read-only remount failed"; }
diff <(cd "$src" && find . -printf '%y %p\n' | sort) <(cd "$mnt/copy" && find . -printf '%y %p\n' | sort) >"$work/diff.txt" ||
    { head "$work/diff.txt"; fail "the copy differs from its source"; }
fusermount3 -u "$mnt"
sleep 0.5
check_image "cp -r"

echo "== a keeper's last steps leave a later mount on its mount point alone"
# A keeper can outlive its server by a moment, after `russet unmount` has returned. Here
# it is stopped and let go only once a new mount of the same image is on the same mount
# point: read-only after fusermount3 -u, then read-write, whose control socket it must
# leave too. The gate's write benchmark (#72) met this after copying 4 GiB.
for mode in read-only read-write; do
    fresh
    if [[ $mode == read-only ]]; then
        "$russet" mount "${secret[@]}" "$img" "$mnt" 2>/dev/null
    else
        mount_rw
    fi
    pid=$(server_pid)
    keeper=$(ps -o ppid= -p "$pid" | tr -d ' ')
    kill -STOP "$keeper"
    fusermount3 -u "$mnt"
    exited "$pid" || fail "$mode: the server did not exit"
    if [[ $mode == read-only ]]; then
        "$russet" mount "${secret[@]}" "$img" "$mnt" 2>/dev/null
    else
        mount_rw
    fi
    kill -CONT "$keeper"
    wait_gone "$keeper" 5 || fail "$mode: the first keeper did not exit"
    mountpoint -q "$mnt" || fail "$mode: the first keeper removed the next mount"
    if [[ $mode == read-only ]]; then
        fusermount3 -u "$mnt"
    else
        unmount_rw || fail "$mode: russet unmount of the next mount"
        check_image "$mode: the next mount"
    fi
done

echo "== a burst of small files stays within the write reserve"
# The old reserve charged for every file with staged data and refused writes in this
# burst even with most of plain-ci free. The commit trigger and the write reservation
# now use the same projection, so this burst should never need a retry.
fresh
mount_with_retry_log "$russet" "$img" "$mnt" "$work/mount.err" "${secret[@]}"
python3 - "$mnt" <<'PY' || fail "a write in the burst failed"
import os, sys
os.mkdir(os.path.join(sys.argv[1], "burst"))
block = os.urandom(4096)
for i in range(400):
    with open(os.path.join(sys.argv[1], "burst", f"f{i:03}"), "wb") as f:
        f.write(block)
PY
if unmount_rw; then
    wait "$retry_mount_pid" || fail "the burst's mount exited with an error"
else
    fail "russet unmount after the burst"
    exit 1
fi
retries=$(write_room_retries "$work/mount.err") || fail "the burst: missing write room retry count"
echo "the burst: ${retries:-unknown} write room retries"
[[ $retries == 0 ]] || fail "the burst reached the write room fallback"
check_image "the burst"
"$russet" mount "${secret[@]}" "$img" "$mnt" 2>/dev/null
[[ $(find "$mnt/burst" -type f -size 4k | wc -l) -eq 400 ]] || fail "the burst's files did not all survive"
fusermount3 -u "$mnt"

echo "== a file whose fsync returned survives SIGKILL of the server and its keeper"
fresh
mount_rw
pid=$(server_pid)
keeper=$(ps -o ppid= -p "$pid" | tr -d ' ')
python3 - "$mnt" <<'PY'
import os, sys
fd = os.open(os.path.join(sys.argv[1], "synced"), os.O_WRONLY | os.O_CREAT, 0o644)
os.fsync(fd)
PY
touch "$mnt/unsynced"
kill -KILL "$pid" "$keeper"
wait_gone "$pid" 10 || fail "the server survived SIGKILL"
fusermount3 -u -z "$mnt" 2>/dev/null || true
"$russet" mount "${secret[@]}" "$img" "$mnt" 2>"$work/ro.err" || { cat "$work/ro.err"; fail "the read-only remount failed"; }
[[ -f $mnt/synced ]] || fail "the fsynced file is gone"
fusermount3 -u "$mnt"
sleep 0.5
"$russet" check "${secret[@]}" "$img" | tail -1 | grep -q '^0 findings' || fail "russet check after SIGKILL"
"$russet" info "$img" | grep -q 'not cleanly unmounted' || fail "block 0 was current after SIGKILL"

echo "== closed files survive SIGKILL past the timer while another file stays open"
# #224: the timer commits files that are still open, so a long writer no longer holds
# back the files a copy has closed. The held file may lose its latest writes, but what
# it keeps is a prefix of what was written.
mkdir -p "$work/tree/a/b/c"
for dir in "" a a/b a/b/c; do
    for i in {1..100}; do
        head -c $((i * 650)) /dev/urandom >"$work/tree/$dir/$i"
    done
done
fresh
mount_rw
pid=$(server_pid)
keeper=$(ps -o ppid= -p "$pid" | tr -d ' ')
: >"$work/held"
exec {held}>"$mnt/held-open"
head -c 100000 /dev/urandom | tee -a "$work/held" >&"$held"
cp -r "$work/tree" "$mnt/tree"
# Keep the held file busy, so writing never goes idle, for longer than the five
# seconds the timer allows the first change.
for _ in {1..35}; do
    head -c 3000 /dev/urandom | tee -a "$work/held" >&"$held"
    sleep 0.2
done
kill -KILL "$pid" "$keeper"
wait_gone "$pid" 10 || fail "the server survived SIGKILL with a file open"
exec {held}>&- 2>/dev/null || true
fusermount3 -u -z "$mnt" 2>/dev/null || true
"$russet" mount "${secret[@]}" "$img" "$mnt" 2>"$work/ro.err" || { cat "$work/ro.err"; fail "the read-only remount failed"; }
diff -r "$work/tree" "$mnt/tree" >/dev/null || fail "the timer did not commit the closed files"
kept=$(stat -c %s "$mnt/held-open" 2>/dev/null || echo 0)
if [[ $kept -gt 0 ]]; then
    cmp -s -n "$kept" "$work/held" "$mnt/held-open" || fail "the open file holds data it was not given"
else
    fail "the timer did not commit the open file's data"
fi
echo "the held file kept $kept of $(stat -c %s "$work/held") bytes"
fusermount3 -u "$mnt"
sleep 0.5
"$russet" check "${secret[@]}" "$img" | tail -1 | grep -q '^0 findings' || fail "russet check after SIGKILL with a file open"
"$russet" info "$img" | grep -q 'not cleanly unmounted' || fail "block 0 was current after SIGKILL with a file open"

echo "== SIGTERM commits, unmounts and leaves block 0 current"
fresh
mount_rw
pid=$(server_pid)
mkdir "$mnt/before-term"
kill -TERM "$pid"
wait_gone "$pid" 10 || fail "the server outlived SIGTERM"
sleep 0.5
mountpoint -q "$mnt" && fail "still mounted after SIGTERM"
check_image "SIGTERM"
"$russet" mount "${secret[@]}" "$img" "$mnt" 2>"$work/ro.err" || { cat "$work/ro.err"; fail "the read-only remount failed"; }
[[ -d $mnt/before-term ]] || fail "the directory made before SIGTERM is gone"
fusermount3 -u "$mnt"
sleep 0.5

echo "== two writers and eight readers for $stress seconds"
# On a 100 MiB image the writers can reach the main free queue's bound within the
# minute; the mount then commits what it has and goes read-only, and the image must
# still be clean (tests/mount/bound.sh checks that nothing answered is lost).
fresh
mount_rw
pid=$(server_pid)
end=$((SECONDS + stress))
jobs=()
for w in 1 2; do
    (
        mkdir "$mnt/w$w"
        n=0
        while ((SECONDS < end)); do
            mkdir "$mnt/w$w/d$n" 2>"$work/writer$w.err" && : >"$mnt/w$w/d$n/f" && ln -s f "$mnt/w$w/d$n/l" || break
            if ((n % 500 == 0)); then
                python3 -c "import os,sys; fd=os.open(sys.argv[1], os.O_RDONLY); os.fsync(fd)" "$mnt/w$w" 2>"$work/writer$w.err" || break
            fi
            n=$((n + 1))
        done
        echo "$n" >"$work/writer$w"
    ) &
    jobs+=($!)
done
for r in $(seq 8); do
    (
        while ((SECONDS < end)); do
            status=0
            LC_ALL=C find "$mnt" -maxdepth 3 >/dev/null 2>"$work/reader$r.err" || status=$?
            # A refused commit can discard an entry while find is walking.
            if ((status > 1)) || { ((status == 1)) && grep -qv 'No such file or directory' "$work/reader$r.err"; }; then
                tail -3 "$work/reader$r.err"
                exit 1
            fi
            stat "$mnt"/w1/d* >/dev/null 2>&1 || true
            cat "$mnt/files/size-4097" >/dev/null || exit 1
        done
    ) &
    jobs+=($!)
done
for job in "${jobs[@]}"; do wait "$job" || fail "a stress worker failed"; done
echo "the writers made $(($(cat "$work/writer1") + $(cat "$work/writer2"))) directories"
# The mount commits what it has before the bound, so the unmount succeeds either way;
# at the bound eligibility refuses the next read-write mount for the queue.
"$russet" unmount "$mnt" 2>"$work/unmount.err" || { cat "$work/unmount.err"; fail "russet unmount after the stress run"; }
if "$russet" info "$img" | grep -q 'writable: no (the main free queue'; then
    echo "the writers reached the main free queue's bound"
    "$russet" check "${secret[@]}" "$img" | tail -1 | grep -q '^0 findings' || fail "russet check after the bound"
    "$russet" info "$img" | grep -q 'not cleanly unmounted' && fail "block 0 is behind after the bound"
else
    check_image "the stress run"
fi

if [[ $failures -gt 0 ]]; then
    echo "$failures failures"
    exit 1
fi
echo "all read-write mount tests passed"
