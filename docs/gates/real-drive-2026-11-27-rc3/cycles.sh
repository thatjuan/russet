#!/bin/bash
# cycles.sh <cycles> <seconds of work per cycle>
# Each cycle: a read-write mount; a check that the tree is as the last cycle left it;
# batches of seeded random creates, overwrites, appends, truncates, renames (some over
# existing files), editor-style saves, links, xattrs and deletes until the time is up;
# a clean umount, `russet check`, and a read-only remount compared with the live tree.
# Each cycle's rollback file is kept in journals/ for the rollback chain. Run as root.
set -u; . /home/user/rc3/lib.sh; cd $R
cycles=$1 work=$2; W=$M/work; mkdir -p journals
pick() { find $W -type f | sort | shuf -n "$1" --random-source=<(yes "$seed"); }
batch() {
    local b=$1 d f i n=0
    d=$W/c${c}b$b; mkdir -p $d
    for f in $(find src-b/docs -type f | sort | shuf -n 150 --random-source=<(yes "$seed$b")); do cp $f $d/$((n=n+1)).dat; done
    for i in 1 2; do head -c $(( (RANDOM % 96 + 32) * 1048576 )) /dev/urandom > $d/big$i.bin; done
    for f in $(pick 30); do dd if=/dev/urandom of=$f bs=4096 count=$((RANDOM % 64 + 1)) seek=$((RANDOM % 64)) conv=notrunc status=none; done
    for f in $(pick 20); do head -c $((RANDOM * 4)) /dev/urandom >> $f; done
    for f in $(pick 10); do truncate -s $(( $(stat -c %s $f) / 2 )) $f; done
    for f in $(pick 30); do mv $f $d/mv-$((n=n+1))-$(basename $f); done
    set -- $(pick 10); while [ $# -ge 2 ]; do mv -f $1 $2; shift 2; done
    for f in $(pick 10); do head -c $((RANDOM * 2)) /dev/urandom > $f.tmp && mv $f.tmp $f; done
    for f in $(pick 5); do ln $f $f.link-$c-$b 2>/dev/null; ln -s $(basename $f) $f.sym-$c-$b 2>/dev/null; done
    for f in $(pick 30); do setfattr -n user.c$c -v "cycle $c batch $b" $f; done
    for f in $(pick 2); do head -c 6000 /dev/urandom | xxd -p | tr -d '\n' | sed 's/^/0x/' | xargs -I{} setfattr -n user.big$c -v {} $f; done
    for f in $(pick 40); do getfattr -n user.c$c $f > /dev/null 2>&1 && setfattr -x user.c$c $f; done
    for f in $(pick 100); do rm -f $f; done
    [ $((b % 5)) = 0 ] && rm -rf "$(find $W -mindepth 1 -maxdepth 1 -type d | sort | shuf -n 1 --random-source=<(yes "$seed$b"))"
    return 0
}
for c in $(seq 1 $cycles); do
    seed=cycle$c; RANDOM=$c
    mount_rw $L/30-cycle$c-mount.log || exit 1
    mkdir -p $W
    if [ $c -gt 1 ]; then manifest $W | cmp -s - $L/cycle$((c-1)).sha256 && echo "cycle $c: tree as cycle $((c-1)) left it" || echo "cycle $c: TREE CHANGED BETWEEN CYCLES"; fi
    s=$(date +%s); b=0; errors=0
    while [ $(( $(date +%s) - s )) -lt $work ]; do b=$((b+1)); batch $b 2>> $L/30-cycle$c-errors.txt || errors=$((errors+1)); done
    sync -f $W
    manifest $W > $L/cycle$c.sha256; tree $W > $L/cycle$c.tree; xattrs $W > $L/cycle$c.xattr
    echo "cycle $c: $b batches in $(( $(date +%s) - s )) s, $(wc -l < $L/cycle$c.sha256) files, $(du -sh $W | cut -f1), $(grep -c 'committed checkpoint' $L/30-cycle$c-mount.log) commits, $(wc -l < $L/30-cycle$c-errors.txt) error lines"
    umount_rw | tr '\n' ' '; echo
    cp $JOURNAL journals/cycle$c.bin; echo "cycle $c: rollback file $(du -h journals/cycle$c.bin | cut -f1)"
    check $L/31-cycle$c-check.txt; info | sed -n 1p
    ro_mount
    as_user manifest $RO/work | cmp -s - $L/cycle$c.sha256 && echo -n "contents persisted; " || echo -n "CONTENTS DIFFER; "
    as_user tree $RO/work | cmp -s - $L/cycle$c.tree && echo -n "tree persisted; " || echo -n "TREE DIFFERS; "
    as_user xattrs $RO/work | cmp -s - $L/cycle$c.xattr && echo "xattrs persisted" || echo "XATTRS DIFFER"
    sudo -u user bash -c "cd $RO && sha256sum --quiet -c $L/preexisting.sha256" && echo "cycle $c: Juan's files unchanged"
    ro_umount
done
