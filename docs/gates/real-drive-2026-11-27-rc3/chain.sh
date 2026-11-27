#!/bin/bash
# chain.sh <cycles>: rolls the cycle sessions back newest first, putting each cycle's
# saved rollback file in place, then proves the drive is as Juan left it. Run as root.
set -u; . /home/user/rc3/lib.sh; cd $R
for c in $(seq $1 -1 1); do
    cp journals/cycle$c.bin $JOURNAL
    s=$(date +%s); out=$(russet rollback $DEV 2>&1); rc=$?
    echo "cycle $c: $out, exit $rc in $(( $(date +%s) - s )) s; $(info | sed -n 1p | grep -o 'xid [0-9]*')"
    [ $rc = 0 ] || exit 1
done
check $L/61-final-check.txt; original
