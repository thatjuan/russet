#!/usr/bin/env bash
# Runs the loop-device baseline on spider: the raw device, apfs-fuse on the
# host, then the raw device and linux-apfs-rw in a KVM guest (see guest.sh).
# Writes one result file per column plus versions.txt into <results dir>, and
# leaves no mount, loop device or guest behind.
#
#   bench/baseline.sh <results dir>
#
# Expects the images in /srv/russet/bench and apfs-fuse built in
# ~/bench-tools/apfs-fuse/build. Uses sudo.
set -euo pipefail

bench=$(cd "$(dirname "$0")" && pwd)
images=/srv/russet/bench
apfs_fuse=$HOME/bench-tools/apfs-fuse/build/apfs-fuse
mnt=/mnt/russet-bench
out=$(mkdir -p "$1" && cd "$1" && pwd)
rm -f "$out/failures.txt"

# Detaches every loop device backed by one of the images.
detach() {
  local img
  for img in "$images"/bench-{plain,enc}.img; do
    losetup -j "$img" | cut -d: -f1 | xargs -r -n1 sudo losetup -d
  done
}

cleanup() {
  sudo umount "$mnt" 2>/dev/null || true
  detach
  "$bench/guest.sh" down
}
trap cleanup EXIT

# attach <image>: a read-only loop device with direct I/O; prints its APFS partition.
attach() {
  local l
  l=$(sudo losetup --direct-io=on -r -P -f --show "$1")
  udevadm settle
  echo "${l}p1"
}

# A tool that fails a workload still gets its other workloads measured; the
# failures are in the result file and listed in failures.txt.
measure() {
  "$@" || echo "$*" >>"$out/failures.txt"
}

# The volume index apfs-fuse needs: the encrypted image's only volume is not 0.
volume_of() {
  sudo "$HOME/bench-tools/apfs-fuse/build/apfsutil" "$1" | awk '/^Volume [0-9]+/ { sub(":", "", $2); print $2; exit }'
}

sudo mkdir -p "$mnt"
plain=$(attach "$images/bench-plain.img")
enc=$(attach "$images/bench-enc.img")

sudo "$bench/raw.sh" --label "raw device" --out "$out/loop-raw-host.json" "$plain"

for v in plain enc; do
  dev=$plain opts=
  [[ $v == plain ]] || { dev=$enc; opts="-o vol=$(volume_of "$enc"),pass=bench-passphrase"; }
  remount="umount $mnt 2>/dev/null; while pgrep -x apfs-fuse >/dev/null; do sleep 0.1; done
    echo 3 > /proc/sys/vm/drop_caches; $apfs_fuse $opts $dev $mnt"
  measure sudo "$bench/run.sh" --mount "$mnt/root" --label "apfs-fuse $v" --driver apfs-fuse --device "$dev" \
    --remount "$remount" --out "$out/loop-apfs-fuse-$v.json"
done
sudo umount "$mnt"
detach

"$bench/guest.sh" up "$images/bench-plain.img" "$images/bench-enc.img"
g() { "$bench/guest.sh" ssh "$@"; }
tar -C "$bench" -c . | g sh -c "'rm -rf /opt/bench && mkdir -p /opt/bench/out && tar -C /opt/bench -x'"
g /opt/bench/raw.sh --label "'raw device (guest)'" --out /opt/bench/out/raw.json /dev/vdb1
remount="umount $mnt 2>/dev/null; echo 3 > /proc/sys/vm/drop_caches; mount -t apfs -o ro /dev/vdb1 $mnt"
g sh -c "'mkdir -p $mnt'"
measure g /opt/bench/run.sh --mount $mnt --label "'linux-apfs-rw plain'" --device /dev/vdb1 \
  --remount "'$remount'" --out /opt/bench/out/plain.json
g cat /opt/bench/out/raw.json >"$out/loop-raw-guest.json"
g cat /opt/bench/out/plain.json >"$out/loop-linux-apfs-rw-plain.json"

# The module has no decryption; record what a mount of the encrypted volume
# (index 1: its default volume was deleted) and a read of one file say, then
# keep the guest's kernel log.
g umount $mnt
{
  echo "linux-apfs-rw on the encrypted volume:"
  g sh -c "'mount -t apfs -o ro,vol=1 /dev/vdc1 $mnt; echo mount exit status \$?; ls $mnt; head -c 16 $mnt/seq/seq.bin | od -An -tx1; umount $mnt 2>/dev/null; true'" 2>&1
} >"$out/linux-apfs-rw-enc.txt"
g dmesg >"$out/guest-dmesg.txt"

{
  echo "host: $(uname -r), $(lscpu | sed -n 's/^Model name: *//p'), $(nproc) threads, $(free -g | awk '/^Mem/ { print $2 }') GiB"
  echo "images on: $(findmnt -nvo SOURCE -T "$images") ($(lsblk -nso MODEL "$(findmnt -nvo SOURCE -T "$images")" | awk 'NF' | sort -u | paste -sd+))"
  echo "fio: $(fio --version)"
  echo "apfs-fuse: $(git -C "$HOME/bench-tools/apfs-fuse" log -1 --format='%h %cd' --date=short)"
  echo "qemu: $(qemu-system-x86_64 --version | head -1)"
  echo "guest: $(g uname -r), $(g nproc) vCPUs, $(g free -g | awk '/^Mem/ { print $2 }') GiB"
  echo "linux-apfs-rw: $(g dpkg-query -W apfs-dkms), module $(g modinfo -F version apfs)"
} >"$out/versions.txt"
cat "$out/versions.txt"
