# Census of macOS's writes

What macOS 27.2.1 (26B131) and 26.6.2 (25G83) write for each operation, record by record and field by field. This is the reference russet's writer is compared with (`russet census --compare`). Made on 2026-11-24, for the unlinks of special files on 2026-11-25, for the linked renames, re-linking and streamed attribute changes on 2026-11-26, for document ids on 2026-11-26, and for the special files on an encrypted volume on 2026-11-26, with `harness/census.sh` and written by `harness/census-pages.py`.

Each operation starts from the same baseline in a fresh 40 MiB container formatted by `newfs_apfs`: `a/file` ("hello\n", attribute `user.x`), `a/empty`, `a/link`, `a/dir/`, `b/`, and `.fseventsd/no_log`, which keeps macOS from logging events on the volume. The image is copied after the baseline is unmounted and again after the operation. The open-unlink census also copies the checkpoint before the last close. The harness checks each copy with `fsck_apfs -n -W`, and `russet census` lists the changes. [noop](noop.md) mounts and unmounts with no operation, and the other pages set apart what it also shows. See section 2 of the [write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation).

macOS 26 and macOS 27 wrote the same catalog and document-id changes. Addresses, xids, times and container or space-manager counters can differ.

| Operation | What it does | Differs from the note |
|---|---|---|
| [noop](noop.md) | `mount and unmount, nothing else` | `modified_by` is stamped at every mount |
| [create](create.md) | `: > a/new` |  |
| [mkdir](mkdir.md) | `mkdir a/newdir` |  |
| [symlink](symlink.md) | `ln -s file a/newlink` |  |
| [write-1](write-1.md) | `1 byte at offset 0 of a/empty` | the write counter moves per call |
| [write-4k](write-4k.md) | `4096 bytes at offset 0 of a/empty` | the write counter moves per call |
| [write-1m](write-1m.md) | `1 MiB at offset 0 of a/empty` |  |
| [truncate](truncate.md) | `truncate a/file to 2 bytes` | the extent stays for a cut inside the last block |
| [setxattr-small](setxattr-small.md) | `user.small = "s" on a/file (embedded)` |  |
| [setxattr-large](setxattr-large.md) | `user.large = 8 KiB on a/file (a data stream)` | flag 0x10; no stream-id record; the private directory changes |
| [removexattr](removexattr.md) | `remove user.x from a/file` |  |
| [chmod](chmod.md) | `chmod 600 a/file` | the write counter stays |
| [utimens](utimens.md) | `touch -t 200001020304.05 a/file (atime and mtime)` | the write counter stays; the creation time follows the mtime |
| [rename-within](rename-within.md) | `mv a/file a/renamed` |  |
| [rename-across](rename-across.md) | `mv a/file b/file` |  |
| [rename-over](rename-over.md) | `mv a/file a/empty (replacing it)` | the target's entry is rewritten in place; the private directory changes |
| [unlink](unlink.md) | `rm a/file` | the freed block is queued |
| [unlink-linked](unlink-linked.md) | `rm a/file, which has a second link, b/twin` | |
| [rmdir](rmdir.md) | `rmdir a/dir` |  |
| [link](link.md) | `ln a/file b/hardlink` |  |
| [unlink-fifo](unlink-fifo.md) | `rm a/fifo, a FIFO` | not in the note; `num_other_fsobjects` drops |
| [unlink-socket](unlink-socket.md) | `rm a/socket, a Unix-domain socket` | not in the note; `num_other_fsobjects` drops |
| [unlink-chardev](unlink-chardev.md) | `rm a/chardev, a character device node 3, 2` | not in the note; the device field goes with the inode |
| [unlink-blockdev](unlink-blockdev.md) | `rm a/blockdev, a block device node 1, 5` | not in the note; the device field goes with the inode |
| [compressed-append-lzvn](compressed-append-lzvn.md) | `append 1 byte to a/inline and a/fork, LZVN-compressed` | not in the note; both rewritten as ordinary files |
| [compressed-append-zlib](compressed-append-zlib.md) | `append 1 byte to a/inline and a/fork, zlib-compressed` | not in the note; both rewritten as ordinary files |
| [compressed-open-lzvn](compressed-open-lzvn.md) | `open a/inline and a/fork for writing and close them` | macOS rewrites both; russet keeps them compressed |
| [compressed-truncate-same-lzvn](compressed-truncate-same-lzvn.md) | `truncate a/inline and a/fork to their sizes` | macOS rewrites both; russet keeps them compressed |
| [compressed-truncate-zero-lzvn](compressed-truncate-zero-lzvn.md) | `truncate a/inline and a/fork to 0, LZVN` | the inode keeps an empty data stream and a stream-id record |
| [compressed-truncate-zero-zlib](compressed-truncate-zero-zlib.md) | `truncate a/inline and a/fork to 0, zlib` | the inode keeps an empty data stream and a stream-id record |
| [rename-link-primary](rename-link-primary.md) | `mv a/file a/moved, a/file having a second link, b/twin` | not in the note; the sibling link follows the entry |
| [rename-link-other](rename-link-other.md) | `mv b/twin b/moved, the second link of a/file` | not in the note; the inode's name stays with the primary entry |
| [rename-over-linked](rename-over-linked.md) | `mv a/empty b/twin, replacing the second link of a/file` | not in the note; the target loses one link |
| [relink](relink.md) | `ln a/file b/again, after b/twin was linked and removed` | not in the note; one fresh sibling id |
| [setxattr-replace-large](setxattr-replace-large.md) | `replace an 8 KiB user.large on a/file with 12 KiB` | not in the note; a fresh stream replaces the old |
| [setxattr-embedded-large](setxattr-embedded-large.md) | `replace the embedded user.x on a/file with 8 KiB` | not in the note; the record becomes a stream |
| [removexattr-large](removexattr-large.md) | `remove an 8 KiB user.large from a/file` | not in the note; the stream's blocks are freed |
| [write-cloned](write-cloned.md) | `1 byte at offset 0 of a/clone, a clone of a/file` | no physical extent is re-counted; the new extent's owner is the inode |
| [enc-create](enc-create.md) | `: > a/new, on an encrypted volume` | as create; `default_protection_class` 3 |
| [enc-mkfifo](enc-mkfifo.md) | `mkfifo a/newfifo, on an encrypted volume` | as mkfifo |
| [enc-mknod-chardev](enc-mknod-chardev.md) | `mknod a/newchar c 3 2, on an encrypted volume` | as mknod-chardev |
| [enc-mknod-blockdev](enc-mknod-blockdev.md) | `mknod a/newblock b 1 5, on an encrypted volume` | as mknod-blockdev |
| [enc-socket](enc-socket.md) | `bind a Unix-domain socket at a/newsocket, on an encrypted volume` | as socket |
| [enc-unlink-fifo](enc-unlink-fifo.md) | `rm a/fifo, a FIFO, on an encrypted volume` | as unlink-fifo |
| [enc-docid-set](enc-docid-set.md) | `chflags UF_TRACKED a/file, on an encrypted volume` | as docid-set; the index is encrypted |
| [enc-docid-rename-over](enc-docid-rename-over.md) | `mv a/new a/file, a/file having a document id, on an encrypted volume` | as docid-rename-over |
| [enc-docid-rename-linked](enc-docid-rename-linked.md) | `as docid-rename-linked, on an encrypted volume` | as docid-rename-linked |
| [enc-docid-unlink](enc-docid-unlink.md) | `rm a/file, which has a document id, on an encrypted volume` | as docid-unlink |
| [docid-set](docid-set.md) | `chflags UF_TRACKED a/file, which gives it a document id` | not in the note; the document-id index is created |
| [docid-two](docid-two.md) | `chflags UF_TRACKED a/empty, a/file having a document id already` | not in the note; the index gains a record |
| [docid-unlink](docid-unlink.md) | `rm a/file, which has a document id` | not in the note; the record goes with the inode |
| [docid-rename-over](docid-rename-over.md) | `mv a/new a/file, replacing a/file, which has a document id` | not in the note; the source takes the id |
| [docid-rename-source](docid-rename-source.md) | `mv a/file a/empty, a/file having a document id` | not in the note; the source keeps its id |
| [docid-rename-both](docid-rename-both.md) | `mv a/file a/empty, both having document ids` | not in the note; the target's id goes with it |
| [docid-rename-both-linked](docid-rename-both-linked.md), [encrypted](enc-docid-rename-both-linked.md) | Replace a tracked file with another while `b/twin` still names the target | both inodes keep their ids |
| [docid-rename-dir](docid-rename-dir.md), [encrypted](enc-docid-rename-dir.md) | Replace an untracked directory with a tracked directory | the source keeps its id |
| [docid-rename-dir-over](docid-rename-dir-over.md), [encrypted](enc-docid-rename-dir-over.md) | Replace a tracked directory with an untracked directory | the source takes the target's id |
| [docid-rename-dir-both](docid-rename-dir-both.md), [encrypted](enc-docid-rename-dir-both.md) | Replace a tracked directory with another tracked directory | the target's id goes with it |
| [docid-rename-dir-within](docid-rename-dir-within.md), [encrypted](enc-docid-rename-dir-within.md) | Move a tracked directory to an unused name | the directory keeps its id |
| [docid-unlink-linked](docid-unlink-linked.md), [encrypted](enc-docid-unlink-linked.md) | Unlink one name of a tracked file with two links | the inode keeps its id |
| [docid-unlink-open](docid-unlink-open.md), [encrypted](enc-docid-unlink-open.md) | Unlink a tracked file while a descriptor holds it open | the id goes at unlink and the inode goes at close |
| [docid-rename-linked](docid-rename-linked.md) | `mv a/new a/file, a/file having a document id and a second link, b/twin` | not in the note; the surviving target gives up its id |
| [docid-rename-open](docid-rename-open.md) | `mv a/new a/file, a/file having a document id and held open` | not in the note; as docid-rename-over once closed |
| [docid-swap](docid-swap.md) | `renamex_np(a/new, a/file, RENAME_SWAP), a/file having a document id` | not in the note; the id stays with the name |
| [docid-replace](docid-replace.md) | `NSFileManager replaceItemAtURL a/file with a/new, a/file having a document id` | not in the note; as docid-rename-over, attributes copied |

