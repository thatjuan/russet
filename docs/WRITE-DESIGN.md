# Write support

This is the design for writing to APFS volumes with russet. The evidence behind it is in [research/WRITE-REPORT.md](../research/WRITE-REPORT.md), [research/notes/write/](../research/notes/write/) and the experiments' pages in [format/](format/); the decisions it rests on were taken on 2026-11-24 from that report's list. Built so far: the device layers under [Code layout](#code-layout), `russet-model`, and the full checker of `russet-core::check` ([format/checker.md](format/checker.md)).

The five experiments on macOS are done, and this revision of 2026-11-25 applies what they found ([Experiments](#experiments)) and the decisions taken on them. The design is fixed on that evidence. The confirmation runs on macOS 26.6.2 passed.

## Step C decisions taken on 2026-11-25

Juan approved these decisions for [step C](#delete-step-c) in [PR #146](https://github.com/thatjuan/russet/pull/146). The design merges after [#75](https://github.com/thatjuan/russet/issues/75).

| Area | Decision |
|---|---|
| Which main-queue entries to release | Extend #109 to entries already queued at mount once their blocks are verified unreachable from the starting checkpoint. Juan's 2026-11-26 decision ([#168](https://github.com/thatjuan/russet/issues/168), option 2) also releases file data the session retires. Pin the starting checkpoint's metadata for the session. |
| When to release entries | Release during ordinary commits from F+2, oldest eligible first and within commit headroom. |
| Deletes that exceed one commit | Retire the last name to the private directory, then trim an eligible single data stream in bounded batches. Keep the complete stream until the last open descriptor closes. |
| Empty B-tree parents | Keep the refusal until recursive removal and root collapse pass a targeted macOS test. Require that evidence before the delete-all fixture test. |

| Orphans found at mount | Require a writable macOS mount for recovery. |
| Special files | Start with regular files, symlinks and empty directories. Extend support after a census covers the special inode records and `num_other_fsobjects`. |
| Directory statistics and file-provider records | Refuse deletion under directory statistics and deletion of dataless, purgeable and pending-purgeable objects. |
| Compressed truncate to zero | Allow it in step C once the metadata-only change passes a census and round trip on both macOS releases. |
| FSEvents | Preserve `.fseventsd` and stamp `apfs_modified_by` on the first changed commit. This supersedes decision 10, which called for clearing the old logs before the first change. |

## Decisions taken on 2026-11-25

Juan settled the four questions the experiments left open:

1. **The main free queue.** Step A never releases a main-queue entry. Before stage 2, when the writer first meets block devices, it releases blocks the session both allocated and freed, from F+2 (issue 109). [Step C extends release](#main-queue-release-in-step-c) to the checked mount-time queue and to file data the session retires. F+2 is the earliest both macOS releases were seen to use. macOS 27 also uses F+1 ([free-queues.md](format/free-queues.md)).
   - Never releasing caps a session by commits, not files. A commit happens at each `fsync`, five seconds after a change, one second after writing goes idle, and at unmount. A create-only commit queues about seven blocks of old metadata in 1 to 7 entries, about 1.6 in the acceptance runs. The queue's tree may not exceed its node limit: 3 on 40 MiB, 6 on 100 MiB, 116 at 1 GiB, 136 to 139 at 1.2 GiB and 512 from 20 GiB up. A leaf holds about 144 entries, so the cap is about 180 commits on 40 MiB, 450 on 100 MiB, 12,000 at 1.2 GiB and 46,000 on 20 GiB or more.
   - For someone copying files with `cp` or a file manager, the copy makes about one commit every five seconds; on any container above about 1 GiB the volume fills long before the cap. A program that calls `fsync` after each file (`git`, `rsync --fsync`, package managers, editors saving) makes a commit per file, and reaches the cap after about 46,000 files on a large volume or a few hundred on a very small image.
   - Freed space does not come back during a step A session: deleting a file the session created queues its data, so copying a 1 GiB file, deleting it and copying it again needs 2 GiB. The release of session-allocated blocks before stage 2 removes that.
   - At the cap, or at the free-space floor, the writer makes no further commit: the mount drops to read-only. A writable macOS session with enough transactions or allocation pressure releases the queue. macOS accepted a queue of 2,112 blocks left by 200 of our commits and released it in the acceptance workload. Brief macOS sessions in the Step A gate released nothing ([acceptance.md](format/acceptance.md), [Step A queue drain](gates/step-a.md#the-main-free-queue)).
2. **The largest container.** Step A accepts one chunk-info block, which is every container up to 15.75 GiB. Several chunk-info blocks listed directly in the space manager, with a one-block internal-pool bitmap (up to about 1.3 TiB), are accepted before stage 1 ends (issue 110); the stage 1 exit gate exercises a 1 TiB image. Address blocks, which appear somewhere between 2 and 2.9 TiB, are refused ([space-manager-scale.md](format/space-manager-scale.md)). Issue 205 added the two-block bitmap of a 2 TB (1.82 TiB) container, tested at that size, and caps the writer at that container's 488,370,192 blocks: larger containers share its layout up to the first address block but stay refused until one of their size has been tested ([two-block pool bitmap](format/space-manager-scale.md#two-block-pool-bitmap-at-2-tb)).
3. **The gates.** They stay at 1,000 macOS round trips per release for each step and 10,000 for the stage 1 exit ([Stages and gates](#stages-and-gates)).
4. **macOS 26.** macOS 26.6.2 joins the tested list after passing the acceptance experiment and agreeing with macOS 27 on all three damaged images. [Acceptance results](format/acceptance.md), [checker results](format/checker.md).

## Step D decisions taken on 2026-11-25

Juan approved these decisions for [step D](#overwrite-step-d) in [PR #153](https://github.com/thatjuan/russet/pull/153). Step D follows the [Step C gate](https://github.com/thatjuan/russet/issues/82). The [Step C decisions in PR #146](https://github.com/thatjuan/russet/pull/146) govern block retirement, queue release and the separate gate for compressed truncate to zero. Original decisions 8 and 9 settle ordinary-file conversion on first content change and ownership. [Original decisions](../research/WRITE-REPORT.md#decisions-for-juan).

1. Copy every touched committed block. Keep the Step A optimization for private allocations in the open transaction after all recoverable checks pass.
2. Verify and preserve existing reservations on append and growth, and trim them on shrink once the captures establish the boundary rules. Explicit `fallocate` modes stay out of Step D.
3. Support the fixture layouts with a shared stream id or shared physical extents. Clone-group records and compressed clones require separate format evidence. Linux reflink creation stays out of Step D.
4. Convert on a nonempty write or a size-changing truncate, subject to Step C's truncate-to-zero rule. A writable open or same-size truncate keeps the file compressed.
5. Decode and validate the full source in bounded chunks and stage the ordinary result in one checkpoint. Return `ENOSPC` if the result and its metadata cannot fit.
6. Check all new data, prove unchanged slices by their old mappings and crypto offsets, and read the bytes beside each split through the candidate reader. Check full files and clone peers at the gate.
7. Enable ordinary rename, hard links and user attributes in their proven layouts. Document-id replacement has had its own capture ([document ids](format/document-ids.md), [#186](https://github.com/thatjuan/russet/issues/186)), and ordinary resource-fork writes require one. Special-node creation has had its own ([mkfifo census](format/census/mkfifo.md), [#187](https://github.com/thatjuan/russet/issues/187)).

## What is being built

A read-write mount that is off unless asked for, built in steps, each proven against macOS before the next starts.

| Step | Adds | Still refused |
|---|---|---|
| A. Create-only | New files, directories and symlinks, and data and attributes on them. Rename, rewrite, truncate and removal of what this mount session created | Any change to a file or directory entry that existed before the mount |
| B. The same on encrypted volumes | Encrypted extents and catalog nodes on one-key volumes | |
| C. Delete | [Unlink and rmdir of eligible pre-existing objects](#delete-step-c), freeing data, reference counts and compressed truncate to zero | Other changes to pre-existing files |
| D. Overwrite | Copy-on-write updates, append and truncate on existing files, breaking existing clones, compressed-file conversion, rename over a name, hard links and streamed attributes | Snapshots and the other exclusions under "What a read-write mount accepts" |

Where it may run:

| Stage | Where | Entry |
|---|---|---|
| 1 | Image files only. A block device is refused | Each step's gate |
| 2 | Block devices, as root, with `--read-write --i-have-a-backup` and a printed warning | The stage 1 exit gate, after steps A and B |
| 3 | Block devices with no acknowledgement | The stage 2 exit gate |

Read-write is never the default at any stage. Steps C and D are built after stage 2 opens, on images first, each behind its own gate. The gates are under [Stages and gates](#stages-and-gates).

Fixed by decision: new files are never compressed; rewriting compressed data waits for step D; new files are stored with owner and group 99; `fsync` is a group commit; device writes need root and a `fuseblk` mount.

## Two rules everything else serves

1. **Nothing reachable from the committed checkpoint is ever overwritten.** A transaction writes only to blocks the committed state calls free, to internal-pool blocks the pool may reuse, and to checkpoint-ring slots outside the committed checkpoint. Its blocks are invisible to any mount until one superblock is written.
2. **Every commit is checked before that superblock is written.** The candidate state is read back from the device through the reading code and checked. A failure abandons the transaction, with nothing to undo, and the mount drops to read-only.

Rule 1 is enforced twice: by the allocator, and by a guard on the device that knows the committed allocation and refuses any other write, whatever the writer's logic asked for. The acceptance experiment wrote every commit through that guard ([acceptance.md](format/acceptance.md)).

## What a read-write mount accepts

`--read-write` is honoured only when every test below passes. Otherwise the mount is made read-only and the reason is printed.

- One volume in the container, role none, not sealed, not in a volume group, no snapshots and no revert pending.
- Unencrypted (step A), or one-key software encryption, unlocked (from step B). No encryption, decryption or key-rolling transition; no per-file keys; no hardware crypto; no Fusion.
- Cleanly unmounted: block 0 matches the newest checkpoint. The reaper is idle: `nr_completed_id + 1` equals `nr_next_reap_id`, `NR_CONTINUE` is clear and no reap list holds entries.
- Last written by a tested release or by russet. The tested releases are macOS 27.2.1 (26B131) and macOS 26.6.2 (25G83). Russet checks the writer in `apfs_modified_by` or the formatter in `apfs_formatted_by` for a volume that has yet to be modified.
- No feature bit, record kind or flag the writer does not implement, anywhere the writer looks.
- A contiguous checkpoint area ([commit.md](format/commit.md)).
- The space manager lists its chunk-info blocks directly, uses a one- or two-block internal-pool bitmap and has no tier-2 device. Main-device allocation zones must be valid. The container has at most 488,370,192 blocks, the 2 TB (1.82 TiB) size of the largest container tested; larger ones are refused until tested, and address blocks, which appear between 2 and 2.9 TiB, are refused. [Space-manager scale results](format/space-manager-scale.md#two-block-pool-bitmap-at-2-tb), [allocation zones](format/allocation-zones.md).
- A main free queue well inside its node limit, with room for the session's commits.
- Free space above a floor that covers the largest commit and macOS's own reserve (starting value: 64 MiB or 2% of the container, whichever is larger). macOS refuses an allocation that would leave it less than about 1.5 MiB on a 40 MiB volume ([free-queues.md](format/free-queues.md)); the floor is far above that.
- A device nobody else holds.

Per file, on any mount: dataless and purgeable files are never modified; nothing is created or renamed under a directory that maintains directory statistics until that record is understood; a name whose case folding russet cannot reproduce exactly is refused for create and rename (repository issue 23 bounds this).

## Code layout

The writer is its own crate, so a read-only build path contains none of it.

| Crate or module | Holds |
|---|---|
| `russet-core::device` | `WritableDevice`, added beside `BlockDevice`: `write_at`, `flush`. `FileDevice` writes with `O_DIRECT` and flushes with `fdatasync` |
| `russet-core::check` | The invariant checker, full and delta. It reads only, so it lives with the reader |
| `russet-write` | The transaction, the allocator, object and B-tree writing, the catalog operations, the commit, the guard device |
| `russet-model` | An in-memory model of a volume's expected contents, and the seeded operation language shared by the fuzzer, the crash tests and the macOS harness |
| `russet` | `--read-write`, the FUSE write handlers, the commit scheduler, `russet unmount`, `russet check`, `russet rollback` |
| `harness/` | The macOS VM round-trip harness and the experiments' scripts |

`russet-write` keeps `russet-core`'s lint policy: no `unsafe`, no unchecked indexing or arithmetic, no panics.

Devices are layered: `GuardDevice(RecordingDevice(FileDevice))`. `RecordingDevice` logs every write and flush for crash testing and is otherwise absent. A dry run replaces the bottom layer with one that discards writes.

`harness/experiments/acceptance/` holds `accept`, a throwaway program that builds whole commits the way this design describes. It is not the writer, but the writer can be compared with it, and its node and free-queue code shows what macOS accepted.

## A transaction

A transaction is everything between two commits. It holds, in memory:

- the blocks it has allocated, on top of the committed bitmap;
- new and replaced metadata objects, keyed by object identifier, not yet assigned to blocks;
- the catalog operations applied so far, as changes to in-memory copies of the B-tree nodes they touch;
- the counters it has changed.

File data is written through to the device as it arrives, into blocks allocated at that moment, so running out of space is reported by the `write` that hits it. Metadata is written at commit.

### Allocation

From [free-queues.md](format/free-queues.md) and [space-manager-scale.md](format/space-manager-scale.md).

- One lock for the container: volumes share the space manager.
- A block may be handed out only if its bit is clear in the committed bitmap and this transaction has not taken it. A block on a free queue keeps its bit set and is therefore never handed out. `fsck_apfs` does not check that a queued block's bit is still set, so the checker does (invariant 8, [checker.md](format/checker.md)).
- Requests for one to four blocks prefer the current allocation zone with the matching ID. Requests without a fit there and larger requests use runs outside all current zones. Every commit preserves the zone table byte for byte. [Allocation-zone capture and round trips](format/allocation-zones.md).
- The blocks a commit takes are taken in one run where the bitmap allows it. Old copies freed together by the next commit then form one queue entry, which is what keeps macOS's queues short.
- Old copies of metadata the transaction replaces go on the main free queue under the transaction's xid, with their bits still set, as extents: a value with the length, or a ghost for one block. Step A was gated with no release. Before stage 2, #109 releases blocks the session both allocated and freed, oldest eligible first, with xid at most X − 2 in the commit with xid X. [Step C extends that rule](#main-queue-release-in-step-c). A released block's bit is cleared in the commit that removes its entry.
- The bound on the main queue is its tree's node limit (`sfq_tree_node_limit`). A leaf holds about 144 entries with values, and a tree within limit L about (L − 1) × 144. When the queue's tree would come within one node of its limit, or free space would fall below the floor, the writer makes no further commit and the mount drops to read-only. The mount reports that a writable macOS session with enough transactions or allocation pressure can drain the queue.
- The free queues' trees are ephemeral objects: every node is in the checkpoint map and rewritten in the data ring at every commit. A queue that outgrows one node becomes an index root over leaves, each leaf a new ephemeral object with an identifier from `nx_next_oid`.
- The internal pool's queue is released by the writer. In the commit with xid X, when the commit needs pool blocks and the pool has none free, the oldest pool-queue entries are released, never one with an xid above X − 2. That matches macOS, whose ages come from the pool's size: 2 with a six-block pool, 15 with a 33-block pool.
- Each commit writes a new bitmap block for every chunk whose bitmap changed, and a new copy of every chunk-info block that holds such a chunk, each in a pool block, and updates each rewritten chunk-info block's address in the space manager. Chunk-info blocks with no changed chunk keep their block and xid. A chunk with no allocation has no bitmap block until its first allocation. The commit takes a free ring slot for each block of the pool bitmap, in bitmap order, then records their slots and xids. Counts are recomputed from the bitmaps and compared, not incremented blindly.
- The accounting identities found in the fixtures are asserted at every commit: allocated bits equal the volumes' allocation counts plus the queues plus the fixed areas, and `sm_free_count` equals the clear bits.
- statfs counts the blocks on the main queue as free, as macOS's does. A write that the queued blocks would satisfy, but the bitmap cannot, returns `ENOSPC`.

### Objects and B-trees

From [acceptance.md](format/acceptance.md).

- A changed catalog node is written to a new block and its mapping replaced in the volume's object map. Its ancestors are not copied unless a split reaches them. Object-map nodes are physical, so a changed one is copied together with the path to its root.
- The root of a tree is rewritten whenever its tree info changes. Every insert and removal changes the record count, and every split the node count, and the checker and `fsck_apfs` compare both with the tree.
- Inserts split a full node in two at the midpoint by bytes. `fsck_apfs` and macOS accepted that split at a full root-directory leaf and at the catalog's last leaf. A root that splits becomes an index node over the two halves. A free queue grows at its end, and there a full node keeps its entries and a new one starts with the new entry, as macOS's queues show ([free-queues.md](format/free-queues.md#how-full-the-main-queues-nodes-are)).
- An index entry's key equals its child's first key, in every tree, after every insert, replacement and removal. Keeping it within the bounds the parent sets is not enough: `fsck_apfs` rejects a key below the child's first ("minkey is less than index 0 (should be equal)").
- Deleting a record leaves a node as sparse as it becomes; nodes are not merged. A leaf may keep one record, but not none: `fsck_apfs` rejects an empty node below the root ("invalid btn_nkeys (0)"). When a removal empties a leaf, the leaf is taken out of the tree: its index entry, its object-map mapping and its block go, and the tree's node count drops by one. Each ancestor left empty goes the same way. A catalog root left with one child takes that child's place while the child's entries fit in it, keeping its identifier; object-map and extent-reference roots keep a lone child. macOS 27 and 26 do the same, and also merge sparse leaves, which russet does not ([empty-parents.md](format/empty-parents.md)).
- Every new object carries the transaction's xid, its identifier and type, and a checksum computed last.
- Node layout as macOS writes it, all accepted: the table of contents grown in Apple's steps of eight entries, keys and values aligned to eight bytes unless the tree says otherwise, empty free lists, ghosts for one-block free-queue extents.

### The commit

From [commit.md](format/commit.md).

1. Assign blocks to every staged metadata object and write them, with the new chunk-info and bitmap blocks and the next slot of the internal-pool bitmap ring.
2. Write the ephemeral objects (space manager, reaper, every node of the two free-queue trees, any reap list) and the checkpoint map into the next slots of the two rings. Every checkpoint rewrites all of them, as macOS does. Slot positions are taken modulo each ring's size. A checkpoint's ephemeral objects may straddle the end of the data ring, and the map lists them with their split addresses, as macOS's do. A commit that would reach the committed checkpoint's slots is refused.
3. Flush the device.
4. Check the candidate: open it from the superblock held in memory, reading from the device, and run the delta checker. On failure, abandon.
5. Write the container superblock into its ring slot.
6. Flush the device. The transaction is now durable: waiting `fsync` calls return, the guard takes the new allocation as committed, and the transaction's frees count as queued.
7. Block 0 is rewritten only at clean unmount: after the last commit's second flush, as a copy of its superblock, followed by a third flush. A crash leaves block 0 behind the newest checkpoint, which a mount finds in the ring; `fsck_apfs` and macOS accepted a stale block 0. Each checkpoint superblock carries block 0's `nx_counters[0]`, so the copy differs from the old block 0 only in its first 512-byte sector, and a write torn after that sector still reads as the whole new block. The remaining exposure is a tear during that one write that leaves garbage in the block's later sectors: macOS 27 and 26 then do not recognise the container, as with a tear of macOS's own block 0. A tear of a checkpoint superblock in the ring is the other shared hazard: macOS mounts the earlier checkpoint, and `fsck_apfs -n -W` reports the torn slot's checksum (#71).

macOS writes in the same order, with the same two flushes, on macOS 27 and 26. It also writes nothing at mount until the first change, and so does the writer. The order within the group before the first flush carries no meaning, since nothing orders it but the flush. A map block lists 101 ephemeral objects: four or five on a small container, and more while a free queue spans several nodes. A checkpoint with more takes several map blocks in consecutive descriptor slots before its superblock, as macOS writes them ([commit.md](format/commit.md#checkpoints-with-more-than-one-map-block)); on every container measured, the queue's node limit keeps two such checkpoints inside the descriptor ring (512 nodes need seven slots of the 48 at 4 GiB).

A failed write or flush is fatal: the server stops writing and the mount becomes read-only. An abandoned transaction leaves blocks written in free space; nothing references them.

Before the first write of a mount, block 0, both checkpoint rings, the internal pool and its bitmap ring are saved to `<image>.russet-rollback` (or under `/var/lib/russet` for a device). The file also saves the original bytes of each ordinary block before the mount first writes it, including any file data released and reused under #168. This lets `russet rollback <image>` restore the image byte for byte, including free space. Rollback checks the container UUID, the latest checkpoint and its writer record against the saved session. The pool and its ring are needed because the pool is reused from F+2. The third commit of a mount overwrites the chunk-info block that the pre-mount checkpoint names, so only three of the four checkpoints in the descriptor ring are ever usable.

### When a commit happens

- When a caller waits in `fsync` or `fsyncdir`: the next commit includes its file, and all waiters share it.
- Five seconds after the first uncommitted change, and one second after writing goes idle (starting values).
- When staged metadata passes a size bound.
- When the next operation and its commit may reach the main free queue's bound or the free-space floor. The trigger and the write allocator both project the metadata from the changed trees and allow for the next operation. The trigger budgets data for an unaligned 1 MiB write with up to four allocation pieces. A write refused for room can still commit staged changes and retry once.
- At unmount, at `FUSE_DESTROY`, and on `SIGTERM`, before the server exits.

Timed commits publish the whole transaction, as a group `fsync` does, including what has been written so far to files that are still open. A long copy therefore makes each file it has closed durable on the timer's schedule ([#224](https://github.com/thatjuan/russet/issues/224)). After a crash, a file that was open and not synced can hold only part of what was written to it: its contents as of the last commit, as on ext4 or APFS. A program that goes back to patch a block a commit has published gets a copy of that block, never a write in place; blocks allocated by the current transaction are still rewritten where they are. An `fsync` makes its file durable when it returns.

## Catalog operations in step A

| Request | Writes |
|---|---|
| `create` | An inode (with its name field and `internal_flags` 0x8000) and a directory entry under the name's hash; the parent's child count and times; the volume's file count and next identifier |
| `mkdir` | The same, with the directory count |
| `symlink` | The same, plus the embedded target attribute and its NUL. Increments the symlink count. Targets longer than 3,803 bytes return `ENAMETOOLONG` because macOS returns stream metadata for a streamed target. [Long-target census](format/census/symlink.md#long-targets) |
| `write` to a session-created file | A file extent and a physical-extent record with a reference count of one for each new run; the data stream's sizes; the allocation counters. A gap leaves a hole and sets the sparse flag and field |
| `setxattr` on a session-created file | An embedded attribute. A value too large to embed is refused in step A |
| `setattr` on a session-created file | Mode and times. Ownership stays 99:99 on disk |
| `rename`, `unlink`, `rmdir`, rewrite and truncate of a session-created object | Record removals and replacements. The data blocks retired by these operations were allocated by this session |

Anything else answers `EPERM` when the target existed before the mount, and `EROFS` when the mount has fallen back to read-only. Hard links, device nodes and FIFOs wait for step D.

Session-created objects are tracked by inode identifier in memory. The set is empty after a remount, and everything on the volume is then pre-existing.

Every new inode has `INODE_NO_RSRC_FORK` (0x8000) in `internal_flags`, directories included. macOS sets it on every inode it creates ([census](format/census/create.md)), and `fsck_apfs -W` fails a volume where it is missing.

Every operation updates the times and generation counters macOS updates for it, as the census records them ([format/census/](format/census/README.md)), where it differs from the report's table:

- `write_generation_counter` moves once per `write` call, not once per operation. It does not move on `chmod` or on setting times.
- Setting a modification time earlier than the creation time moves the creation time back to it.
- An empty file has no data-stream field and no stream-id record until its first data.

On the first change of a mount the writer records `russet (<version>)` in `apfs_modified_by`, shifting the history as macOS does. macOS accepted the stamp, and also accepted a commit without one, so `fsck_apfs` does not require it. macOS itself stamps at every read-write mount, change or not. The writer stamps only when it commits a change, since a mount that changes nothing writes nothing.

Steps A through C preserve `.fseventsd`. [Event log policy](#fsevents-and-the-writer-stamp).

For later steps, the census already shows four conventions the writer follows when it gets there:

- A large attribute's stream has flags 0x11 and no stream-id record.
- A rename over an existing name rewrites the target's entry in place.
- A cut inside the last block keeps the extent and `alloced_size`.
- A write to a clone counts the sharing in the stream-id record, with the new physical extent owned by the inode.

## Encrypted volumes (step B)

From [encrypted-extents.md](format/encrypted-extents.md). Every point below was the design's already; the experiment confirmed it.

- A new extent is encrypted in 512-byte units with the volume key, the tweak counted from the extent's first physical block, in blocks from the container's start. Its record stores that block as `crypto_id` and sets extent flag 0x01. Holes carry neither. That is the only pattern macOS writes. `fsck_apfs` requires the flag on every extent with data, and accepts any non-zero `crypto_id`, which is the tweak and nothing else.
- A new or copied catalog node is checksummed in plaintext, encrypted with its own block address as the tweak, and mapped with the encrypted flag. Object maps, the extent-reference tree and superblocks stay plaintext.
- The keybags, unlock records, `apfs_meta_crypto`, the crypto flags and `nx_newest_mounted_version` are never written.
- Data always goes to newly allocated blocks, and data the writer moves is re-encrypted for its new block. macOS would accept moved ciphertext under its old `crypto_id`, as it does for clones; re-encrypting keeps every extent in the pattern macOS writes. macOS overwrites encrypted extents in place with their recorded `crypto_id`, so an extent russet writes stays readable after macOS modifies it.
- The pre-commit check decrypts every new extent with its recorded `crypto_id` and compares it with what was written. A wrong tweak on file data fails no checksum: macOS mounted such a file and read it as garbage, and `fsck_apfs` passed it.

## Delete (step C)

Step C extends the [session-created removal path](https://github.com/thatjuan/russet/pull/128) to eligible pre-existing regular files, symlinks and empty directories. It uses the same transaction, commit and guard rules. `rename` over a pre-existing entry, link creation, ordinary truncate and writes to pre-existing files wait for step D. FIFOs, sockets and device nodes are deleted as their census on both releases shows: the entry and inode go and `num_other_fsobjects` falls ([unlink-fifo census](format/census/unlink-fifo.md), [#159](https://github.com/thatjuan/russet/issues/159)). Start on images after [#75](https://github.com/thatjuan/russet/issues/75). Eligibility must keep refusing block devices until [#77](https://github.com/thatjuan/russet/issues/77) and Juan's go-ahead after #75. Step C has its own gate before it can run on devices. [Filesystem note §§2 and 8](../research/notes/write/03-filesystem-layer.md#2-records-per-operation), [Step C build](https://github.com/thatjuan/russet/issues/81), [step gate](https://github.com/thatjuan/russet/issues/82).

### Names, inodes and counts

- Resolve the stored entry, check its type and verify its relationship to the inode before editing. Remove that exact key. Decrement the public parent's child count and advance its modification time, change time and write generation. When an ordinary closed file loses its last link, remove the inode and all its attributes, including any attribute streams, and remove the file's stream reference. Lower the volume's count for the inode's type once. Deleting a symlink also deletes its target attribute. [Unlink census](format/census/unlink.md), [filesystem note §§2 and 8](../research/notes/write/03-filesystem-layer.md#2-records-per-operation).
- If a hard link remains, remove the selected entry, sibling link and sibling map, lower `nlink` and advance the inode's change time. If the primary name went, set the inode's parent and name to those of the surviving link with the lowest sibling id. The remaining entry retains its sibling-id field, link and map even at `nlink == 1`. Drop those records when that last public name goes. The volume counts the inode once until its last public link goes. [Unlink-linked census](format/census/unlink-linked.md), [filesystem note §7](../research/notes/write/03-filesystem-layer.md#7-hard-links).
- `rmdir` requires an empty directory. Remove its entry, inode and attributes and lower the volume directory count. The root and private directory are excluded from that count and are ineligible for removal. An entry beneath a directory-statistics origin or maintained directory, a directory that carries or refers to a statistics record, and dataless, purgeable or pending-purgeable objects return `EPERM`. The fixtures have no directory-statistics example, and the file-provider and purge records still need their own census. [Rmdir census](format/census/rmdir.md), [filesystem note §8](../research/notes/write/03-filesystem-layer.md#8-directory-statistics-and-counters), [per-file eligibility](../crates/russet-write/src/eligibility/files.rs).
- Remove empty leaves and their index entries and, for virtual trees, their object-map mappings, and then each index node left empty, up to the root. Retire the old blocks, repair the first-key separators and maintain the tree's record and node counts. Collapse a catalog root onto a lone child as macOS does. [Empty-parent capture](format/empty-parents.md), [acceptance](format/acceptance.md#the-design-points-this-settles), [checker invariants 4 and 5](format/checker.md#the-invariants), [PR #128](https://github.com/thatjuan/russet/pull/128), [#162](https://github.com/thatjuan/russet/issues/162).

### Streams, shared blocks and compression

1. Find the file's data stream by `private_id`. Removing the inode drops one reference from its stream-id record. While that count stays above zero, keep the file extents and all their physical reference counts. A file with no data stream needs no such decrement. At zero, remove the stream-id record and all of that stream's file extents. Remove an attribute's embedded value with the attribute record. For an attribute stored as a stream, remove its extents under the attribute's stream identifier, which has no stream-id record. [Unlink census](format/census/unlink.md), [clone-write census](format/census/write-cloned.md), [large-attribute census](format/census/setxattr-large.md), [filesystem note §§5–6](../research/notes/write/03-filesystem-layer.md#5-clones-and-snapshots).
2. For each disappearing stream, intersect its file extents with the physical-extent records that cover them. Skip holes (`phys_block_num == 0`). Split physical records at the boundaries where the number of surviving streams changes. Subtract one reference per disappearing stream that named each block. Where a count remains positive, retain the allocation and all surviving mappings. At zero, remove that portion of the physical record and retire exactly those blocks. One file extent can span several physical records, and one physical record can cover data and resource-fork blocks. The presence or value of `owning_obj_id` alone cannot authorize a free. [Filesystem note §§4–6](../research/notes/write/03-filesystem-layer.md#4-extents), [checker invariant 2](format/checker.md#the-invariants).
3. `plain-ci` gives the two cases in one directory. The original and unmodified clone share stream 26, so dropping either leaves the run counts alone. Removing diverged stream 29 lowers the outer shared runs from two to one and retires its private middle run at 588. Removing the last inode on stream 26 while stream 29 survives retires the original middle run at 556 and leaves the shared outer runs at one. Preserve surviving clone markings and mappings. Capture deletion of the original and of the last sharer on both macOS releases to settle whether macOS changes surviving clone flags, extent owner fields or clone bookkeeping. Until then refuse a clone shape whose surviving metadata cannot be validated. [Fixture descriptions in filesystem note §5](../research/notes/write/03-filesystem-layer.md#5-clones-and-snapshots), [clone-write census](format/census/write-cloned.md).
4. A block from a committed checkpoint goes on the main queue with its bit still set. A session-created allocation discarded before publication returns to the transaction's available space. Lower `apfs_fs_alloc_count` by the net blocks charged to the volume and increase `apfs_total_blocks_freed` once for each committed data block retired. Releasing that queue entry later changes the allocator's counts. A reference-count decrement above zero changes neither data-block counter. [Unlink census](format/census/unlink.md), [PR #128](https://github.com/thatjuan/russet/pull/128), [checker invariants 2, 3 and 8](format/checker.md#the-invariants).

Unlink of a compressed file uses these same rules for `com.apple.decmpfs` and any compression resource fork, including streams behind either attribute. A truncate to zero keeps the inode, names and unrelated attributes, removes the compression metadata and content storage, clears the compressed and uncompressed-size flags and field, and leaves an ordinary file with an empty data stream: as the census on macOS 27 and 26 shows, the inode gains a stream of size 0 with no extents, whose `total_bytes_written` is the old size, and a stream-id record with one reference ([truncate-to-zero census](format/census/compressed-truncate-zero-lzvn.md), [#160](https://github.com/thatjuan/russet/issues/160)). Make the resource-fork flags agree with the surviving attributes and update the inode's times and write generation. This operation needs no decoding. The census for the embedded and resource-fork forms and a round trip that writes ordinary data back to the emptied inode passed on both releases, and step C allows it on files from before the mount. [Compression layout](format/decmpfs.md), [`compressed` fixture and ordinary empty-file representation](../research/notes/write/03-filesystem-layer.md#3-inodes), [truncate census](format/census/truncate.md).

### Open descriptors, large deletes and the reaper

Track opens of pre-existing regular files, including read-only opens, under the same writer lock as unlink and final release. An open regular file losing its last public name uses the format already implemented in PR #130. In the same transaction, add `0x<inode-id>-dead` under private directory inode 3, using lowercase hex without leading zeroes. Set `nlink` to zero and keep the old parent and name as historical fields. The private directory's count, times and generation advance. The volume file count falls at public unlink. The inode, attributes and streams remain readable through existing handles across commits, and the volume still carries their allocation charges. Step A's write access for session-created files still applies. Final release removes the private entry and remaining records and accounts for the blocks once. [Open-unlink capture and recovery](format/open-unlink.md), [PR #130](https://github.com/thatjuan/russet/pull/130).

A crash after the public unlink commits may leave the private entry. macOS 26 and 27 accepted that state and reclaimed the entry and inode on a writable mount. Use that recovery for legacy or interrupted-session private entries found at mount. If final release cannot commit cleanup, keep any durable private entry intact and report that it needs cleanup. A clean unmount attempts final cleanup of the remaining handles. [Open-unlink recovery](format/open-unlink.md), [mount release and shutdown](../crates/russet/src/mount/writer.rs).

When a Linux directory is replaced by rename while open, delete the catalog inode as in an ordinary replacing rename. Keep its attributes in the mount's open-handle state with a link count of zero so `fstat` works across commits. The last directory release drops that state. [#212](https://github.com/thatjuan/russet/issues/212), [directory replacement census](format/census/docid-rename-dir-over.md).

For a closed last-link file, stage the entire removal in one transaction when it fits. Budget the catalog and extent-reference edits, runs added to the main queue, changed chunk bitmaps and checkpoint slots. A contiguous file with few records can cost less to delete than a far smaller fragmented file. After the existing commit-and-retry path, a supported fragmented file can move to the private directory and lose its first batch of extents in one commit. Rehearse a batch before accepting the unlink so a delete without enough room leaves its public name in place. For an open target, rehearse the cleanup and keep its stream intact until the final close. Step C keeps the idle-reaper requirement. [Commit scheduling](#when-a-commit-happens), [free-queue experiment](format/free-queues.md#what-never-varied), [open-unlink capture](format/open-unlink.md).

The 2 GiB capture is done ([large-delete.md](format/large-delete.md), #161). A file of a few extents is deleted in one commit on both macOS releases. A fragmented one of about 60,700 extents is deleted across 15 to 20 commits, closed or held open. The first commit moves the last name to the private entry and removes the last 5,000 extents; each later commit removes 1,000 to 5,000 more toward offset 0 and lowers `alloced_size`, leaving the size as it was; the inode goes last. `fsck_apfs -n -W` passed every intermediate checkpoint, and a writable macOS mount finished the delete from each one tried. The checker accepts that orphan state ([invariant 7](format/checker.md#the-invariants)).

Russet batches last-link regular files with one unshared data stream and no extended attributes. It removes extents from the end and updates their physical references and the allocated size, preserving the logical size. It budgets space for two batches, caps each tail batch at 5,000 extents, and reduces the batch when checkpoint placement runs out of room. The inode, private entry and stream-id record go in the final commit. [#168](https://github.com/thatjuan/russet/issues/168) releases earlier batches' data while the delete progresses. [#162](https://github.com/thatjuan/russet/issues/162) supports collapsing catalog and extent-reference nodes as records are removed, and [#167](https://github.com/thatjuan/russet/issues/167) lets a checkpoint map span more than one block.

### Main-queue release in step C

[#109](https://github.com/thatjuan/russet/issues/109) is the baseline. With release enabled, it checks for eligible entries on every transaction. It requires the whole range to have been free at mount and the retirement xid to be newer than the starting checkpoint. Add a second source of eligible ranges in step C, the checked mount-time queue, after establishing that the starting checkpoint cannot reach those blocks. Keep the starting checkpoint's metadata pinned for the whole session. A third source of eligible ranges is the file data the session's committed transactions retire, whether by delete, truncate or overwrite (#168). Split ranges at ownership boundaries before queuing them, at retired data's included, so each entry can be released whole. Coalesce contiguous runs of the same xid and release eligibility. Reuse of released ordinary blocks still goes through the rollback journal, which preserves their original bytes before the first write. [Free-queue findings](format/free-queues.md#what-changes-in-write-designmd-allocation), [checker invariants 2 and 8](format/checker.md#the-invariants), [rollback](#the-commit).

In commit X, take the oldest eligible entries with xid at most X − 2, within the metadata and ring budget. Remove them, clear the corresponding bits in the new chunk bitmaps, update the chunk and space-manager free counts and recompute `sfq_count` and `sfq_oldest_xid`. A cleared bit becomes allocatable after X is durable and the guard has taken the new bitmap. The delta check must prove that each cleared bit belonged to an eligible released entry and that the candidate references none of the blocks it queues or releases. Any still-queued range keeps its allocation bits set. [#109](https://github.com/thatjuan/russet/issues/109), [free-queue findings](format/free-queues.md#the-main-queue), [checker invariant 8](format/checker.md#the-invariants).

The pre-mount pins can still fill the queue or take space below the floor during a long delete session. Keep the node, map and ring limits and the free-space floor. The Step A gate's short macOS sessions drained none of russet's entries, while 30 synced 2 MiB write/delete cycles and two minutes idle cleared all of russet's entries on both releases. Document that a writable macOS mount needs work to drain an old queue. The observed 33-transaction age trigger and the separate size and pressure triggers describe macOS; Step C uses the F+2 eligibility rule above. [Step A queue drain](gates/step-a.md#the-main-free-queue), [free-queue triggers](format/free-queues.md#the-main-queue).

### FSEvents and the writer stamp

On 2026-11-25 Juan superseded decision 10, which called for clearing `.fseventsd` before the first change. Keep the existing logs and control files. Stamp `russet (<version>)` in `apfs_modified_by` on the first commit that changes the volume. A mount without changes writes nothing. [Step C decisions](#step-c-decisions-taken-on-2026-11-25), [original decision 10](../research/WRITE-REPORT.md#decisions-for-juan).

Linux changes leave a gap in the history clients read from FSEvents. With the old logs in place, Spotlight found the file russet created and the acceptance runs logged no gap or rescan. Those runs did not measure Finder behavior or whether clients miss deletes. Verify log preservation directly after a russet delete, before a writable macOS mount can change the log. The round-trip manifest filters `.fseventsd`. [Acceptance](format/acceptance.md#the-design-points-this-settles), [round-trip comparisons](../harness/README.md#the-round-trip).

### Step C gate

Use the existing gate counts and run the supported `pjdfstest` cases through FUSE. Add workloads with both clone layouts, primary and final hard-link removal, streamed attributes, compressed storage, sparse extents, pending versus committed allocations and pre-existing open descriptors across commits. Check surviving names and hashes as well as the records. Exercise final release and a crash between public unlink and cleanup. Check refusal at the commit budget, and compare exact rollback bytes after queue release and reuse. The soak must record queued blocks, clear bits and pinned blocks separately. It needs a workload in which deleted space becomes available, as well as a run proving that pins survive until session end. [Step C gate issue](https://github.com/thatjuan/russet/issues/82), [Step A gate](gates/step-a.md), [checker](format/checker.md#the-invariants), [open-unlink](format/open-unlink.md).
## Overwrite (step D)

Step D extends the session rewrite and truncate from [PR #128](https://github.com/thatjuan/russet/pull/128) to eligible existing regular files on plain and unlocked one-key volumes. The image-file gates still apply. The device eligibility switch stays off until Juan approves it after [#75](https://github.com/thatjuan/russet/issues/75).

### Write, append and truncate

Resolve the inode's current stream under the writer lock, including earlier changes in the open transaction. Append uses the current EOF under that lock. Plan the file-extent replacements, overlapping physical-reference edits and queue cost before changing the staged view. Use the existing commit-and-retry path for a room refusal. If it still cannot fit, return `ENOSPC` with the target's prior staged state intact. Reads and getattr see a successful staged operation together. A device I/O failure abandons the transaction under the existing commit rules. [PR #128](https://github.com/thatjuan/russet/pull/128), [commit scheduling](#when-a-commit-happens), [Step A mount and reserve fixes](gates/step-a.md#failures-met-on-the-way).

1. Round the write range out to block boundaries. Fill partial blocks from the old logical contents, including zeroes for holes and for bytes past the old EOF, then overlay the caller's bytes. Allocate new blocks for every touched committed block, including one with a physical count of one. A private allocation first made in this transaction may be reused under the session rewrite rule once recoverable checks pass. On encrypted volumes, decrypt the old boundary bytes with the old tweak and encrypt each new run for its new block address with flag 0x01. [PR #128](https://github.com/thatjuan/russet/pull/128), [encrypted extents](format/encrypted-extents.md#the-rule).
2. Split the logical extents at the replacement boundaries. Retain the original mappings on either side. A retained slice starts at the old physical start plus the slice's block displacement. On an encrypted slice advance the old `crypto_id` by that displacement, keeping the ciphertext and its sector tweaks. A hole has physical block 0 and neither crypto flag nor tweak. New physical runs have kind NEW, a count of one and the writing inode as owner. [Filesystem note §4](../research/notes/write/03-filesystem-layer.md#4-extents), [encrypted extents](format/encrypted-extents.md#the-rule), [clone-write census](format/census/write-cloned.md).
3. Intersect each removed mapping with the physical-reference records that cover it. Split those records wherever the count changes and subtract one for each stream that stops naming each block. Keep the other blocks and their owner fields. Remove a physical record portion at zero and retire just those blocks. Queue a committed retirement with its bit still set. A discarded unpublished allocation returns to the transaction. Apply the Step C F+2 and starting-checkpoint pin rules. Account for the net change in `apfs_fs_alloc_count`, add each newly published data allocation to `apfs_total_blocks_alloced` and add each committed data block retired to `apfs_total_blocks_freed`. A decrement that leaves a positive count has no allocation charge. [Checker invariants 2, 3 and 8](format/checker.md#the-invariants), [free queues](format/free-queues.md), [Step C in PR #146](https://github.com/thatjuan/russet/pull/146).
4. Set the logical size from the operation and derive `alloced_size` from the resulting extent lengths, holes included. Cover the full allocated span without gaps or overlap, and derive the sparse byte field and flag from its explicit holes. Keep the inode's stream counters, add the accepted user bytes to `total_bytes_written`, and advance the change time, modification time and write generation once per nonempty write. A size-changing truncate advances those inode fields and leaves `total_bytes_written` as it was. [Write censuses for 1 byte](format/census/write-1.md), [4 KiB](format/census/write-4k.md) and [1 MiB](format/census/write-1m.md), [truncate census](format/census/truncate.md), [filesystem note §4](../research/notes/write/03-filesystem-layer.md#4-extents).

On shrink, discard whole blocks past the rounded new EOF. If the cut lands inside a data block, keep its prefix and zero its tail in a new copy. If it lands in a hole, keep only the hole's retained block span. A cut within the final block can leave `alloced_size` unchanged. The truncate census saw that metadata shape and left the tail's bytes unmeasured. PR #128 tested shrink and regrow on a session file. At zero, remove the data-stream field and its reference using the Step C last-stream rules. On growth and writes beyond EOF, expose zeroes in the gap and represent its full blocks as holes. If growth would expose unverified bytes in the old EOF block, copy that block and zero its tail before exposing them. New appends allocate only the blocks needed for their data and partial boundaries. [Truncate census](format/census/truncate.md), [PR #128](https://github.com/thatjuan/russet/pull/128), [filesystem note §§3–4](../research/notes/write/03-filesystem-layer.md#3-inodes).

An existing `alloced_size` above rounded EOF can include a reservation. Keep writes and truncates on that inode at `EOPNOTSUPP` until the preallocation capture passes. For a supported reserved span, preserve the portion outside the overwrite and keep its allocation charged. Growth into the span exposes zeroes. Shrink trims the discarded reservation through the same reference and queue accounting. The format note reports a newer allocated-but-unwritten extent flag behind incompatible feature 0x80. The fixtures contain neither the flag nor a reserved tail. The volume stays ineligible for writes while that feature is unknown. Before enabling it, establish the exact bits and require reader tests that return zeroes for unwritten blocks regardless of their stored bytes, and writer tests that keep the physical references and allocate initialized replacement blocks for writes. [Filesystem note §4](../research/notes/write/03-filesystem-layer.md#4-extents), [volume eligibility](#what-a-read-write-mount-accepts).

### Break an existing clone

A hard link names the same inode. A clone has its own inode and can share a data stream through `private_id`. The stream-id record counts inodes. The physical-extent record counts distinct streams per block. Use both counts and verify the known clone flags and extent layout before changing either. [Clone-write census](format/census/write-cloned.md), [filesystem note §5](../research/notes/write/03-filesystem-layer.md#5-clones-and-snapshots).

1. When the stream-id count exceeds one and the inode will retain data or a logical span, allocate a fresh id from `apfs_next_obj_id`, point the writing inode's `private_id` at it and add a stream-id record with count one. Decrement the old stream-id record by one. Its file extents and the other inodes' stream fields stay valid as before.
2. Build the new stream's logical extent records from the old ones, split around the requested change. Insert untouched mappings and holes under the new id. Increment physical counts only where the new stream retains a nonzero mapping also used by the old stream. The replaced range still belongs to the old stream and its count gets no increment or decrement. Insert the fresh runs under the new id with the writing inode as physical owner. In the one-block census the old physical record stayed as it was. In the three-run `plain-ci` fixture the two retained runs have count two, and the two middle runs each have count one.
3. Carry forward the old stream counters and apply the operation's size, sparse and byte-count changes. Clear clone flag 0x10 on the diverging inode and keep 0x400. Preserve peer inode fields and the owners of retained physical runs. An inode already on a verified private stream with shared physical runs can use the normal per-block split and decrement. An empty result drops the inode's stream reference through Step C and needs no new extent or stream-id record. Capture the source-side break, the last inode still bearing 0x10 on a singly referenced stream, and clone truncates including zero before enabling those shapes. Record the resulting flags, id and clone bookkeeping fields.

[Clone-write census](format/census/write-cloned.md), [filesystem note §5](../research/notes/write/03-filesystem-layer.md#5-clones-and-snapshots), [Step C in PR #146](https://github.com/thatjuan/russet/pull/146).

### Convert a compressed file

Decision 8 makes new data ordinary and converts an eligible compressed file on its first content change. A writable open alone leaves the inode compressed, though macOS 27 converted on open in the file-level test. A nonempty write or size-changing truncate performs the conversion. A truncate to zero drops the compressed storage with no decoding once the Step C acceptance test passes. Rename, hard link, mode, time and unrelated attribute changes preserve compression. [Decision 8](../research/WRITE-REPORT.md#decisions-for-juan), [macOS file-level tests](../research/notes/write/04-encryption-compression-refusals.md#what-macos-does-when-a-compressed-file-changes), [Step C in PR #146](https://github.com/thatjuan/russet/pull/146).

Validate the codec header, inode flags, uncompressed size, stream shape and required fork before staging. Use the reader's codecs to decode and count the whole source in bounded chunks. Apply the user write or truncate to the decoded bytes, write the resulting ordinary stream to fresh blocks, and publish it, the inode changes and all old storage retirement in one checked transaction. Add the file extents, physical records and stream-id record under the normal data rules. Remove `com.apple.decmpfs` and any attribute stream behind it, even for an inline codec payload. Remove `com.apple.ResourceFork` and its stream only when it supplied compressed bytes. Clear BSD flag 0x20 (`UF_COMPRESSED`) and `INODE_HAS_UNCOMPRESSED_SIZE`, zero the inode's `uncompressed_size`, and reconcile its resource-fork flags with the remaining attributes. Keep the inode id, all names and unrelated attributes. Compare the entire resulting stream with the decoded-and-edited bytes before publishing. A decode error or budget refusal leaves the original compressed representation visible. macOS 27 and 26 make exactly these record changes on an append, and also convert on a writable open and a same-size truncate, where russet keeps the file compressed ([append census](format/census/compressed-append-lzvn.md), [open census](format/census/compressed-open-lzvn.md)). [Compression layout](format/decmpfs.md), [compressed fixture and conversion records](../research/notes/write/04-encryption-compression-refusals.md#what-a-rewrite-as-an-ordinary-file-must-change), [#86](https://github.com/thatjuan/russet/issues/86).

### Rename, links, attributes and ownership

- For rename over a different inode, replace the destination directory-entry value under its existing key with the moved file id, entry type, date and applicable sibling field. Remove the source entry and apply Step C unlink to the replaced name in the same transaction, including the private-entry path if the overwritten inode remains open. Update moved inode or sibling metadata and parent counts and times. If both names already name the same inode, a replacement rename succeeds with both names intact. Keep a same-directory rename's `date_added` and set it on a cross-directory move. A file or directory without a document id takes the target's field and `UF_TRACKED`, and the index entry follows the id. A source with its own id keeps it. If the target also has an id, it keeps it while another public hard link survives. Replacing a directory also updates the private directory's times and advances its generation by two. Unlinking the last public name drops the index entry, including when an open descriptor keeps the inode in the private directory. [Document ids](format/document-ids.md). Plain renames preserve existing attributes. [Rename within](format/census/rename-within.md), [rename across](format/census/rename-across.md), [rename over](format/census/rename-over.md), [filesystem note §2 and its reference to p. 110](../research/notes/write/03-filesystem-layer.md#2-records-per-operation), [open unlink](format/open-unlink.md).
- On the first extra hard link of an inode without sibling records, allocate two ids from `apfs_next_obj_id`, original first. Add an `XF_DO_NOT_COPY` sibling-id field to each entry, a sibling link keyed by inode and sibling id with the entry's exact parent and name, and a sibling map from each id to the inode. Further links allocate one id, including when the only surviving entry already has one. Increment `nlink`, the new parent's child count and its generation, and update times as in the census. The volume counts the inode once. Renaming a linked entry keeps its sibling id and changes that link's parent and name. The inode's primary parent and name follow the lowest surviving sibling id. Step C unlink retains the surviving sibling records at one link and removes them at the last public unlink. [Link census](format/census/link.md), [unlink-linked census](format/census/unlink-linked.md), [filesystem note §7](../research/notes/write/03-filesystem-layer.md#7-hard-links).
- Store ordinary user attributes embedded when the value and catalog record fit the embedded limit. For a larger value, take a fresh stream id, set flags 0x11, write file extents under that id and give new physical extents that same owner and count one. The attribute carries the stream size and block-rounded allocation, with both byte counters zero. An attribute stream has no stream-id record. For replacement or removal, retire the old stream through Step C, in the same transaction as the record change. Update the target's change time. The creation census records changes to the private directory's times and generation by two. Capture replacement and removal for that bookkeeping. The ordinary resource fork has a separate observed stream flag (0x01) and affects the inode's fork flags. Require a separate test of setting, replacing and removing it. [Small attribute](format/census/setxattr-small.md), [large attribute](format/census/setxattr-large.md), [removal](format/census/removexattr.md), [filesystem note §6](../research/notes/write/03-filesystem-layer.md#6-extended-attributes).
- Create a FIFO, socket or device node as macOS 27 and 26 do: an entry of its `DT_` type, an inode with no data stream, `default_protection_class` 4 and, for a device, an `INO_EXT_TYPE_RDEV` field after the name holding macOS's `dev_t`, major << 24 | minor, counted in `num_other_fsobjects`. The mount converts device numbers between that and the Linux kernel's encoding. An encrypted volume gets the same records, its catalog nodes encrypted as for any other change. Hard links to these nodes use the same sibling records as regular files, with the node's type in the new entry. The device field stays with the inode, and only its last unlink decreases `num_other_fsobjects`. [mkfifo](format/census/mkfifo.md), [mknod-chardev](format/census/mknod-chardev.md), [mknod-blockdev](format/census/mknod-blockdev.md), [socket](format/census/socket.md), [enc-mkfifo](format/census/enc-mkfifo.md), [special-node link census](format/census/README.md#hard-links-to-special-nodes).
- For `chmod` update mode and change time. For `utimens` follow the census, including moving creation time back when the new modification time precedes it. Neither advances the write generation. In default owner mode, `chown` succeeds after permission checks with the stored ids intact. New objects carry 99:99 in mounter ownership mode. With `--owner=disk`, store the caller's uid and use the parent's gid under `S_ISGID` or the caller's gid otherwise. A new directory inherits the bit in either ownership mode. Store each authorized `chown` field supplied, preserving the other field. [Set-group-ID creation](format/setgid-creation.md). Check ctime and set-id behavior against the mount's POSIX tests. Capture FIFO, character-device and block-device creation before enabling those `mknod` types, including the dirent type, inode mode and device field and the volume's other-object count. [Mode census](format/census/chmod.md), [time census](format/census/utimens.md), [ownership and inode fields](../research/notes/write/03-filesystem-layer.md#3-inodes), [#85](https://github.com/thatjuan/russet/issues/85).

### Refusals and captures

| Condition | Result |
|---|---|
| Write-ineligible volume, including snapshots, device mounts while the switch is off, or a volume with an unsupported incompatible bit that the reader can mount | `EROFS`. Reader-level incompatible formats retain their mount refusal. |
| Dataless, purgeable or pending-purgeable inode, restricted directory-statistics or sync-root change, protected filesystem attributes (`com.apple.fs.*`, `com.apple.decmpfs` or the compression fork) | `EPERM`. |
| POSIX ACL attributes (`system.posix_acl_access` and `system.posix_acl_default`) through the Linux mount | `EOPNOTSUPP` on set, get and remove. |
| Unverified reservations, clone layouts or ordinary fork mutation | `EOPNOTSUPP` until the relevant capture passes. |
| Unknown compression codec or unsupported compressed clone | `EOPNOTSUPP` for conversion. Malformed compression or inconsistent stream references return `EIO`. |
| Explicit `fallocate` modes and Linux reflink requests | `EOPNOTSUPP`. Ordinary copies create private data. |
| Invalid range or name, including a hash that russet cannot guarantee for a new or renamed entry | `EINVAL`. A range exceeding the representable file size returns `EFBIG`. An overlong name returns `ENAMETOOLONG`. |
| Unsupported rename flags, unsupported attribute positions or flags, and hard links to directories | Keep the existing `EPERM` for unsupported rename flags and `EINVAL` for unsupported attribute positions or flags. Directory hard links return `EPERM`. |
| Fresh blocks, pins, queue slots or metadata exceed the available commit budget after retry | `ENOSPC`. A failed pre-commit read-back or I/O returns `EIO` and stops writing. |

The per-file rules also apply to the source and replacement target of rename and to the directories that contain them. [Volume and per-file eligibility](#what-a-read-write-mount-accepts), [name rules](format/names.md), [Step C](https://github.com/thatjuan/russet/pull/146), [refusal research](../research/notes/write/04-encryption-compression-refusals.md#refusals).

Run these as one-operation before-and-after captures on image files in both tested macOS VMs. Use the [census harness](format/census/README.md) for record diffs. Record each experiment's script and findings under the existing harness and `docs/format/` before enabling its disputed case. Include logical bytes as well as records, with `fsck_apfs -n -W` and a full checker pass.

| Capture | What it must settle |
|---|---|
| Append, write beyond EOF, unaligned shrink and regrow. Repeat after explicit macOS preallocation on plain and encrypted volumes. | EOF tail bytes, logical and allocated sizes, extent flags and physical references before and after filling or trimming a reservation. If neither VM emits the new flag, keep 0x80 write-ineligible. |
| Write and shrink an original and a clone, including a retained middle or suffix, after the peer departs, and after an earlier split. Include encrypted clones. | Stream ids, both counts, owners, clone flags and volume clone bookkeeping, zero truncation, retained bytes and tweaks. Require a working fixture for any clone-group layout before admitting it. |
| Patch or resize each compression storage form, and capture a compressed clone separately. | The ordinary stream, removal of actual payload attributes and their references, unrelated attributes, resource-fork flags and peer contents. Capture same-size truncate and writable open to document the chosen API difference. |
| Replace tracked files and directories. Replace a tracked file held open, and replace one tracked file with another when the target has another link. Rename primary and non-primary links and re-link after returning to one link. | Document-id transfer and survival, index updates and sibling-id retention. The [document-id](format/document-ids.md) and [hard-link](format/census/link.md) censuses record these cases. |
| Set, replace and remove ordinary resource forks and user attribute streams, including an embedded-to-stream replacement and the boundary around 3,804 bytes. Create FIFO and device nodes. | Attribute flags and ownership, inode 3 bookkeeping and resource-fork flags, and the exact special-node records before supporting these shapes. |

### Step D gate

Extend the delta checker beyond session-created inodes. For every changed stream, derive the expected bytes from the pre-operation view and the requested operation. Reopen the candidate through the normal reader. Compare the new blocks and the kept bytes on both sides of each split, validate the retained logical-to-physical mappings and tweaks against the prior stream, and confirm zeroes at newly exposed EOF and in holes. Compare changed reference-count intervals with all affected streams. A compressed conversion compares the entire resulting stream. A deliberately mis-sliced mapping or wrong retained tweak must fail even if structural checks pass. [#84](https://github.com/thatjuan/russet/issues/84), [#86](https://github.com/thatjuan/russet/issues/86), [encrypted-extent control A](format/encrypted-extents.md#results).

Keep the frozen gate counts and Step A's manifest and crash verdicts. Add 100,000 sequences on damaged images and sample three-operation crash workloads. On plain and encrypted images, bias the model toward extent boundaries, writes across several extents, holes, append after shrink, and truncate one byte either side of a block boundary. Compare complete files, clone peers in both directions, all hard-linked names and streamed attribute values. Check that no committed data block was overwritten in place, and that a crash during conversion leaves the complete compressed original or the complete ordinary result. Run `fsx` for an hour each on plain and encrypted images through FUSE, plus `pjdfstest` and applicable generic `fstests`. Include the 500-round soak and same-seed differential run against macOS. Record exact refusals alongside the results. [Step A gate](gates/step-a.md), [#84](https://github.com/thatjuan/russet/issues/84), [Step D gate](https://github.com/thatjuan/russet/issues/87).
## The FUSE server

*Step A uses a plain mount of an image; `fuseblk` arrives with stage 2.*

- Write-through, 1 MiB requests, no writeback cache. Direct device writes.
- On a read-write mount: negative directory entries get a zero lifetime; `FUSE_ATOMIC_O_TRUNC` is not negotiated; `open` and `release` are counted, so that a file unlinked while open is kept until its last release.
- `fsync`, `fsyncdir` and `flush` are implemented and never answer `ENOSYS`.
- `statfs` reports free space after the current transaction's allocations, with queued blocks counted as free.
- Device mounts (stage 2) are made by russet's parent process as `fuseblk`, as root, so the kernel holds the device and sends `FUSE_DESTROY` synchronously; the server replies only after its last commit. This needs a `fuser` release newer than 0.19.0, which replies before running the handler.
- For mounts that cannot be `fuseblk` (image files, unprivileged), `russet unmount <mountpoint>` commits, unmounts and returns only when the server has exited. A plain `umount` there does not wait, and the mount says so when it is made.
- The server warns when a device reports no write cache.
- A process the server starts while it holds a device (such as `fusermount`) shares the device's exclusive hold until it executes its program. A reopen in that window finds the device held ([issue 98](https://github.com/thatjuan/russet/issues/98)).

## Verification

Built before the writer, and run against macOS's own images first: every check must pass on everything macOS has written, and every check has a deliberately damaged image it must flag.

| Part | What it is | Catches |
|---|---|---|
| Model | The expected tree and contents after a sequence of operations | Wrong contents, the one failure no structural checker sees |
| Checker, full | A walk of all metadata asserting nine invariants ([checker.md](format/checker.md)) | Double allocation, leaks, bad counts, dangling identifiers, disorder, the rules `fsck_apfs` enforces on keys, empty nodes and inode flags |
| Checker, delta | The same invariants over objects carrying the candidate xid, run before every commit | The same, in proportion to the transaction |
| Guard device | Refuses a write to a committed block | In-place damage, by construction |
| macOS round trip | `fsck_apfs -n -W`, mount, manifest; macOS writes; russet reads and writes again. macOS 27 and 26 | Anything macOS rejects or reads differently |
| Crash states | From a recording device: every prefix of the write log, subsets of unflushed writes, torn writes | Bad ordering, missing flushes |
| Operation fuzzer | Seeded sequences against the model, on clean and on damaged images | Whatever the hand-written tests did not think of |
| Census | The record kinds and fields macOS writes for an operation, against ours ([format/census/](format/census/README.md)) | Undocumented conventions |

A crash state must open as exactly the state before or after a commit, pass the full checker, and hold everything whose `fsync` had returned. A file still open and unsynced at a commit is expected with the part of its writes that commit published; a workload's `commit` operation stands for the timer. On a damaged image no block allocated in the original may change.

`russet-write` has a `crash` feature for the test runner. It generates ordered prefixes, subsets immediately before flushes and after `fsync` returns, and torn writes at 512-byte boundaries. Each small interval gets every subset up to ten writes. Larger intervals get 200 deterministic subsets, including the empty and full sets. Each subset has one seeded persistence order. Each worker replays onto its own memory device, opens the result with the reader, runs `check::full`, and compares the visible tree and file and attribute content hashes with the models. Each verdict also checks the contents promised by the return markers at that point. The acceptance experiment records the test log and runs both fault controls. See [the results](format/acceptance.md#crash-states-on-spider).

Each `opfuzz crash` workload also has its release order proved over its whole log, which covers every crash state drawn from it (`crash::release_order`). After every flush that publishes a checkpoint, each block the transaction wrote must have been free and unqueued in the checkpoint before it. That checkpoint was durable, so the one that freed the block was too. Each block that left the main queue must have been freed two or more transactions earlier, and no block of the starting checkpoint's metadata may be written or released during the session. The container's fixed areas are left out, since they are rewritten in place or as a ring. Behind `russet-core`'s `crash` feature, `check::allocation` reads a checkpoint's space manager and `check::metadata` the blocks its objects hold; the proof walks the metadata of the starting checkpoint only.

The writer supplies an adapter that executes `russet-model` operations and returns their results. Feed all device writes and flushes through `RecordingDevice` beneath the guard and call `mark_synced` at each successful `fsync` or `fsyncdir` return, with the operation's zero-based index in that workload. Run one candidate commit at a time. Supply the starting image and its model alongside the operations included in that commit. When exercising a sequence of commits, capture those inputs at each boundary. Use raw stored owner and group IDs and known hashes for the starting content. Encrypted test volumes also need their volume key.

`fsck_apfs` and the checker each catch what the other misses. `fsck_apfs` passed a queued block marked free, which the checker flags. The checker had passed the three defects the acceptance experiment found, until it learnt their rules. Every round trip therefore runs both, and `fsck_apfs` checks encrypted volumes only while they are unlocked, never with `-F`, which reports good volumes corrupt.

## Experiments

Each was a script and a byte comparison, run on macOS through the harness, with its findings in `docs/format/`.

| # | Experiment | Page | What it settled |
|---|---|---|---|
| 1 (#48) | Commit order: thirty synced commits on a 40 MiB image | [commit.md](format/commit.md) | The order and flush points; block 0 only at unmount; ring wrap; rollback must save the pool. Maps of several blocks came later (#167). macOS 27 and 26 |
| 2 (#55) | Acceptance: hand-built create-only commits, `fsck_apfs`, a macOS mount that writes, `fsck_apfs` again | [acceptance.md](format/acceptance.md) | Accepted, with three rules: index keys, `INODE_NO_RSRC_FORK`, no empty leaves. Split points, an unreleased queue, the stamp and a stale block 0 accepted. macOS 27 and 26 |
| 3 (#49) | Free queues: create and delete a 1 MiB file 200 times, and more | [free-queues.md](format/free-queues.md) | The pool's release rule; the main queue's three release triggers and its bound. macOS 27 and 26 |
| 4 (#50) | Encrypted extents: patched `crypto_id` and flags | [encrypted-extents.md](format/encrypted-extents.md) | `crypto_id` is the tweak and nothing else; flag 0x01 required. The design's rule stands. macOS 27 and 26 |
| 5 (#51) | Scale: sparse images from 1 GiB to 8 TiB | [space-manager-scale.md](format/space-manager-scale.md) | The shapes and their formulas; what a commit rewrites across chunk-info and address blocks; zones stay zero. macOS 27 |

## Stages and gates

The round-trip counts were confirmed on 2026-11-25; the others are starting values.

| Gate | Passes when | Time on the hardware we have |
|---|---|---|
| Step (A, B, C, D each) | 1 million fuzzed operation sequences with no invariant failure or model mismatch; 1,000 clean macOS round trips on each of macOS 27 and 26; every crash state of all one- and two-operation workloads valid | Round trips: about 1 to 1.5 hours, the releases in parallel |
| Stage 1 exit, after A and B | 100 million fuzzed sequences; 10,000 round trips per macOS release; 1,000 crash states accepted by macOS; images of 8 GiB and 1 TiB exercised | Round trips: about 9.5 to 14 hours |
| Stage 2 entry | Unplug tests on three USB bridges and one hard disk; the `fuseblk` unmount shown to wait; the release of session-allocated blocks from F+2 built and through a step's round trips | |
| Stage 2 exit | Eight weeks with no corruption defect; two macOS releases absorbed | |

In runs of 200 round trips, macOS 27 reached 1,060 an hour on `host:main-mac` and macOS 26 reached 772 an hour in its VM, including a revert every 50 rounds. The releases run in parallel, so the slower one sets the gate time. Apple's licence allows two macOS guests on main-mac, so round trips cannot be spread over more VMs. The crash runner judges about 326 states a second on spider, so the crash states of a gate take minutes. The fuzzer's rate is not measured yet. Both run on spider, in parallel with the VMs. [Round-trip measurements](../harness/README.md#measured-rate), [crash results](format/acceptance.md#crash-states-on-spider).

A new macOS release is read-only until it has passed the step gate, and is then added to the tested list.

## Open points

What the experiments left unknown, and what the writer does meanwhile.

| Unknown | Meanwhile |
|---|---|
| What a free queue's node limit bounds: macOS passed it by up to six nodes during a large delete, and `fsck_apfs` accepted that ([large-delete.md](format/large-delete.md#the-small-volume)) | Never come within one node of the limit: stop committing and drop to read-only |
| The main queue's size trigger as a formula (about 500 blocks on 40 MiB, above 4,583 on 1.2 GiB) | Nothing depends on it while the writer does not release the main queue |
| A write behind a second address block; containers above about 2.9 TiB | Refuse address blocks |
| Pool bitmaps of more than two blocks | Refuse them |
| Which media enable allocation zones, and when macOS rotates their boundaries ([#220](https://github.com/thatjuan/russet/issues/220)) | Use the current zones for small requests and preserve the entire table |
| Finder's view of a volume we wrote; Spotlight on a host Mac | Nothing: macOS 27 in the VM mounted and indexed the volume without complaint |
| Whether macOS accepts a queue from which the writer released its own blocks at F+2 | Built and round-tripped before stage 2 opens; until then step A releases nothing |

## What stays out

Snapshots, volume groups, sealed and system volumes, more than one volume per container, Fusion, per-file keys, compression of new data, the writeback cache, and any change to keybags or FileVault state.
