#!/bin/bash
# fsck.sh <device>: check a container (or one volume) without repairing, warnings fatal.
# Adds -F when the container holds an unlocked encrypted volume, so that it is checked too.
# Prints fsck_apfs's output and exits with its status.
set -euo pipefail
[[ $# -eq 1 ]] || { echo "usage: fsck.sh <device>" >&2; exit 2; }
dev=${1#/dev/}
flags=(-n -W -l)
diskutil apfs list "${dev%s[0-9]*}" | grep -q 'FileVault: *Yes (Unlocked)' && flags+=(-F)
exec fsck_apfs "${flags[@]}" "/dev/$dev" 2>&1
