# Deleting a large file

A capture on macOS 27.2.1 (26B131) and 26.6.2 (25G83) shows how APFS deletes a file whose removal is too large for one checkpoint. macOS moves the file's last name to the private directory, then removes its extents from the end of the file toward offset 0, 1,000 to 5,000 per commit, and removes the inode last. Every intermediate checkpoint passed `fsck_apfs -n -W` on both releases, and a writable mount of any of them finished the delete. A file of a few extents is deleted in one commit, as before. Both releases did the same, batch sizes aside. This answers the capture that [WRITE-DESIGN.md](../WRITE-DESIGN.md#open-descriptors-large-deletes-and-the-reaper) and issue #161 ask for.

The scripts are in [harness/experiments/large-delete/](../../harness/experiments/large-delete/), and its `results/` folder has each run's timeline and the census of every checkpoint.

## Method

Each layout starts from a raw image formatted by `newfs_apfs` with one plain volume:

| Layout | Image | The file |
|---|---|---|
| `contiguous` | 3 GiB | 2 GiB written front to back and synced with `F_FULLFSYNC`: 3 file extents |
| `fragmented` | 4.5 GiB | 2 GiB written into the holes left by filling the volume with about 144,000 files of 32 KiB and deleting every other one: about 60,700 file extents, almost all 32 KiB and apart from each other |
| `small` | 128 MiB | The same with 4 KiB files, about 28,800 of them, and a file of 60% of the space then free: 39 MB in about 6,300 file extents, with the volume left about 80% full |

Each layout's image is cloned twice and the file deleted on each clone, once closed and once held open read-write. The closed case unlinks the file, syncs the root directory with `F_FULLFSYNC`, idles 30 s and unmounts. The open case does the same, then reads and writes through the descriptor, closes it, syncs, idles 30 s and unmounts. A thread reads the newest checkpoint's xid from the backing file every 10 ms and clones the file (`cp -c`) when it changes. No run missed an xid: each clone's predecessor was the previous xid, and no clone held a later checkpoint than the one it was taken for.

In the guest, `probe spaceman`, `russet check`, `russet census` against the previous checkpoint and `fsck_apfs -n -W` examined every checkpoint. Then two intermediate clones of each case, the first taken during the delete and one from its middle, were mounted read-write for 20 s, synced and unmounted, and the result was compared with the case's final image.

## What each commit holds

For the fragmented file, closed, macOS 27 made 17 commits during the `unlink` call, which took 16.5 s (20.5 s and 15 commits on macOS 26). Held open, the same commits followed `close`, which returned at once.

| Commit | Catalog | Extent references | Volume |
|---|---|---|---|
| First | The directory entry goes, and `0x<inode>-dead` is added under private directory inode 3, with the layout of [open-unlink.md](open-unlink.md), even for the closed file. The parent's child count falls; the private directory's rises; both write generations advance. The inode's link count goes to 0. The last 5,000 file extents go, and the stream's `alloced_size` falls by their length. | The physical extent record of each removed block range goes | `num_files` falls by one. `alloc_count` falls and `total_blocks_freed` rises by the blocks freed |
| Each later batch | The next file extents toward offset 0 go, and `alloced_size` falls. Nothing else in the catalog changes | Same; a physical record that crosses the batch's lower boundary is split or shortened (in 4 or 5 of each run's batches) | `alloc_count` and `total_blocks_freed`, by that batch's blocks |
| Last | The private entry, the inode and its stream-id record go; the private directory's child count falls | None | Nothing; the file count fell in the first commit |

The stream's `size` stays at 2 GiB in every intermediate checkpoint, so the extents left cover only the start of the file: every byte from `alloced_size` to `size` reads as no extent at all. After the first commit, `alloced_size` is the only inode field that changes. The volume superblock, the extent-reference tree and the catalog always agree on the blocks freed so far.

Batches are bounded by extent count. Both releases removed 5,000 extents per commit for the first eleven batches, then 2,000 or 1,000 per commit below about 350 MB into the file, then the remainder:

| | Batches (file extents per commit) |
|---|---|
| macOS 27, closed | 11 × 5,000, 5 × 1,000, 828 |
| macOS 27, open | 35, 3 × 5,000, 15, 7 × 5,000, 2,000, 3,000, 5 × 1,000, 778 |
| macOS 26, closed | 11 × 5,000, 2 × 2,000, 1,000, 675 |
| macOS 26, open | 205, 3 × 5,000, 23, 8 × 5,000, 2 × 2,000, 1,000, 447 |

