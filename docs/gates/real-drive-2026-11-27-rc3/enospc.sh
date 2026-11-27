#!/bin/bash
# enospc.sh <fixture> <volume name> <passphrase or "-">
# Fills a loop device made from a macOS-made fixture through a fuseblk read-write mount
# until ENOSPC: 8 MiB files, then 64 KiB files, then 4 KiB files. Checks that every file
# written before the refusal is intact, that deleting makes room again, a clean umount,
# `russet check`, a read-only remount, rollback, and the image byte for byte. Run as root.
set -u; cd /home/user/rc3; L=logs
fx=$1 vol=$2 pw=$3; img=enospc-$fx.img; E=/mnt/enospc; mkdir -p $E
gunzip -c /home/user/build/russet/thatjuan/release-rc3/fixtures/out/$fx.img.gz > $img
orig=$(sha256sum $img | cut -d" " -f1)
D=$(losetup -f --show $img); echo "$fx on $D"
secret=(); [ "$pw" != - ] && { printf '%s\n' "$pw" > /tmp/enospc.pass; secret=(--passphrase-file /tmp/enospc.pass); }
russet info $D | sed -n 3,4p
RUST_LOG=info setsid russet mount $D $E --read-write=require --i-have-a-backup --yes-i-typed-it="$vol" --foreground "${secret[@]}" > $L/50-enospc-$fx-mount.log 2>&1 < /dev/null & K=$!
for _ in $(seq 1 60); do findmnt $E > /dev/null && break; sleep 0.5; done; findmnt -n -o FSTYPE,OPTIONS $E
df -B1 $E | tail -1
F=$E/fill; mkdir $F
head -c 8388608 /dev/urandom > /tmp/chunk8m; head -c 65536 /dev/urandom > /tmp/chunk64k; head -c 4096 /dev/urandom > /tmp/chunk4k
n=0
for size in 8m 64k 4k; do
    while true; do
        n=$((n+1)); err=$(cp /tmp/chunk$size $F/$size-$n 2>&1) && { echo "$size-$n" >> /tmp/enospc-ok; continue; }
        echo "first refusal at $size file $n: $err"; ls -l $F/$size-$n 2>/dev/null | awk '{print "  the refused file is left with " $5 " bytes"}'; rm -f $F/$size-$n; break
    done
    df -B1 $E | tail -1 | awk '{print "  statfs after the refusal: " $4 " bytes available"}'
done
echo "files written: $(wc -l < /tmp/enospc-ok)"
mkdir $F/after-full 2>&1 && echo "mkdir after full: ok"; touch $F/after-touch 2>&1 && echo "touch after full: ok"
bad=0; while read -r f; do cmp -s $F/$f /tmp/chunk${f%%-*} || { bad=$((bad+1)); echo "DIFFERS: $f"; }; done < /tmp/enospc-ok; echo "written files intact while full: $(( $(wc -l < /tmp/enospc-ok) - bad )), damaged: $bad"
for f in $(grep '^8m-' /tmp/enospc-ok | head -4); do rm $F/$f; sed -i "/^$f\$/d" /tmp/enospc-ok; done
cp /tmp/chunk8m $F/after-delete 2>&1 && { echo "after-delete" >> /tmp/enospc-ok; echo "an 8 MiB write after deleting 32 MiB: ok"; }
sync -f $F; (cd $F && find . -type f | sort | xargs sha256sum) > $L/enospc-$fx-live.sha256
umount $E; echo "umount exit $?"; wait $K; echo "mount process exit $?"
tail -3 $L/50-enospc-$fx-mount.log | cut -c1-200
russet check $D "${secret[@]}" > $L/51-enospc-$fx-check.txt 2>&1; echo "check exit $? ($(tail -1 $L/51-enospc-$fx-check.txt))"
russet mount $D $E "${secret[@]}" 2>/dev/null; (cd $E/fill && find . -type f | sort | xargs sha256sum) | cmp - $L/enospc-$fx-live.sha256 && echo "read-only remount: every file as written"; umount $E
russet rollback $D; echo "rollback exit $?"
losetup -d $D; [ "$(sha256sum $img | cut -d" " -f1)" = "$orig" ] && echo "image byte-identical to the fixture after rollback" || echo "IMAGE DIFFERS after rollback"
rm -f $img /tmp/enospc.pass /tmp/enospc-ok /tmp/chunk8m /tmp/chunk64k /tmp/chunk4k
