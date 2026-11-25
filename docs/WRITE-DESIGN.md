# Write support

This is the design for writing to APFS volumes with russet. The evidence behind it is in [research/WRITE-REPORT.md](../research/WRITE-REPORT.md), [research/notes/write/](../research/notes/write/) and the experiments' pages in [format/](format/); the decisions it rests on were taken on 2026-11-24 from that report's list. Built so far: the device layers under [Code layout](#code-layout), `russet-model`, and the full checker of `russet-core::check` ([format/checker.md](format/checker.md)).

The five experiments on macOS are done, and this revision of 2026-11-25 applies what they found ([Experiments](#experiments)). Two of their confirmations on macOS 26.6.2 are still pending; each is marked **(macOS 26 pending)** where it applies. The design is fixed once Juan has settled the decisions below and those confirmations are in.

## Decisions for Juan

1. **Releasing the main free queue.** The accepted design never releases a main-queue entry in steps A and B. macOS accepts that: it mounted a volume whose queue had grown to 2,112 blocks over 200 of our commits, and released all of them by its own 33-transaction rule ([acceptance.md](format/acceptance.md)). What the rule costs a user is a cap on commits, and freed space that stays out of use until the volume is next mounted on macOS ([free-queues.md](format/free-queues.md)).
   - The cap counts commits, not files. A commit happens at each `fsync`, five seconds after a change and one second after writing goes idle, and at unmount. A create-only commit queues about seven blocks of old metadata in 1 to 7 entries, about 1.6 in the acceptance runs. The queue's tree may not exceed its node limit, which is 3 on 40 MiB, 6 on 100 MiB, 116 at 1 GiB, 136 to 139 at 1.2 GiB and 512 from 20 GiB up. A leaf holds about 144 entries, so the cap is about 180 commits on 40 MiB, 450 on 100 MiB, 12,000 at 1.2 GiB and 46,000 on 20 GiB or more.
   - A user copying files with `cp` or a file manager makes about one commit every five seconds while the copy runs. At 46,000 commits that is over two days of continuous copying, so the volume fills long before the cap matters, on any container above about 1 GiB. A program that calls `fsync` after each file (`git`, `rsync --fsync`, package managers, editors saving) makes one commit per file. It reaches the cap after about 46,000 files on a large volume, and after a few hundred on a very small image.
   - Freed space does not come back during the session. Deleting a file the session created (step A allows it) queues its data, so copying a 1 GiB file, deleting it and copying it again needs 2 GiB. The metadata queued by creates is small: 46,000 commits hold about 1.3 GB until macOS mounts the volume.
   - At the cap, or at the free-space floor, the writer makes no further commit: the mount drops to read-only and says to mount the volume on macOS once, which releases the queue.
   - Options: (a) never release, as accepted; (b) release, from F+2, only blocks this session both allocated and freed, which keeps `russet rollback` exact because the pre-mount state never referenced them; (c) release everything from F+2 as macOS does, except blocks the pre-mount state references, which must stay queued for rollback. F+2 is the earliest both macOS releases were seen to use (macOS 27 also uses F+1).
   - **Recommendation:** (a) for step A's first gate on images, then (b) before stage 2, when real users meet it, since (b) removes the "deleted space does not come back" surprise at little cost. (c) comes with step C, whose deletes of pre-existing files need it.
2. **The largest container a read-write mount accepts.** Containers up to 15.75 GiB have one chunk-info block. Up to about 1.3 TiB they have several, listed in the space manager with a one-block internal-pool bitmap. From somewhere between 2 and 2.9 TiB an address block appears ([space-manager-scale.md](format/space-manager-scale.md)). External disks of 2 TB and more are common.
   - Options: step A accepts only one chunk-info block, and several are added before the stage 1 exit, whose gate already asks for a 1 TiB image; or several are accepted from step A; or address blocks are added before stage 2.
   - **Recommendation:** one chunk-info block for step A's gate, several before stage 1 ends, and address blocks refused until an experiment has written near the end of a container above 3 TiB. The experiments could not do that write: preallocating 7.9 TiB fails at once, so its absence is an open point.
3. **The gates' counts, given their time.** A step's gate asks for 1,000 round trips per macOS release, and the stage 1 exit for 10,000. Estimated from the harness's measured steps (`harness/README.md`), a round trip takes 12 to 16 s per VM, with both releases running at once. That puts a step's gate at 3 to 4.5 hours of VM time and the stage 1 exit at 1.5 to 2 days, with nothing else using the VMs. The round-trip runner of issue 59 will give the measured rate. **Recommendation:** keep the counts; they fit in a night and a weekend.
4. **Freezing before macOS 26 confirms.** The acceptance experiment's macOS 26 pass, and `fsck_apfs` on macOS 26 for the checker's three newest faults, wait for VMPal on main-mac. **Recommendation:** fix the design on macOS 27's evidence, keep macOS 26 off the tested list until those runs pass, and let step A's gate require them.

## What is being built

A read-write mount that is off unless asked for, built in steps, each proven against macOS before the next starts.

| Step | Adds | Still refused |
|---|---|---|
| A. Create-only | New files, directories and symlinks, and data and attributes on them. Rename, rewrite, truncate and removal of what this mount session created | Any change to a file or directory entry that existed before the mount |
| B. The same on encrypted volumes | Encrypted extents and catalog nodes on one-key volumes | |
| C. Delete | Unlink and rmdir of anything; freeing data; reference counts | Overwrite |
| D. Overwrite | Truncate, in-place and appending writes to existing files, rename over an existing name, hard links, breaking clones, rewriting compressed files | Snapshots, and every volume kind listed under "What a read-write mount accepts" |

Where it may run:

| Stage | Where | Entry |
|---|---|---|
| 1 | Image files only. A block device is refused | Each step's gate |
| 2 | Block devices, as root, with `--read-write --i-have-a-backup` and a printed warning | The stage 1 exit gate, after steps A and B |
| 3 | Block devices with no acknowledgement | The stage 2 exit gate |

Read-write is never the default at any stage. Steps C and D are built after stage 2 opens, on images first, each behind its own gate. The gates are under [Stages and gates](#stages-and-gates).

Fixed by decision: new files are never compressed; a compressed file's content is not changed until step D; new files are stored with owner and group 99; `fsync` is a group commit; device writes need root and a `fuseblk` mount.

## Two rules everything else serves

1. **Nothing reachable from the committed checkpoint is ever overwritten.** A transaction writes only to blocks the committed state calls free, to internal-pool blocks the pool may reuse, and to checkpoint-ring slots outside the committed checkpoint. Its blocks are invisible to any mount until one superblock is written.
2. **Every commit is checked before that superblock is written.** The candidate state is read back from the device through the reading code and checked. A failure abandons the transaction, with nothing to undo, and the mount drops to read-only.

Rule 1 is enforced twice: by the allocator, and by a guard on the device that knows the committed allocation and refuses any other write, whatever the writer's logic asked for. The acceptance experiment wrote every commit through that guard ([acceptance.md](format/acceptance.md)).

## What a read-write mount accepts

`--read-write` is honoured only when every test below passes. Otherwise the mount is made read-only and the reason is printed.

- One volume in the container, role none, not sealed, not in a volume group, no snapshots and no revert pending.
- Unencrypted (step A), or one-key software encryption, unlocked (from step B). No encryption, decryption or key-rolling transition; no per-file keys; no hardware crypto; no Fusion.
- Cleanly unmounted: block 0 matches the newest checkpoint. The reaper is idle: `nr_completed_id + 1` equals `nr_next_reap_id`, `NR_CONTINUE` is clear and no reap list holds entries.
- Last written by a macOS release on the tested list (read from `apfs_modified_by`), or by russet. The list is macOS 27.2.1; macOS 26.6.2 joins it when its acceptance run passes **(macOS 26 pending)**.
- No feature bit, record kind or flag the writer does not implement, anywhere the writer looks.
- A contiguous checkpoint area whose newest checkpoint has one map block ([commit.md](format/commit.md)).
- A space manager of a tested shape ([space-manager-scale.md](format/space-manager-scale.md)): first, one chunk-info block, no address block, a one-block internal-pool bitmap, every allocation-zone record zero and no tier-2 device, which is every container up to 15.75 GiB; then, once tested, several chunk-info blocks listed directly in the space manager with a one-block pool bitmap, up to about 1.3 TiB. Address blocks and pool bitmaps of more than one block are refused until exercised (decision 2).
- A main free queue well inside its node limit, with room for the session's commits (decision 1).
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
- The blocks a commit takes are taken in one run where the bitmap allows it. Old copies freed together by the next commit then form one queue entry, which is what keeps macOS's queues short.
- Old copies of metadata the transaction replaces go on the main free queue under the transaction's xid, with their bits still set, as extents: a value with the length, or a ghost for one block. In steps A and B the writer never releases a main-queue entry (decision 1). macOS releases them on its next mount, every entry older than 33 transactions.
- The bound on the main queue is its tree's node limit (`sfq_tree_node_limit`). A leaf holds about 144 entries with values, and a tree within limit L about (L − 1) × 144. When the queue's tree would come within one node of its limit, or free space would fall below the floor, the writer makes no further commit and the mount drops to read-only, saying that a mount on macOS releases the queue.
- The free queues' trees are ephemeral objects: every node is in the checkpoint map and rewritten in the data ring at every commit. A queue that outgrows one node becomes an index root over leaves, each leaf a new ephemeral object with an identifier from `nx_next_oid`.
- The internal pool's queue is released by the writer. In the commit with xid X, when the commit needs pool blocks and the pool has none free, the oldest pool-queue entries are released, never one with an xid above X − 2. That matches macOS, whose ages come from the pool's size: 2 with a six-block pool, 15 with a 33-block pool.
- Each commit writes a new bitmap block for every chunk whose bitmap changed, and a new copy of every chunk-info block that holds such a chunk, each in a pool block, and updates each rewritten chunk-info block's address in the space manager. Chunk-info blocks with no changed chunk keep their block and xid. A chunk with no allocation has no bitmap block until its first allocation. The commit takes the next slot in the pool bitmap ring and updates the free counts. Counts are recomputed from the bitmaps and compared, not incremented blindly.
- The accounting identities found in the fixtures are asserted at every commit: allocated bits equal the volumes' allocation counts plus the queues plus the fixed areas, and `sm_free_count` equals the clear bits.
- statfs counts the blocks on the main queue as free, as macOS's does. A write that the queued blocks would satisfy, but the bitmap cannot, returns `ENOSPC`.

### Objects and B-trees

From [acceptance.md](format/acceptance.md).

- A changed catalog node is written to a new block and its mapping replaced in the volume's object map. Its ancestors are not copied unless a split reaches them. Object-map nodes are physical, so a changed one is copied together with the path to its root.
- The root of a tree is rewritten whenever its tree info changes. Every insert and removal changes the record count, and every split the node count, and the checker and `fsck_apfs` compare both with the tree.
- Inserts split a full node in two at the midpoint by bytes. `fsck_apfs` and macOS accepted that split at a full root-directory leaf and at the catalog's last leaf. A root that splits becomes an index node over the two halves.
- An index entry's key equals its child's first key, in every tree, after every insert, replacement and removal. Keeping it within the bounds the parent sets is not enough: `fsck_apfs` rejects a key below the child's first ("minkey is less than index 0 (should be equal)").
- Deleting a record leaves a node as sparse as it becomes; nodes are not merged. A leaf may keep one record, but not none: `fsck_apfs` rejects an empty node below the root ("invalid btn_nkeys (0)"). When a removal empties a leaf, the leaf is taken out of the tree: its index entry, its object-map mapping and its block go, and the tree's node count drops by one. A removal that would also empty the leaf's parent is refused (open point).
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
7. Block 0 is rewritten only at clean unmount: after the last commit's second flush, as a copy of its superblock, followed by a third flush. A crash leaves block 0 behind the newest checkpoint, which a mount finds in the ring; `fsck_apfs` and macOS accepted a stale block 0.

macOS writes in the same order, with the same two flushes, on macOS 27 and 26. It also writes nothing at mount until the first change, and so does the writer. The order within the group before the first flush carries no meaning, since nothing orders it but the flush. The checkpoint map is one block: four or five ephemeral objects on a small container, and more only while a free queue spans several nodes, well below the 101 a block holds.

A failed write or flush is fatal: the server stops writing and the mount becomes read-only. An abandoned transaction leaves blocks written in free space; nothing references them.

Before the first commit of a mount, block 0, both checkpoint rings, the internal pool and its bitmap ring are saved to a file beside the image (or under `/var/lib/russet` for a device). `russet rollback` restores them, which returns the container to its state before the mount exactly, as long as macOS has not written to it since. The pool and its ring are needed because the pool is reused from F+2: the third commit of a mount overwrites the chunk-info block that the pre-mount checkpoint names. For the same reason only three of the four checkpoints in the descriptor ring are ever usable. No block the pre-mount checkpoint references is ever released during the session, whichever way decision 1 goes.

### When a commit happens

- When a caller waits in `fsync` or `fsyncdir`: the next commit includes its file, and all waiters share it.
- Five seconds after the first uncommitted change, and one second after writing goes idle (starting values).
- When staged metadata passes a size bound.
- At unmount, at `FUSE_DESTROY`, and on `SIGTERM`, before the server exits.

A file that is still open for writing and has not been synced is left out of a timed commit, so that a program which writes a file and patches its header before closing never meets a committed block of its own. Its data is already on the device; its records wait.

## Catalog operations in step A

| Request | Writes |
|---|---|
| `create` | An inode (with its name field and `internal_flags` 0x8000) and a directory entry under the name's hash; the parent's child count and times; the volume's file count and next identifier |
| `mkdir` | The same, with the directory count |
| `symlink` | The same, plus the target attribute; the symlink count |
| `write` to a session-created file | A file extent and a physical-extent record with a reference count of one for each new run; the data stream's sizes; the allocation counters. A gap leaves a hole and sets the sparse flag and field |
| `setxattr` on a session-created file | An embedded attribute. A value too large to embed is refused in step A |
| `setattr` on a session-created file | Mode and times. Ownership stays 99:99 on disk |
| `rename`, `unlink`, `rmdir`, rewrite and truncate of a session-created object | Record removals and replacements. Every block freed was allocated by this session, so a wrong free cannot reach a file that existed before the mount |

Anything else answers `EPERM` when the target existed before the mount, and `EROFS` when the mount has fallen back to read-only. Hard links, device nodes and FIFOs wait for step D.

Session-created objects are tracked by inode identifier in memory. The set is empty after a remount, and everything on the volume is then pre-existing.

Every new inode has `INODE_NO_RSRC_FORK` (0x8000) in `internal_flags`, directories included. macOS sets it on every inode it creates ([census](format/census/create.md)), and `fsck_apfs -W` fails a volume where it is missing.

Every operation updates the times and generation counters macOS updates for it, as the census records them ([format/census/](format/census/README.md)), where it differs from the report's table:

- `write_generation_counter` moves once per `write` call, not once per operation. It does not move on `chmod` or on setting times.
- Setting a modification time earlier than the creation time moves the creation time back to it.
- An empty file has no data-stream field and no stream-id record until its first data.

On the first change of a mount the writer records `russet (<version>)` in `apfs_modified_by`, shifting the history as macOS does. macOS accepted the stamp, and also accepted a commit without one, so `fsck_apfs` does not require it. macOS itself stamps at every read-write mount, change or not. The writer stamps only when it commits a change, since a mount that changes nothing writes nothing.

`.fseventsd` is left alone in steps A and B. Emptying it means deleting files that already existed, which create-only cannot do; it is done from step C. A volume with an event log, given our commit and mounted on macOS 27, logged no gap or rescan beyond what the same image logged without our commit, and Spotlight indexed our file ([acceptance.md](format/acceptance.md)).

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

## The FUSE server

*Step A uses a plain mount of an image; `fuseblk` arrives with stage 2.*

- Write-through, 1 MiB requests, no writeback cache. Direct device writes.
- On a read-write mount: negative directory entries get a zero lifetime; `FUSE_ATOMIC_O_TRUNC` is not negotiated; `open` and `release` are handled for files open for writing, so the server knows which files are still being written.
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

A crash state must open as exactly the state before or after a commit, pass the full checker, and hold everything whose `fsync` had returned. On a damaged image no block allocated in the original may change.

`russet-write` has a `crash` feature for the test runner. It generates ordered prefixes, subsets immediately before flushes and after `fsync` returns, and torn writes at 512-byte boundaries. Each small interval gets every subset up to ten writes. Larger intervals get 200 deterministic subsets, including the empty and full sets. Each subset has one seeded persistence order. Each worker replays onto its own memory device, opens the result with the reader, runs `check::full`, and compares the visible tree and file and attribute content hashes with the models. Each verdict also checks the contents promised by the return markers at that point. The acceptance experiment records the test log and runs both fault controls. See [the results](format/acceptance.md#crash-states-on-spider).

The writer supplies an adapter that executes `russet-model` operations and returns their results. Feed all device writes and flushes through `RecordingDevice` beneath the guard and call `mark_synced` at each successful `fsync` or `fsyncdir` return, with the operation's zero-based index in that workload. Run one candidate commit at a time. Supply the starting image and its model alongside the operations included in that commit. When exercising a sequence of commits, capture those inputs at each boundary. Use raw stored owner and group IDs and known hashes for the starting content. Encrypted test volumes also need their volume key.

`fsck_apfs` and the checker each catch what the other misses. `fsck_apfs` passed a queued block marked free, which the checker flags. The checker had passed the three defects the acceptance experiment found, until it learnt their rules. Every round trip therefore runs both, and `fsck_apfs` checks encrypted volumes only while they are unlocked, never with `-F`, which reports good volumes corrupt.

## Experiments

Each was a script and a byte comparison, run on macOS through the harness, with its findings in `docs/format/`.

| # | Experiment | Page | What it settled |
|---|---|---|---|
| 1 (#48) | Commit order: thirty synced commits on a 40 MiB image | [commit.md](format/commit.md) | The order and flush points; block 0 only at unmount; ring wrap; one map block; rollback must save the pool. macOS 27 and 26 |
| 2 (#55) | Acceptance: hand-built create-only commits, `fsck_apfs`, a macOS mount that writes, `fsck_apfs` again | [acceptance.md](format/acceptance.md) | Accepted, with three rules: index keys, `INODE_NO_RSRC_FORK`, no empty leaves. Split points, an unreleased queue, the stamp and a stale block 0 accepted. macOS 27; **macOS 26 pending** |
| 3 (#49) | Free queues: create and delete a 1 MiB file 200 times, and more | [free-queues.md](format/free-queues.md) | The pool's release rule; the main queue's three release triggers and its bound. macOS 27 and 26 |
| 4 (#50) | Encrypted extents: patched `crypto_id` and flags | [encrypted-extents.md](format/encrypted-extents.md) | `crypto_id` is the tweak and nothing else; flag 0x01 required. The design's rule stands. macOS 27 and 26 |
| 5 (#51) | Scale: sparse images from 1 GiB to 8 TiB | [space-manager-scale.md](format/space-manager-scale.md) | The shapes and their formulas; what a commit rewrites across chunk-info and address blocks; zones stay zero. macOS 27 |

## Stages and gates

The counts are starting values (decision 3).

| Gate | Passes when | Time on the hardware we have |
|---|---|---|
| Step (A, B, C, D each) | 1 million fuzzed operation sequences with no invariant failure or model mismatch; 1,000 clean macOS round trips on each of macOS 27 and 26; every crash state of all one- and two-operation workloads valid | Round trips: 3 to 4.5 hours, both VMs at once |
| Stage 1 exit, after A and B | 100 million fuzzed sequences; 10,000 round trips per macOS release; 1,000 crash states accepted by macOS; images of 8 GiB and 1 TiB exercised | Round trips: 1.5 to 2 days |
| Stage 2 entry | Unplug tests on three USB bridges and one hard disk; the `fuseblk` unmount shown to wait | |
| Stage 2 exit | Eight weeks with no corruption defect; two macOS releases absorbed | |

The times assume 12 to 16 s per round trip per VM, estimated from the harness's measured steps: push, check and pull of a small image 3 to 7 s, done twice, plus macOS's writes, and a revert of 30 to 40 s every 50 rounds. The two macOS VMs are the only ones the licence allows on main-mac, so round trips cannot be spread further. The crash runner judges about 326 states a second on spider ([acceptance.md](format/acceptance.md#crash-states-on-spider)), so the crash states of a gate take minutes. The fuzzer's rate is not measured yet. Both run on spider, in parallel with the VMs.

A new macOS release is read-only until it has passed the step gate, and is then added to the tested list.

## Open points

What the experiments left unknown, and what the writer does meanwhile.

| Unknown | Meanwhile |
|---|---|
| What macOS does when a free queue reaches its node limit; macOS's own rules never let it | Never come within one node of the limit: stop committing and drop to read-only |
| The main queue's size trigger as a formula (about 500 blocks on 40 MiB, above 4,583 on 1.2 GiB) | Nothing depends on it while the writer does not release the main queue |
| A checkpoint map of more than one block | Refuse a container whose newest checkpoint has one |
| A write behind a second address block; containers above about 2.9 TiB | Refuse address blocks (decision 2) |
| Pool bitmaps of more than one block (above about 1.3 TiB) | Refuse them |
| Allocation zones that are not zero | Refuse them |
| Removing a leaf whose parent it would leave empty | Refuse the removal (`EPERM`) |
| The acceptance experiment and the checker's three newest faults on macOS 26 **(macOS 26 pending)** | macOS 26 stays off the tested list |
| Finder's view of a volume we wrote; Spotlight on a host Mac | Nothing: macOS 27 in the VM mounted and indexed the volume without complaint |
| Whether a writer that releases its own blocks from F+2 (decision 1, option b) is accepted on every container size | Decided with decision 1, and tested before it ships |

## What stays out

Snapshots, volume groups, sealed and system volumes, more than one volume per container, Fusion, per-file keys, compression of new data, the writeback cache, and any change to keybags or FileVault state.