In the open cases the first, small batch shared its commit with the descriptor's write and sync. The capture does not show what started the other small batch, of 15 or 23 extents. The last batch shared its commit with the inode's removal on macOS 27 open and macOS 26 open; in the closed cases, and with the contiguous file, the inode went one commit after the last extents.

macOS releases the main free queue during the delete, so the queue stays small even though about 526,000 blocks were freed: its tree reached 58 nodes on macOS 27 and 56 on macOS 26, of a node limit of 512, and the checkpoint map listed at most 61 ephemeral objects. A batch queues about 5,000 entries, one per 32 KiB hole, and the queue releases them by the size rule of [free-queues.md](free-queues.md#the-main-queue) within one or two commits. The reaper stayed idle in every checkpoint: `nr_next_reap_id` 1, `nr_completed_id` 0, flags `NR_BHM_FLAG`, no reap list.

## The small volume

On the 128 MiB volume the delete took 3.2 s on macOS 27 and 3.9 s on macOS 26, closed, and both cases made the same commits. The first commit moved the name to the private entry and removed no extents. The next 27 commits on macOS 27, 29 on macOS 26, changed only the container superblock and the space manager: macOS was releasing the main free queue, which held the blocks of the fill files deleted before. Then seven commits removed the extents from the end, 1,000 per commit and the remainder last, and the next commit removed the inode.

The main queue's tree passed its node limit of 8 while the extents went: up to 11 nodes on macOS 27 and 13 on macOS 26, back to 6 or fewer after the last batch (14 nodes on macOS 27 in a later run). `fsck_apfs` passed those checkpoints too, and the checker reports such a queue as a note ([free-queues.md](free-queues.md#what-bounds-the-queues)).

## The contiguous file

Closed, the whole delete committed with the directory sync: one commit removed the name, the inode, its three file extents, their physical records and the stream-id record, as the [unlink census](census/unlink.md) shows for a small file. There was no private entry and no intermediate checkpoint.

Held open, the file followed [open-unlink.md](open-unlink.md) until it was closed. The next commit then removed the three extents and set `alloced_size` to 0, leaving the inode under the private directory with its size of 2 GiB, and the commit after it removed the inode, the private entry and the stream-id record. This held on both releases.

## What macOS accepts

`fsck_apfs -n -W` passed every checkpoint of every run, intermediate ones included. In 99 of them, across the two releases, an unlinked inode's stream is shorter than its size.

Before the change that accepts that state, `russet check` reported each of those 99 under invariant 7 ([checker.md](checker.md#the-invariants)): "stream has size 2147483648, beyond its extents'" `alloced_size`. On the small volume it also reported invariant 8 where the queue passed its node limit, in 6 checkpoints per case on macOS 27 and 3 on macOS 26. It found nothing in any other checkpoint. `fixtures/out/large-delete-26` and `large-delete-27` keep two of the small volume's checkpoints, one with 4,376 extents left and one with none.

A writable mount finished every delete it was given. Each recovery mount started from a checkpoint with the private entry and some or none of the extents left; after it, the private entry, inode, stream-id record and the remaining extents and physical records were gone, and the volume's file count, allocation count and `total_blocks_freed` equalled those of the case's own final image. The recovered images from the open cases differ from the final ones in `.fseventsd` only: the recovery mount, starting from an unclean checkpoint, replaced the event logs. `fsck_apfs` and `russet check` found nothing in any recovered image.

| Recovery started at | macOS 27 | macOS 26 |
|---|---|---|
| Contiguous, open: no extents left | finished | finished |
| Fragmented, closed: first batch committed | finished | finished |
| Fragmented, closed: middle of the delete | finished | finished |
| Fragmented, open: first batch committed | finished | finished |
| Fragmented, open: middle of the delete | finished | finished |
| Small, closed and open: name moved, no extents removed | finished | finished |
| Small, closed and open: queue release under way, no extents removed | finished | finished |

## For a writer

A writer may carry a large delete across commits in the state macOS writes:

1. In the first commit, move the last name to `0x<inode>-dead` under the private directory, set the link count to 0, lower the volume's file count, and remove any number of the file's last extents, none included.
2. In each later commit, remove further extents from the end, with their physical records or reference counts, lowering `alloced_size` to the remaining extents' length and the volume's allocation count by the blocks freed. Split a physical record at a batch's boundary where needed. Leave `size` alone.
3. When no extent is left, remove the private entry, the inode, its attributes and its stream-id record.

Each of those checkpoints is one that both releases accepted from macOS itself and could finish on a writable mount. A checker must accept an inode with link count 0 under the private directory whose stream's size runs past its extents. The capture covered regular files with one data stream and no attributes, clones or hard links.
