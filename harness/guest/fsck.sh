#!/bin/bash
# fsck.sh <device>: check a container (or one volume) without repairing, warnings fatal.
# Prints fsck_apfs's output and exits with its status.
#
# An encrypted volume is checked with the key the kernel holds once it is unlocked
# (diskutil apfs unlockVolume, with or without -nomount); a locked one makes fsck_apfs fail
# with "failed to enable crypto I/O mode". Never add -F: on macOS 27.2.1 and 26.6.2 it makes
# fsck_apfs check the container's device as the volume, read the encrypted catalog without
# its key and report the volume corrupt.
set -euo pipefail
[[ $# -eq 1 ]] || { echo "usage: fsck.sh <device>" >&2; exit 2; }
dev=${1#/dev/}
exec fsck_apfs -n -W -l "/dev/$dev" 2>&1