## Hard links to special nodes

On macOS 27 and 26, the first extra link to a FIFO, socket, character device or block device uses the same sibling records as a [regular file](link.md). The original and new directory entries each carry a sibling-id field with flag `XF_DO_NOT_COPY`. Their sibling links hold the exact parent and name, and their sibling maps both point to the one inode. The new entry carries the node's type. The inode's link count goes from 1 to 2, with the original name still primary. A device keeps its `INO_EXT_TYPE_RDEV` field and flags, `02 00 00 03` for character device 3,2 and `05 00 00 01` for block device 1,5.

Removing the original name removes its sibling link and map. The inode's primary name and parent follow the surviving name, which keeps its sibling records at one link. Renaming the primary name preserves its sibling id and updates the sibling link and inode name. The volume counts the inode once in `num_other_fsobjects` until the last unlink, which removes the inode and the final sibling records and decrements the count.

The plain and encrypted captures on 2026-11-26 agree on these catalog changes. Seven encrypted cases began with different checksum and free-queue counters on the two releases. In each case the changes to those counters agree. Both states of every capture passed `fsck_apfs -n -W -l` and `russet check`.

| Node | Link | Unlink original name | Unlink last name | Rename primary name |
|---|---|---|---|---|
| FIFO | [Plain](link-fifo.md), [encrypted](enc-link-fifo.md) | [Plain](unlink-linked-fifo.md), [encrypted](enc-unlink-linked-fifo.md) | [Plain](unlink-last-fifo.md), [encrypted](enc-unlink-last-fifo.md) | [Plain](rename-link-fifo.md), [encrypted](enc-rename-link-fifo.md) |
| Socket | [Plain](link-socket.md), [encrypted](enc-link-socket.md) | [Plain](unlink-linked-socket.md), [encrypted](enc-unlink-linked-socket.md) | [Plain](unlink-last-socket.md), [encrypted](enc-unlink-last-socket.md) | [Plain](rename-link-socket.md), [encrypted](enc-rename-link-socket.md) |
| Character device | [Plain](link-chardev.md), [encrypted](enc-link-chardev.md) | [Plain](unlink-linked-chardev.md), [encrypted](enc-unlink-linked-chardev.md) | [Plain](unlink-last-chardev.md), [encrypted](enc-unlink-last-chardev.md) | [Plain](rename-link-chardev.md), [encrypted](enc-rename-link-chardev.md) |
| Block device | [Plain](link-blockdev.md), [encrypted](enc-link-blockdev.md) | [Plain](unlink-linked-blockdev.md), [encrypted](enc-unlink-linked-blockdev.md) | [Plain](unlink-last-blockdev.md), [encrypted](enc-unlink-last-blockdev.md) | [Plain](rename-link-blockdev.md), [encrypted](enc-rename-link-blockdev.md) |

