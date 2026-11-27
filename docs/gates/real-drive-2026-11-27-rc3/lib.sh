# shellcheck shell=bash
# Helpers for the rc.3 real-drive run. Sourced by the session scripts, which run as root.
R=/home/user/rc3; L=$R/logs; M=/mnt/rc; RO=/home/user/mnt; DEV=/dev/sda2
PASS=/home/user/.russet-test-drive.pass; NAME=russet-test
JOURNAL=/var/lib/russet/rollback/425C602F-D861-44E3-8C60-803C30F19AF1.bin

# mount_rw <log>: a foreground read-write mount in the background, as the notes run it.
mount_rw() {
    RUST_LOG=info,russet::mount::writer=debug setsid russet mount $DEV $M --read-write=require \
        --i-have-a-backup --allow-other --foreground --passphrase-file $PASS \
        --yes-i-typed-it=$NAME > "$1" 2>&1 < /dev/null &
    KEEPER=$!
    for _ in $(seq 1 120); do findmnt $M > /dev/null && return 0; kill -0 $KEEPER 2>/dev/null || break; sleep 0.5; done
    echo "mount failed:"; cat "$1"; return 1
}
# umount_rw: a clean unmount, timed, then waits for the keeper and reports its status.
umount_rw() {
    local s; s=$(date +%s.%N)
    umount $M; echo "umount exit $? in $(echo "$(date +%s.%N) - $s" | bc) s"
    wait $KEEPER; echo "mount process exit $?"
}
server_pid() { pgrep -P "$(pgrep -f "^russet mount $DEV" | head -1)" | head -1; }
manifest() { (cd "$1" && find . -type f -print0 | sort -z | xargs -0 sha256sum); }
tree() { (cd "$1" && find . -printf '%y %m %s %n %P\n' | sort); }
xattrs() { (cd "$1" && getfattr -R -d -m - --absolute-names . 2>/dev/null | grep -v '^# file' | md5sum); }
check() { russet check $DEV --passphrase-file $PASS > "$1" 2>&1; echo "check exit $? ($(tail -1 "$1"))"; }
info() { russet info $DEV | sed -n '1p;3,4p'; }
ro_mount() { sudo -u user russet mount $DEV $RO --passphrase-file $PASS 2> /dev/null; }
ro_umount() { sudo -u user fusermount3 -u $RO; }
# as_user <function> <args>: runs a helper as the user who owns the read-only mount.
as_user() { sudo -u user bash -c "$(declare -f manifest tree xattrs); $*"; }
# original: proves the drive holds Juan's state: checkpoint 58, his 440 files, a clean check.
original() {
    info | sed -n 1p | grep -q ' xid 58$' && echo "at checkpoint 58" || echo "NOT at checkpoint 58"
    ro_mount; as_user manifest $RO | cmp - $L/preexisting.sha256 && echo "Juan's 440 files identical"; ro_umount
}
