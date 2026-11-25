# Write support

This is the design for writing to APFS volumes with russet. The evidence behind it is in [research/WRITE-REPORT.md](../research/WRITE-REPORT.md) and [research/notes/write/](../research/notes/write/); the decisions it rests on were taken on 2026-11-24 from that report's list. Built so far: the device layers under [Code layout](#code-layout), `russet-model`, and the full checker of `russet-core::check` ([format/checker.md](format/checker.md)).

Five experiments on macOS come before any of the writer is built, and this document is revised from their findings before it is treated as fixed. Each section that depends on one says so; [Experiments first](#experiments-first) lists them.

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

1. **Nothing reachable from the committed checkpoint is ever overwritten.** A transaction writes only to blocks the committed state calls free and to checkpoint-ring slots outside the committed checkpoint. Its blocks are invisible to any mount until one superblock is written.
2. **Every commit is checked before that superblock is written.** The candidate state is read back from the device through the reading code and checked. A failure abandons the transaction, with nothing to undo, and the mount drops to read-only.

Rule 1 is enforced twice: by the allocator, and by a guard on the device that knows the committed allocation and refuses any other write, whatever the writer's logic asked for.

## What a read-write mount accepts

`--read-write` is honoured only when every test below passes. Otherwise the mount is made read-only and the reason is printed.

- One volume in the container, role none, not sealed, not in a volume group, no snapshots and no revert pending.
- Unencrypted (step A), or one-key software encryption, unlocked (from step B). No encryption, decryption or key-rolling transition; no per-file keys; no hardware crypto; no Fusion.
- Cleanly unmounted: block 0 matches the newest checkpoint. The reaper is idle.
- Last written by a macOS release on the tested list (read from `apfs_modified_by`), or by russet.
- No feature bit, record kind or flag the writer does not implement, anywhere the writer looks.
- A contiguous checkpoint area, and a space manager of a tested shape ([docs/format/space-manager-scale.md](format/space-manager-scale.md)): first, one chunk-info block, no address block, a one-block internal-pool bitmap, every allocation-zone record zero and no tier-2 device, which is every container up to 15.75 GiB; then, once tested, several chunk-info blocks listed directly in the space manager with a one-block pool bitmap, up to about 1.3 TiB. Address blocks and pool bitmaps of more than one block are refused until exercised.
- Free space above a floor that covers the largest commit (starting value: 64 MiB or 2% of the container, whichever is larger).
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

## A transaction

A transaction is everything between two commits. It holds, in memory:

- the blocks it has allocated, on top of the committed bitmap;
- new and replaced metadata objects, keyed by object identifier, not yet assigned to blocks;
- the catalog operations applied so far, as changes to in-memory copies of the B-tree nodes they touch;
- the counters it has changed.

File data is written through to the device as it arrives, into blocks allocated at that moment, so running out of space is reported by the `write` that hits it. Metadata is written at commit.

### Allocation

*Depends on experiments 2, 3 and 5.*

- One lock for the container: volumes share the space manager.
- A block may be handed out only if its bit is clear in the committed bitmap and this transaction has not taken it. A block on a free queue has its bit set and is therefore never handed out.
- Old copies of metadata the transaction replaces go on the main free queue under the transaction's xid, with their bits still set. In steps A and B the writer never releases a main-queue entry: macOS does that when it next mounts. Experiment 3 says what bounds the queue; until then a mount is refused when the queue is near the size its node limit suggests.
- The internal pool is small (six blocks on a small container), so its queue must be released by the writer. A pool block is reused no earlier than two transactions after it was freed, which is the earliest macOS was seen to do it, unless experiment 3 shows a stricter rule.
- Each commit writes a new chunk-info block and bitmap block for every chunk it touched, takes the next slot in the pool bitmap ring, and updates the free counts. Counts are recomputed from the bitmaps and compared, not incremented blindly.
- The accounting identities found in the fixtures are asserted at every commit: allocated bits equal the volumes' allocation counts plus the queues plus the fixed areas.

### Objects and B-trees

- A changed catalog node is written to a new block and its mapping replaced in the volume's object map. Its ancestors are not copied unless a split reaches them. Object-map nodes are physical, so a changed one is copied together with the path to its root.
- Inserts split a full node in two at the midpoint by bytes. macOS's own leaves range from 13% to 97% full and `fsck_apfs` accepts them, so the writer does not imitate Apple's split points. Deleting a record leaves a node as sparse as it becomes; nodes are not merged. Whether an empty leaf is acceptable is settled by experiment 2, and until then the last record of a leaf is never removed.
- Every new object carries the transaction's xid, its identifier and type, and a checksum computed last.

### The commit

*Depends on experiment 1.*

1. Assign blocks to every staged metadata object and write them, with the new chunk-info and bitmap blocks.
2. Write the ephemeral objects (space manager, reaper, the two free-queue roots, any reap list) and the checkpoint map into the next slots of the two rings. Every checkpoint rewrites all of them, as macOS does. A commit that would reach the committed checkpoint's slots is refused.
3. Flush the device.
4. Check the candidate: open it from the superblock held in memory, reading from the device, and run the delta checker. On failure, abandon.
5. Write the container superblock into its ring slot.
6. Flush the device. The transaction is now durable: waiting `fsync` calls return, the guard takes the new allocation as committed, and the transaction's frees count as queued.
7. Block 0 is rewritten only at clean unmount.

A failed write or flush is fatal: the server stops writing and the mount becomes read-only. An abandoned transaction leaves blocks written in free space; nothing references them.

Before the first commit of a mount, block 0 and both checkpoint rings are saved to a file beside the image (or under `/var/lib/russet` for a device). `russet rollback` restores them, which returns the container to its state before the mount exactly, as long as macOS has not written to it since.

### When a commit happens

- When a caller waits in `fsync` or `fsyncdir`: the next commit includes its file, and all waiters share it.
- Five seconds after the first uncommitted change, and one second after writing goes idle (starting values).
- When staged metadata passes a size bound.
- At unmount, at `FUSE_DESTROY`, and on `SIGTERM`, before the server exits.

A file that is still open for writing and has not been synced is left out of a timed commit, so that a program which writes a file and patches its header before closing never meets a committed block of its own. Its data is already on the device; its records wait.

## Catalog operations in step A

| Request | Writes |
|---|---|
| `create` | An inode (with its name field) and a directory entry under the name's hash; the parent's child count and times; the volume's file count and next identifier |
| `mkdir` | The same, with the directory count |
| `symlink` | The same, plus the target attribute; the symlink count |
| `write` to a session-created file | A file extent and a physical-extent record with a reference count of one for each new run; the data stream's sizes; the allocation counters. A gap leaves a hole and sets the sparse flag and field |
| `setxattr` on a session-created file | An embedded attribute. A value too large to embed is refused in step A |
| `setattr` on a session-created file | Mode and times. Ownership stays 99:99 on disk |
| `rename`, `unlink`, `rmdir`, rewrite and truncate of a session-created object | Record removals and replacements. Every block freed was allocated by this session, so a wrong free cannot reach a file that existed before the mount |

Anything else answers `EPERM` when the target existed before the mount, and `EROFS` when the mount has fallen back to read-only. Hard links, device nodes and FIFOs wait for step D.

Session-created objects are tracked by inode identifier in memory. The set is empty after a remount, and everything on the volume is then pre-existing.

Every operation updates the times and generation counters the report's table lists for it. On the first change of a mount the writer records `russet (<version>)` in `apfs_modified_by`, shifting the history as macOS does.

`.fseventsd` is left alone in steps A and B. Emptying it means deleting files that already existed, which create-only cannot do; it is done from step C, once experiment 2 has shown how macOS treats a volume whose event log has a gap.

## Encrypted volumes (step B)

*Depends on experiment 4.*

- A new extent is encrypted in 512-byte units with the volume key, the tweak counted from the extent's first physical block. Its record stores that block as `crypto_id` and sets extent flag 0x01. Holes carry neither.
- A new or copied catalog node is checksummed in plaintext, encrypted with its own block address as the tweak, and mapped with the encrypted flag. Object maps, the extent-reference tree and superblocks stay plaintext.
- The keybags, unlock records, `apfs_meta_crypto`, the crypto flags and `nx_newest_mounted_version` are never written.
- Data always goes to newly allocated blocks.
- The pre-commit check decrypts every new extent with its recorded `crypto_id` and compares it with what was written: a wrong tweak on file data fails no checksum and would otherwise be silent.

## The FUSE server

*Step A uses a plain mount of an image; `fuseblk` arrives with stage 2.*

- Write-through, 1 MiB requests, no writeback cache. Direct device writes.
- On a read-write mount: negative directory entries get a zero lifetime; `FUSE_ATOMIC_O_TRUNC` is not negotiated; `open` and `release` are handled for files open for writing, so the server knows which files are still being written.
- `fsync`, `fsyncdir` and `flush` are implemented and never answer `ENOSYS`.
- `statfs` reports free space after the current transaction's allocations.
- Device mounts (stage 2) are made by russet's parent process as `fuseblk`, as root, so the kernel holds the device and sends `FUSE_DESTROY` synchronously; the server replies only after its last commit. This needs a `fuser` release newer than 0.19.0, which replies before running the handler.
- For mounts that cannot be `fuseblk` (image files, unprivileged), `russet unmount <mountpoint>` commits, unmounts and returns only when the server has exited. A plain `umount` there does not wait, and the mount says so when it is made.
- The server warns when a device reports no write cache.

## Verification

Built before the writer, and run against macOS's own images first: every check must pass on everything macOS has written, and every check has a deliberately damaged image it must flag.

| Part | What it is | Catches |
|---|---|---|
| Model | The expected tree and contents after a sequence of operations | Wrong contents, the one failure no structural checker sees |
| Checker, full | A walk of all metadata asserting the invariants of the report's section 7 | Double allocation, leaks, bad counts, dangling identifiers, disorder |
| Checker, delta | The same invariants over objects carrying the candidate xid, run before every commit | The same, in proportion to the transaction |
| Guard device | Refuses a write to a committed block | In-place damage, by construction |
| macOS round trip | In a VM: `fsck_apfs -n -W`, mount, manifest; macOS writes; russet reads and writes again. macOS 27 and 26 | Anything macOS rejects or reads differently |
| Crash states | From a recording device: every prefix of the write log, subsets of unflushed writes, torn writes | Bad ordering, missing flushes |
| Operation fuzzer | Seeded sequences against the model, on clean and on damaged images | Whatever the hand-written tests did not think of |
| Census | The record kinds and fields macOS writes for an operation, against ours | Undocumented conventions |

A crash state must open as exactly the state before or after a commit, pass the full checker, and hold everything whose `fsync` had returned. On a damaged image no block allocated in the original may change.

`russet-write` has a `crash` feature for the test runner. It generates ordered prefixes, subsets immediately before flushes and after `fsync` returns, and torn writes at 512-byte boundaries. Each small interval gets every subset up to ten writes. Larger intervals get 200 deterministic subsets, including the empty and full sets. Each subset has one seeded persistence order. Each worker replays onto its own memory device, opens the result with the reader, runs `check::full`, and compares the visible tree and file and attribute content hashes with the models. Each verdict also checks the contents promised by the return markers at that point. The acceptance experiment records the test log and runs both fault controls. See [the results](format/acceptance.md#crash-states-on-spider).

The writer supplies an adapter that executes `russet-model` operations and returns their results. Feed all device writes and flushes through `RecordingDevice` beneath the guard and call `mark_synced` at each successful `fsync` or `fsyncdir` return, with the operation's zero-based index in that workload. Run one candidate commit at a time. Supply the starting image and its model alongside the operations included in that commit. When exercising a sequence of commits, capture those inputs at each boundary. Use raw stored owner and group IDs and known hashes for the starting content. Encrypted test volumes also need their volume key.

## Experiments first

Each is a script and a byte comparison, run in a macOS VM through the harness, with its findings written to `docs/format/`.

| # | Experiment | Design points that wait on it |
|---|---|---|
| 1 | Commit order: thirty synced commits on a 40 MiB image, copying the backing file after each | The commit's order and flush points; when block 0 is written; how the data ring wraps; checkpoints with more than one map block |
| 2 | Acceptance: one hand-built create-only transaction, then `fsck_apfs`, a macOS mount that writes, and `fsck_apfs` again | Whether the whole approach is accepted: our split points, an unreleased main queue, the `apfs_modified_by` stamp, an empty leaf, a gap in the event log |
| 3 | Free queues: create and delete a 1 MiB file 200 times | When the pool queue may be released; what bounds the main queue; the whole of step C's freeing |
| 4 | Encrypted extents: whether `fsck_apfs` and the kernel require `crypto_id` to equal the block | Step B's extent rule |
| 5 | Scale: sparse images of 20 GiB and 8 TiB | Allocation across several chunk-info blocks and an address block; allocation zones; ring sizes; the largest container a read-write mount accepts |

## Stages and gates

The counts are starting values.

| Gate | Passes when |
|---|---|
| Step (A, B, C, D each) | 1 million fuzzed operation sequences with no invariant failure or model mismatch; 1,000 clean macOS round trips on each of macOS 27 and 26; every crash state of all one- and two-operation workloads valid |
| Stage 1 exit, after A and B | 100 million fuzzed sequences; 10,000 round trips per macOS release; 1,000 crash states accepted by macOS; images of 8 GiB and 1 TiB exercised |
| Stage 2 entry | Unplug tests on three USB bridges and one hard disk; the `fuseblk` unmount shown to wait |
| Stage 2 exit | Eight weeks with no corruption defect; two macOS releases absorbed |

A new macOS release is read-only until it has passed the step gate, and is then added to the tested list.

## What stays out

Snapshots, volume groups, sealed and system volumes, more than one volume per container, Fusion, per-file keys, compression of new data, the writeback cache, and any change to keybags or FileVault state.
