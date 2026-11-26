#!/usr/bin/env bash
# Device write tests on disposable loop devices only. Run on spider:
#   cargo xtask spider -- tests/mount/device-write.sh
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
if [[ ${1:-} != --isolated ]]; then
    if [[ -n ${RUSSET:-} ]]; then
        russet=$(realpath "$RUSSET")
    else
        cargo build -q -p russet --manifest-path "$root/Cargo.toml"
        russet="$root/target/debug/russet"
    fi
    exec sudo -n unshare --mount --propagation private -- env RUSSET="$russet" "$0" --isolated
fi
[[ $EUID == 0 && $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
russet=$RUSSET
test_user=${SUDO_USER:-nobody}
work=$(mktemp -d /tmp/russet-device-write.XXXXXX)
mnt="$work/mnt"
image="$work/plain-ci.img"
log="$work/server.log"
loop=""
partition_loop=""
mapper=""
server=""
forced_ro=""

cleanup() {
    local status=$?
    if [[ $status != 0 && -f $log ]]; then cat "$log" >&2; fi
    if [[ -n $server ]]; then kill "$server" 2>/dev/null || true; fi
    umount -l "$mnt" 2>/dev/null || true
    umount -l "$work/dev" 2>/dev/null || true
    if [[ -n $forced_ro ]]; then
        blockdev --setrw "$forced_ro"
        exec 8<&-
        loop=""
    fi
    if [[ -n $mapper ]]; then dmsetup remove "$mapper"; fi
    if [[ -n $partition_loop ]]; then losetup -d "$partition_loop"; fi
    if [[ -n $loop ]]; then losetup -d "$loop" 2>/dev/null || true; fi
    rm -rf "$work"
}
trap cleanup EXIT

# Give these tests a private journal directory, even if another mount uses a
# clone of the same container UUID elsewhere.
mount -t tmpfs -o mode=0755 tmpfs /var/lib
chmod 755 "$work"
mkdir "$mnt"
chown "$test_user" "$mnt"
gunzip -c "$root/fixtures/out/plain-ci.img.gz" | cp --sparse=always /dev/stdin "$image"
cp --sparse=always "$image" "$work/before.img"
loop=$(losetup --find --show --direct-io=on "$image")
blockdev --setrw "$loop"
info=$("$russet" info "$loop" --json)
name=$(jq -er '.volumes[0].name' <<<"$info")
uuid=$(jq -er '.container.uuid' <<<"$info")
journal="/var/lib/russet/rollback/$uuid.bin"
flags=(--read-write=require --i-have-a-backup "--yes-i-typed-it=$name")
jq -e '.volumes[0].writable and (.device_warnings | type == "array")' <<<"$info" >/dev/null

expect_ro() {
    [[ $(findmnt -rn -o VFS-OPTIONS --mountpoint "$mnt") == ro,* ]]
    grep -Fq -- "$1" "$log"
    [[ ! -e $journal ]]
}

expect_unmounted() {
    [[ -z $(findmnt -rn --mountpoint "$mnt" || true) ]]
}

echo "== missing flags or root and an incorrect acknowledgement"
"$russet" mount "$loop" "$mnt" --i-have-a-backup 2>"$log"
expect_ro "Writing requires root, --read-write and --i-have-a-backup"
umount "$mnt"
"$russet" mount "$loop" "$mnt" --read-write 2>"$log"
expect_ro "requires --i-have-a-backup"
umount "$mnt"
"$russet" mount "$loop" "$mnt" --read-write --i-have-a-backup </dev/null 2>"$log"
expect_ro "use --yes-i-typed-it=<volume name>"
umount "$mnt"
status=0
"$russet" mount "$loop" "$mnt" --read-write=require --i-have-a-backup --yes-i-typed-it=Wrong 2>"$log" || status=$?
[[ $status == 6 ]]
grep -Fq 'acknowledgement must match the volume name' "$log"
expect_unmounted

# An extra node for the same loop lets an unprivileged reader exercise the gate
# without changing permissions on the host's device node.
read -r major minor < <(stat -c '%t %T' "$loop")
mkdir "$work/dev"
mount -t tmpfs -o dev,mode=0755 tmpfs "$work/dev"
mknod -m 644 "$work/dev/block" b "$((16#$major))" "$((16#$minor))"
runuser -u "$test_user" -- "$russet" mount "$work/dev/block" "$mnt" --read-write --i-have-a-backup "--yes-i-typed-it=$name" 2>"$log"
expect_ro "writing to block devices requires root"
runuser -u "$test_user" -- fusermount3 -u "$mnt"
# Plain FUSE unmount can return while the reader still has the alias open.
umount -l "$work/dev"

echo "== a device-mapper holder and a mounted partition prevent writing"
mapper="russet-${work##*.}"
dmsetup create "$mapper" --readonly --table "0 $(blockdev --getsz "$loop") linear $loop 0"
status=0
"$russet" mount "$loop" "$mnt" "${flags[@]}" 2>"$log" || status=$?
[[ $status == 6 ]]
grep -Fq 'the device is held by another process' "$log"
dmsetup remove "$mapper"
mapper=""

gunzip -c "$root/fixtures/out/gpt.img.gz" | cp --sparse=always /dev/stdin "$work/gpt.img"
partition_loop=$(losetup --find --show --partscan "$work/gpt.img")
partition=$(sfdisk --json "$partition_loop" | jq -er '.partitiontable.partitions[] | select(.type | ascii_downcase == "7c3457ef-0000-11aa-aa11-00306543ecac") | .node')
for ((i = 0; i < 40; i++)); do
    if [[ -b $partition ]]; then break; fi
    sleep 0.05
done
[[ -b $partition ]]
"$russet" mount "$partition" "$mnt" 2>"$log"
"$russet" info "$partition_loop" | grep -F 'the device is held by another process'
umount "$mnt"
losetup -d "$partition_loop"
partition_loop=""

echo "== a terminal prompts and accepts the exact name"
printf -v command '%q ' "$russet" mount "$loop" "$mnt" --read-write=require --i-have-a-backup
printf '%s\n' "$name" | script -qefc "$command" /dev/null >"$log"
grep -Fq 'A defect could damage this volume' "$log"
grep -Fq "type the volume name \"$name\" to confirm" "$log"
grep -Fq "rollback file: $journal" "$log"
umount "$mnt"
cmp "$work/before.img" "$image"

echo "== scripted device writes, synchronous umount and rollback"
read -r device_number < <(lsblk -dn -o MAJ:MIN "$loop")
queue="/sys/dev/block/$device_number/queue"
printf 'write through\n' >"$work/write_cache"
printf '1\n' >"$work/rotational"
# Change what russet reads in this namespace while leaving the kernel queue alone.
mount --bind "$work/write_cache" "$queue/write_cache"
mount --bind "$work/rotational" "$queue/rotational"
"$russet" info "$loop" | grep -F 'warning: the device reports write through'
ln -s "$loop" "$work/device-alias"
"$russet" mount "$work/device-alias" "$mnt" "${flags[@]}" --owner=disk </dev/null 2>"$log"
[[ $(findmnt -rn -o FSTYPE,VFS-OPTIONS --mountpoint "$mnt") == 'fuseblk.russet rw,'* ]]
grep -Fq 'warning: the device reports write through' "$log"
grep -Fq 'warning: the device is rotational' "$log"
grep -Fq "rollback file: $journal" "$log"
grep -Fq 'wait for it to return before unplugging' "$log"
[[ $(stat -c %a "$journal") == 600 ]]
printf 'on the device\n' >"$mnt/committed"
[[ $(stat -c '%u:%g' "$mnt/committed") == 0:0 ]]
status=0
"$russet" rollback "$loop" 2>"$work/rollback.err" || status=$?
[[ $status == 1 ]]
grep -Fq 'the device is held by another process' "$work/rollback.err"
umount "$mnt"
umount "$queue/write_cache"
umount "$queue/rotational"
"$russet" check "$loop"
"$russet" info "$loop" | grep -F 'writable: yes'
"$russet" mount "$loop" "$mnt" --owner=disk 2>"$log"
[[ $(cat "$mnt/committed") == 'on the device' ]]
[[ $(stat -c '%u:%g' "$mnt/committed") == 0:0 ]]
umount "$mnt"
"$russet" rollback "$loop"
[[ ! -e $journal ]]
cmp "$work/before.img" "$image"

echo "== a loop device stops accepting writes while a client holds a file open"
timeout 30 "$russet" mount "$loop" "$mnt" "${flags[@]}" --foreground </dev/null 2>"$log" &
server=$!
for ((i = 0; i < 100; i++)); do
    if grep -q 'mounted read-write' "$log"; then break; fi
    kill -0 "$server"
    sleep 0.05
done
grep -q 'mounted read-write' "$log"
python3 -c 'import os, sys; f = open(sys.argv[1], "wb"); f.write(b"durable\n"); f.flush(); os.fsync(f.fileno())' "$mnt/durable"
durable=$("$russet" info "$loop" --json | jq -er '.container.xid')
exec 9>"$mnt/staged"
# LOOP_CLR_FD defers detaching a loop that is open. Also stop writes at the
# block layer to reproduce the I/O failure a real unplug would return.
exec 8<"$loop"
losetup -d "$loop"
forced_ro=$loop
blockdev --setro "$loop"
if printf 'this must fail\n' >&9 2>"$work/write.err"; then
    echo 'a write to the failed device succeeded' >&2
    exit 1
fi
status=0
wait "$server" || status=$?
server=""
exec 9>&-
[[ $status == 1 ]]
grep -Fq 'fatal write error:' "$log"
grep -Fq "Last known durable checkpoint: $durable" "$log"
expect_unmounted
blockdev --setrw "$loop"
exec 8<&-
forced_ro=""
loop=""
loop=$(losetup --find --show --direct-io=on "$image")
"$russet" check "$loop"
[[ $("$russet" info "$loop" --json | jq -er '.container.xid') == "$durable" ]]
"$russet" mount "$loop" "$mnt" 2>"$log"
[[ $(cat "$mnt/durable") == durable && ! -e $mnt/staged ]]
umount "$mnt"
"$russet" rollback "$loop"
cmp "$work/before.img" "$image"
