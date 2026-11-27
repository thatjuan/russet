#!/bin/bash
# crash.sh <name> <server|both> <source dir> <kill rule> [held]
# Copies <source dir> file by file onto the drive, logging each file's close time, and
# kills the server (or keeper and server) with SIGKILL when the rule says: "time:N" after
# N seconds, "bytes:N" once N GiB are on the drive. With "held", a writer keeps
# held.bin open and appends 1 MiB of src-b/big/four-gib.bin every 0.1 s throughout.
# Then checks every file closed before the last commit, the held file, `russet check`,
# rolls back, and proves the drive is back to its original state. Run as root.
set -u; . /home/user/rc3/lib.sh; cd $R
name=$1 target=$2 src=$3 rule=$4 held=${5:-}
T=$M/russet-test; C=$L/$name-closed.txt; : > $C
mount_rw $L/$name-mount.log || exit 1
mkdir $T
if [ "$held" = held ]; then
    ( exec 3> $T/held.bin; i=0; while dd if=src-b/big/four-gib.bin bs=1M skip=$i count=1 status=none >&3 2>/dev/null; do i=$((i+1)); sleep 0.1; done ) & HELD=$!
fi
( cd $src && find . -type d | sort | while read -r d; do mkdir -p "$T/$d"; done
  find . -type f | sort | while read -r f; do cp "$f" "$T/$f" 2>/dev/null && echo "$(date +%s.%N) $f" >> $C || exit; done ) & COPY=$!
start=$(date +%s)
case $rule in
    time:*) sleep "${rule#time:}" ;;
    bytes:*) want=$(( ${rule#bytes:} * 1024 * 1024 * 1024 )); until [ "$(du -sb $T 2>/dev/null | cut -f1)" -ge $want ] 2>/dev/null; do sleep 2; done ;;
esac
on_drive=$(du -sh $T | cut -f1)
if [ $target = both ]; then pids="$KEEPER $(server_pid)"; else pids=$(server_pid); fi
kill -9 $pids; killed=$(date +%s.%N)
echo "killed $target ($pids) $(( $(date +%s) - start )) s into the copy, with $on_drive on the drive"
wait $COPY 2>/dev/null; [ -n "${HELD:-}" ] && { kill $HELD 2>/dev/null; wait $HELD 2>/dev/null; }
sleep 2; pgrep -af "^russet mount $DEV" || echo "no russet process left"
findmnt $M > /dev/null && { echo "mount left behind: $(ls $M 2>&1 | head -1)"; umount $M; echo "umount exit $?"; } || echo "the keeper unmounted"
wait $KEEPER; echo "mount process exit $?"
grep "committed checkpoint" $L/$name-mount.log | sed -n '1p;$p'; echo "commits: $(grep -c 'committed checkpoint' $L/$name-mount.log)"
last=$(grep "committed checkpoint" $L/$name-mount.log | tail -1 | sed 's/^\[\([^ ]*\) .*/\1/'); last_s=$(date -d "$last" +%s.%N)
echo "last commit $(echo "$killed - $last_s" | bc) s before the kill"
check $L/$name-check.txt; info
ro_mount; T2=$RO/russet-test
before=0 after=0 lost=0 bad=0 extra=0
while read -r t f; do
    if sudo -u user cmp -s "$T2/$f" "$src/$f"; then
        if (( $(echo "$t < $last_s" | bc) )); then before=$((before+1)); else after=$((after+1)); fi
    elif (( $(echo "$t < $last_s" | bc) )); then
        if sudo -u user test -e "$T2/$f"; then bad=$((bad+1)); echo "DIFFERS: $f"; else lost=$((lost+1)); echo "LOST: $f"; fi
    else extra=$((extra+1)); fi
done < $C
echo "closed before the last commit: $before identical, $lost lost, $bad differ; closed after it: $after kept, $extra not kept"
echo "files on the drive: $(sudo -u user find $T2 -type f | wc -l), closed by the copy: $(wc -l < $C)"
if [ "$held" = held ]; then
    hs=$(sudo -u user stat -c %s $T2/held.bin 2>/dev/null || echo 0)
    if [ "$hs" -gt 0 ] && sudo -u user cmp -s -n $hs $T2/held.bin src-b/big/four-gib.bin; then echo "held.bin: $hs bytes, identical to the start of its source"; else echo "held.bin: $hs bytes, NOT a prefix"; fi
fi
sudo -u user bash -c "cd $RO && sha256sum --quiet -c $L/preexisting.sha256" && echo "Juan's files unchanged"
ro_umount
mkdir -p $R/journals; cp $JOURNAL $R/journals/$name.bin
russet mount $DEV $M --read-write=require --i-have-a-backup --passphrase-file $PASS --yes-i-typed-it=$NAME 2>&1 | tail -1; echo "read-write mount after the crash: exit ${PIPESTATUS[0]}"
findmnt $M > /dev/null && umount $M
s=$(date +%s); russet rollback $DEV; echo "rollback exit $? in $(( $(date +%s) - s )) s"
check $L/$name-check-rollback.txt; original
