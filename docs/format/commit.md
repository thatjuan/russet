# How macOS writes a checkpoint

This page records the order in which macOS 27.2.1 (26B131) and macOS 26.6.2 (25G83) write and flush one commit, when they write block 0, and how the two checkpoint rings advance and wrap. It answers questions 1 and 9 of the container-layer note ([research/notes/write/02-container-layer.md](../../research/notes/write/02-container-layer.md)) for those releases. A later capture (#167) produced checkpoint maps of several blocks; [Checkpoints with more than one map block](#checkpoints-with-more-than-one-map-block) describes them. Both releases behaved identically in every respect measured here.

The scripts are in [harness/experiments/commit-order/](../../harness/experiments/commit-order/), and their summaries in its `results/` folder: `<vm>-plain` for the run without a tracer and `<vm>-trace` for the run with one.

## Method

In each VM, `guest.py` made a 40 MiB raw file, attached it without mounting, formatted it with `newfs_apfs -v Vol` (one container at byte 0, one case-insensitive volume), and mounted the volume read-write. It then wrote thirty files of a few bytes each, calling `F_FULLFSYNC` on each, then unmounted and detached. After every step it cloned the backing file with `cp -c`; each clone is the image a crash at that moment would leave. The whole run was repeated with `fs_usage -w` running as root, which logs every block read, write and trim on the container's devices with its block address and length, and every `fcntl(F_FULLFSYNC)` the disk-image helper makes on the backing file. The helper issues that call whenever the kernel sends the disk a cache flush, so each one marks a flush point of the commit.

`analyze.py` reads every clone with russet's `probe` (in `harness/probe/`) and with `russet info`, and lists the blocks that changed between consecutive clones.

The container on both releases: an 8-block descriptor ring at block 1, a 124-block data ring at block 9, a 16-block internal-pool bitmap ring at block 133 and a 6-block internal pool at block 149.

## One `F_FULLFSYNC` is one commit

Each `F_FULLFSYNC` produced exactly one transaction, xid 3 for the first file to xid 32 for the thirtieth, and returned only after the commit's second flush. No other commit happened during the run: the copies between steps show nothing written outside the fsync calls.

Mounting wrote nothing. The clone taken after the mount is byte-identical to the one taken after `newfs_apfs`, and the trace shows only reads. Unmounting made two commits, xid 33 with the pending changes and xid 34, which wrote only the volume superblock and the two object-map blocks above it (the unmount time and the `apfs_modified_by` entry), and then wrote block 0.

## The order of writes and flushes

Every one of the thirty commits wrote its blocks in this order, on both releases. Writes inside one group were issued back to back and coalesced where adjacent; the flushes are the only barriers.

| # | What | Blocks in step 04 (xid 6) |
|---|---|---|
| 1 | The file's data, written by the fsync before any metadata | 190 |
| 2 | The new chunk-info block and chunk bitmap, a pair of internal-pool blocks | 153–154 |
| 3 | New copies of the changed tree nodes, the volume superblock and the object maps: extent-reference root, file-system tree nodes, the volume's object map and its root, the volume superblock, the container's object map and its root | 191–197 |
| 4 | The ephemeral objects in the next data-ring slots: space manager, reaper, the internal-pool and main free-queue roots | 27–30 |
| 5 | The checkpoint map in the next descriptor slot | 3 |
| 6 | The next slot of the internal-pool bitmap ring | 138 |
| 7 | **Flush** | |
| 8 | The container superblock in the descriptor slot after the map | 4 |
| 9 | **Flush**; `F_FULLFSYNC` returns | |

Groups 1 to 6 always came in this order, but nothing between them is a barrier, so a crash may leave any subset of them on the disk. Only the two flushes order anything. The superblock is the only block written between them.

Every commit from step 03 on began by trimming (`TrimExtent`) the internal-pool pair it was about to reuse, and then wrote the new chunk-info pair into it: in step 04, blocks 153–154 are trimmed and then rewritten. The first commit trimmed a pair after writing everything else, and the second trimmed nothing. Trimming is an optimisation of macOS's and plays no part in the commit's correctness.

At unmount the trace shows: commit 33 as above, ending with its two flushes; commit 34, the same shape with fewer blocks, ending with its two flushes; then block 0, then a third flush. Detaching flushed once more and wrote nothing.

## Block 0

Block 0 was written only at unmount, after the last commit's superblock had been flushed, and was flushed itself. Through all thirty commits it still held the superblock of xid 2, written by `newfs_apfs`. A crash at any point of a mount therefore leaves block 0 one or more transactions behind the newest checkpoint, and a reader must find the newest checkpoint in the descriptor ring, as russet's reader does; `russet info` opened every clone at the commit's xid.

At unmount, block 0 equals the newest superblock byte for byte except `o_cksum` and `nx_counters[0]` (the count of checksums computed, `NX_CNTR_OBJ_CKSUM_SET`), which is 3 higher in block 0: 512 against 509, on both releases. The fixtures show the same difference.

## The rings

Every checkpoint used two descriptor blocks, the map and then the superblock, and four data blocks, one per ephemeral object. A volume created by `newfs_apfs` on a bare container has no reap list, so there are four ephemeral objects, not the fixtures' five (`hdiutil`'s volume deletion left those a reap list).

