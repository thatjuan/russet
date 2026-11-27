#!/bin/bash
# The 2026-11-27 session again: copy, rename, overwrite, links, xattrs, delete, umount,
# check, read-only verify, rollback. Run as root.
set -u; . /home/user/rc3/lib.sh; cd $R
T=$M/russet-test; S=$T/src
mount_rw $L/10-s1-mount.log || exit 1
head -6 $L/10-s1-mount.log; ls -l /var/lib/russet/rollback/
mkdir $T; s=$(date +%s.%N); cp -r src-a $S; sync -f $T; echo "copy+sync: $(echo "$(date +%s.%N) - $s" | bc) s"
manifest $S | cmp - $L/src-a.sha256 && echo "copy matches source"
mkdir $S/renamed; n=0; for f in $S/small/f*.bin; do n=$((n+1)); [ $n -gt 100 ] && break; mv "$f" $S/renamed/; done; echo "renamed $n files"
mv $S/nested $S/nested-renamed; mv $S/note-1.txt $S/note-one.txt
dd if=/dev/urandom of=$S/large/one-gib.bin bs=1M count=8 seek=300 conv=notrunc status=none
cat $S/small/f201.bin > $S/small/f202.bin
printf 'saved by editor\n' > $S/note-2.tmp && mv $S/note-2.tmp $S/note-2.txt
echo appended >> $S/note-3.txt
truncate -s 500M $S/large/one-gib-b.bin; truncate -s 3 $S/note-4.txt; truncate -s 2G $S/large/hundred-mib.bin
ln $S/note-5.txt $S/note-5-link.txt; ln -s note-6.txt $S/note-6-sym; setfattr -n user.test -v hello $S/note-6.txt
head -c 8000 /dev/urandom > /tmp/bigattr; setfattr -n user.big -v "0x$(xxd -p /tmp/bigattr | tr -d '\n')" $S/note-7.txt; rm /tmp/bigattr
chmod 600 $S/note-8.txt; touch -d 2001-01-01 $S/note-8.txt; mkfifo $S/fifo; chown 1000:1000 $S/note-8.txt
n=0; for f in $S/small/f*.bin; do n=$((n+1)); [ $n -gt 500 ] && break; rm "$f"; done; echo "deleted $n files"
rm $S/large/three-gib.bin; rm -r $S/nested-renamed/a/b
sync -f $T
manifest $T > $L/s1-live.sha256; tree $T > $L/s1-live.tree; xattrs $T > $L/s1-live.xattr
wc -l < $L/s1-live.sha256; du -sh /var/lib/russet/rollback/
umount_rw; tail -4 $L/10-s1-mount.log
check $L/11-s1-check.txt; info
ro_mount; T2=$RO/russet-test
as_user manifest $T2 | cmp - $L/s1-live.sha256 && echo "contents persisted"
as_user tree $T2 | diff - $L/s1-live.tree > /dev/null && echo "tree persisted"
as_user xattrs $T2 | diff - $L/s1-live.xattr > /dev/null && echo "xattrs persisted"
(cd $RO && sudo -u user sha256sum --quiet -c $L/preexisting.sha256) && echo "Juan's files unchanged"
ro_umount
s=$(date +%s); russet rollback $DEV; echo "rollback exit $? in $(( $(date +%s) - s )) s"
check $L/12-s1-check-rollback.txt; original
