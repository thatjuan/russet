# Creation under a set-group-ID directory

The run for [#208](https://github.com/thatjuan/russet/issues/208) created a regular file, subdirectory, FIFO and symlink under a directory with group 12345 and mode `2755`. On spider the creator had uid and gid 1000 and no supplemental groups. The macOS VMs replayed the same creations on a copy of `plain-ci` with ownership enabled and a root creator. A directory with a different group and mode `0755` was the control.

| System | New group under `2755` | New subdirectory mode | New group under `0755` |
|---|---:|---:|---|
| Linux on spider | 12345 | `2755` | Creator's group |
| macOS 26.6.2 and 27.2.1 | 12345 | `0755` | Parent's group |

On Linux the parent supplies the group under `S_ISGID` and the bit itself only to new directories. russet stores that group with `--owner=disk`. With mounter ownership, the fixed group reported for every inode already gives each child its parent's visible group. The macOS replay helper adds the Linux mode bit after `mkdir` so descendants of the replayed directory exercise inheritance too.
