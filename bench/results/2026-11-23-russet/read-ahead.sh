#!/usr/bin/env bash
# read-ahead.sh <russet binary> <plain|enc> <read_ahead_kb or "default">...: one cold W1 per
# value, with the mount's read_ahead_kb set after mounting. EXTRA adds mount options.
set -u
bin=$1 image=$2; shift 2
mnt=/mnt/russet-bench; mkdir -p $mnt
echo bench-passphrase > /tmp/pass
loop=$(losetup --direct-io=on -r -P -f --show /srv/russet/bench/bench-$image.img); udevadm settle
secret=; [[ $image == plain ]] || secret="--passphrase-file /tmp/pass"
for ra in "$@"; do
  echo 3 > /proc/sys/vm/drop_caches
  $bin mount ${loop}p1 $mnt $secret ${EXTRA:-}
  bdi=/sys/class/bdi/$(mountpoint -d $mnt)
  def=$(cat $bdi/read_ahead_kb)
  [[ $ra == default ]] || echo $ra > $bdi/read_ahead_kb
  bw=$(fio --name=W1 --filename=$(find $mnt/seq -type f) --readonly --rw=read --bs=1M --ioengine=psync --direct=0 --numjobs=1 --output-format=terse | cut -d';' -f7)
  echo "ra=$ra (default $def) W1 $((bw/1024)) MiB/s"
  umount $mnt; while pgrep -x russet >/dev/null; do sleep 0.1; done
done
losetup -d $loop; rm /tmp/pass