- Each checkpoint begins where the previous one ended: `nx_xp_desc_index` and `nx_xp_data_index` equal the previous checkpoint's `next`, and `next` is `index + len` taken modulo the ring's size.
- The 8-block descriptor ring holds four checkpoints. With two blocks each, starting at slot 0, a checkpoint never straddles its end.
- The data ring wraps, and a checkpoint's objects do straddle its end. In both VMs the checkpoint of xid 32 (step 30) has `nx_xp_data_index` 122, `nx_xp_data_len` 4 and `nx_xp_data_next` 2: the space manager and reaper are at slots 122 and 123 (blocks 131 and 132), and the two free-queue roots at slots 0 and 1 (blocks 9 and 10). macOS does not skip ahead to keep a checkpoint's objects contiguous, and `index + len` exceeds the ring's size. The map lists the four objects in the same order as always, with their split addresses.
- With four blocks per checkpoint, the 124-block data ring wraps on the thirty-first checkpoint written by the mount, here xid 32. The container-layer note's estimate of about 25 assumed five objects.

Of the four checkpoints in the descriptor ring, the oldest was unusable in every clone from step 02 on: its space manager names a chunk-info block that a later commit has overwritten. Each commit writes its chunk-info pair to the internal-pool pair after the one its predecessor used (149–150, 151–152, 153–154, then 149–150 again), so the pair named by checkpoint N is overwritten by checkpoint N+3, and the ring always holds three usable checkpoints. Every checkpoint in every clone was otherwise complete: its map and every object it names verify and carry its xid. No clone holds a superblock whose map or ephemeral objects are missing, which is what the order above guarantees once the first flush has returned.

## Checkpoints with more than one map block

