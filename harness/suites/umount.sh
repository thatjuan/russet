#!/bin/sh
# umount.sh <umount arguments...>: fstests's UMOUNT_PROG in the suites image. A russet
# mount, named by its image or its mount point, goes through `russet unmount`, which waits
# for the last commit; a plain umount does not, and the next mount then finds the image
# still held. Anything else goes to umount.
for last; do :; done
dir=$(findmnt -nfo TARGET -S "$last" 2>/dev/null || findmnt -nfo TARGET -M "$last" 2>/dev/null)
case $(findmnt -nfo FSTYPE -M "$dir" 2>/dev/null) in
fuse | fuse.russet) exec /usr/local/bin/russet unmount "$dir" ;;
esac
exec umount "$@"