### Russet comparison of special-node links

`harness/census-russet.sh` replayed each operation on a copy of the macOS baseline. The catalog, sibling records and volume object counts matched all 64 captures. Every russet image passed the full checker.

`russet census --compare` reported the writer stamps in `modified_by`, the container's checksum count and the space manager's free-block and main-queue counts. russet releases eligible queue entries in its commit. macOS makes a second commit on unmount. [Commit order](../commit.md), [unlink comparison](unlink-chardev.md#against-russets-writer).

## A directory's link count

macOS 27.2.1 and 26.6.2 report a directory's `st_nlink` on APFS as its number of entries plus two, files and symlinks counted with subdirectories: three files give 5, two files and two subdirectories 6, and an empty directory 2. Both releases gave the same answers before and after a remount, and after a subdirectory was renamed from one directory into another the source went down by one and the destination up by one. That is the inode's `nchildren` plus two, which the catalog stores, so the count needs no walk of the directory. [harness/experiments/dir-nlink/](../../../harness/experiments/dir-nlink/) made the directories and recorded `lstat` and `stat -f %l`, in its `results/`.

russet's mount reports the same, read-only and read-write (#185). It used to report 1, so that tools such as `find` would not rely on the count. The macOS count is never below two plus the number of subdirectories, so GNU find's leaf optimisation, which stops looking for subdirectories once it has seen `st_nlink - 2` of them, still visits every one. `du` and `rsync` use only files' link counts. pjdfstest's `rename/24.t`, which expects a directory's count to follow a subdirectory moved between parents, passes.