A map block holds 101 mappings: 4,096 bytes less the 40-byte header, at 40 bytes each. A one-volume container has four ephemeral objects (five with a reap list), and the commit-order and scale experiments (#48, #51) never needed a second block. Every node of the free queues is an ephemeral object too, though, and a main queue of more than about 97 nodes needs one. The experiment in [harness/experiments/checkpoint-map/](../../harness/experiments/checkpoint-map/) grows one: on a 4 GiB container (main-queue node limit 512, a 48-slot descriptor ring) it creates 70,000 files of one block, then deletes every other one as fast as it can, so that each deleted block is a queue entry of its own, and clones the backing file at every checkpoint.

| | macOS 27.2.1 | macOS 26.6.2 |
|---|---|---|
| Checkpoints captured | 82 | 145 |
| With two or three map blocks | 35 | 72 |
| Most ephemeral objects, map blocks | 245, 3 | 262, 3 |
| Most main-queue nodes | 242 | 259 |
| Checkpoints whose descriptors wrap past the ring's end | none | 7 |

Every one of those checkpoints has the same layout:

- The map blocks take consecutive descriptor slots from `nx_xp_desc_index`, and the superblock the slot after the last of them, so `nx_xp_desc_len` is the number of map blocks plus one.
- Each map block but the last holds 101 mappings and has `cpm_flags` 0. The last holds the rest and has `CHECKPOINT_MAP_LAST`. At exactly 202 objects macOS 27 wrote two full blocks, the second flagged, and no empty third.
- Slots are taken modulo the ring's size, as the data ring's are: on macOS 26, xid 456 has its map in slots 46, 47 and 0 and its superblock in slot 1.
- The number of map blocks follows the count from one checkpoint to the next, up and down; a checkpoint after the queue had been released went back to one block.

`fsck_apfs -n -W` passed every checkpoint of both runs, `russet check` found nothing in any of them, and a writable mount of the first checkpoint with three map blocks went on normally on both releases. On a 2 GiB container (node limit 231, a 24-slot ring) with 36,000 files, macOS 27 and 26 both kept the queue at 97 nodes or fewer, so no checkpoint needed a second block.

## A commit cut short before its flush

A checkpoint's map blocks go into the descriptor ring before the first flush, and its superblock after it. When consecutive checkpoints take different numbers of descriptor slots, a new checkpoint's map blocks can land on the slots of more than one older checkpoint, overwriting the map of one whose superblock stays in the ring. A crash before the flush can leave any subset of those map blocks written, or one of them torn.

To see what macOS makes of that, the checkpoint-map experiment (`partial_states` in its `guest.py`) takes pairs of consecutive checkpoints N and N+1 from its own run in which N+1 has more than one map block or another number of descriptor slots than N. It copies into a clone of N some of the map blocks N+1 wrote (every non-empty subset, with and without N+1's ephemeral objects in the data ring), or one of them torn after 512 or 3,584 bytes with the rest of the block as it was, and runs `fsck_apfs -n -W` on the result. It never copies N+1's superblock, which macOS writes after the flush.

| States of macOS's own commits | macOS 26.6.2 | macOS 27.2.1 |
|---|---|---|
| Subsets of the map blocks written | 16, of which 4 fail `fsck_apfs` | 14, none of which fails |
| One map block torn | 8, of which 7 fail | 10, of which 5 fail |
| Failed states that mount read-only | all | all |

The failures name an older checkpoint whose superblock is still in the ring, never the earlier state's own checkpoint. With subsets, it is "checkpoint 5 (xid 435) checkpoint map is invalid", after N+1's map overwrote that checkpoint's map. With a torn block it is "o_cksum ... is invalid for object" and "checkpoint 4 fsck_obj_phys failed" for the descriptor slot the torn write left. Every other subset passed, and none of macOS 27's pairs failed with a subset, though russet's states that did on macOS 26 failed the same way on macOS 27. The volume still mounts, in the earlier state. The cases are in `results/<vm>-4g-partial.json`, from later runs of the experiment than the table of the section before. They are the same kind of hazard as a torn checkpoint superblock in the ring ([WRITE-DESIGN.md](../WRITE-DESIGN.md#the-commit), step 7), with a map block where that has a superblock.

russet's crash states of a commit with two map blocks show the same failures in the same places, and `harness/crash-verdicts.py` counts them as this shared hazard when the state is from before the commit's first flush, mounts in its earlier state, and fsck_apfs reports nothing else.

## What changes in WRITE-DESIGN.md "The commit"

The design's order is confirmed: everything but the superblock, then a flush, then the superblock, then a flush, with block 0 only at unmount. These points change or are added:

1. Step 1 writes the internal-pool bitmap ring's next slot with the chunk-info and bitmap blocks; macOS writes it in the same group, before the first flush.
2. Step 2: the ephemeral objects of one checkpoint may straddle the end of the data ring. Slot positions are taken modulo the ring's size and the map lists the split addresses; `nx_xp_data_index + nx_xp_data_len` may exceed `nx_xp_data_blocks`. The descriptor pair is written the same way, though with two blocks and an even ring it never splits.
3. Step 7: at clean unmount, the last commit completes with both flushes, then block 0 is written as a copy of that commit's superblock, then the device is flushed again. macOS's block 0 carries `nx_counters[0]` raised by 3. The counter only counts checksums, so each checkpoint superblock the writer makes takes the count block 0 already holds: the copy written to block 0 at unmount then differs from the old one only in its first 512-byte sector, and a write torn after that sector, leaving the old tail, still reads as the whole new block. macOS 27.2.1 and 26.6.2 do not recognise a container whose block 0 fails its checksum: neither `fsck_apfs` nor a mount reaches the checkpoint ring then (#71).
4. A mount writes nothing until its first change, as macOS does.
5. Only three of the four checkpoints in the descriptor ring are usable, because the internal pool is reused at F+2. For the same reason, block 0 and the two rings are not enough for `russet rollback`: the third commit of a mount overwrites the chunk-info block and bitmap that the pre-mount checkpoint names. The saved copy must also hold the internal pool and its bitmap ring, which are fixed areas like the rings.
6. A checkpoint's map takes as many blocks as its ephemeral objects need, 101 mappings to a block, laid out as [above](#checkpoints-with-more-than-one-map-block). The writer does the same, and accepts a container whose newest checkpoint has several map blocks.

## Table capacity on a copied object-map root

The first russet create on `plain-ci` kept one record in the container's object-map root but reduced its table of contents from 448 bytes to 32. macOS 27.2.1's `fsck_apfs -n -W` rejected the new checkpoint with `invalid btn_table_space (0, 32)`. Copying a node keeps its existing table capacity while its records fit. The acceptance experiment used that rule and inherited the capacity when splitting a fixed-size node.

The rule for a new node is capacity, not inheritance. Every node of a fixed-size tree in the fixtures, object maps and free queues alike, has a table with room for as many entries as the node could hold, rounded up to a multiple of eight: the space after the 56-byte node header (and the 40-byte tree info, on a root) divided by the key size, the value size and the 4-byte table entry. An index entry's value is its child's 8-byte identifier. So an object-map leaf has 448 bytes whether or not it is the root (111 or 112 entries of 16 + 16 + 4 bytes), an object-map index root 576 (142 entries of 16 + 8 + 4), and a free-queue root leaf 576. When 1,000 creates split the single-leaf volume object map of `plain-cs-100`, the new index root inherited its leaf's 448 bytes, and `fsck_apfs -n -W` rejected it on macOS 27.2.1 and 26.6.2 with `invalid btn_table_space (0, 448)`. The writer now gives a new root of a fixed-size tree the capacity of its level, and the checker reports any fixed-size node whose table differs from it.

The capacity is also a limit. A ghost in a free queue has a key and no value, so a leaf of ghosts runs out of table entries before it runs out of space: a free-queue root leaf holds 144 of them. The writer gives every node of a fixed-size tree the capacity of its level, whatever table it was read or started with, and splits a node whose entries no longer fit that table, except for the free-queue leaves below. That includes the root it builds for a free queue that has no tree on disk yet.

A free queue's leaves are the exception. They hold ghosts, entries without values, and macOS grows their tables past the capacity as they fill, in steps of eight entries. In the first runs of the step A gate (#72), main free-queue leaves that macOS 27.2.1 and 26.6.2 had written had tables of 608, 640, 672 and 704 bytes against a capacity of 576, and `fsck_apfs -n -W` passed every image. The checker therefore requires an object map's nodes to have exactly the capacity, and a free queue's to have at least it, in whole steps of eight entries. The writer does as macOS does: a free-queue leaf keeps the capacity until its entries outgrow it, then takes a table of its entry count rounded up to eight, and splits only when its keys and table no longer fit the node. A root leaf of ghosts holds 200. Splitting at 144 instead is not enough, because a leaf macOS has grown past 144 must be rewritten whole when the writer changes it.
