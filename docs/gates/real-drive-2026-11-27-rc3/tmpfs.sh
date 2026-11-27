#!/bin/bash
# The rollback file runs out of room: a 600 MiB tmpfs at /var/lib/russet/rollback, then
# files copied one by one until writes fail. Records each failure, what the mount does
# next, what survives a clean umount, and whether rollback still works. Run as root.
set -u; . /home/user/rc3/lib.sh; cd $R
T=$M/russet-test; C=$L/40-tmpfs-closed.txt; : > $C
mount -t tmpfs -o size=600m,mode=0700 russet-rollback /var/lib/russet/rollback; df -h /var/lib/russet/rollback | tail -1
mount_rw $L/40-tmpfs-mount.log || exit 1
ls -l /var/lib/russet/rollback/; mkdir $T
fails=0; n=0
for f in $(cd src-b/media && ls | sort -V); do
    n=$((n+1)); err=$(cp src-b/media/$f $T/$f 2>&1) && echo "$f" >> $C || { fails=$((fails+1)); echo "copy $n ($f) failed: $err"; }
    [ $fails -ge 3 ] && break
done
df -h /var/lib/russet/rollback | tail -1
echo "after the failures:"
touch $T/after-touch 2>&1 && echo "touch ok"; mkdir $T/after-mkdir 2>&1 && echo "mkdir ok"
echo small > $T/after-small 2>&1 && echo "small write ok"; rm $T/$(head -1 $C) 2>&1 && sed -i 1d $C && echo "rm ok"
sync -f $T 2>&1; echo "sync exit $?"
findmnt -n -o OPTIONS $M; pgrep -af "^russet mount $DEV" | wc -l
grep -v "^russet: warning" $L/40-tmpfs-mount.log | grep -iv "committed checkpoint" | cut -c1-300 | tail -15
umount_rw; tail -5 $L/40-tmpfs-mount.log | cut -c1-300
check $L/41-tmpfs-check.txt; info
ro_mount; T2=$RO/russet-test; ok=0; bad=0
while read -r f; do if sudo -u user cmp -s $T2/$f src-b/media/$f; then ok=$((ok+1)); else bad=$((bad+1)); echo "NOT ON THE DRIVE: $f"; fi; done < $C
echo "copies that reported success: $ok on the drive and identical, $bad not"; sudo -u user ls $T2 | wc -l
sudo -u user bash -c "cd $RO && sha256sum --quiet -c $L/preexisting.sha256" && echo "Juan's files unchanged"; ro_umount
ls -l /var/lib/russet/rollback/
s=$(date +%s); russet rollback $DEV; echo "rollback exit $? in $(( $(date +%s) - s )) s"
check $L/42-tmpfs-check-rollback.txt; original
umount /var/lib/russet/rollback && echo "tmpfs removed"; ls -la /var/lib/russet/rollback/
