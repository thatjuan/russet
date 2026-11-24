# Write support for russet: research report

russet can gain write support, and the copy-on-write design of APFS gives a writer one large advantage: a transaction's new blocks sit in free space until one superblock is written, so the whole transaction can be checked before it takes effect and abandoned if the check fails. The risk is real all the same. Apple's reference documents how to read the format and leaves the allocator as struct listings; the only open driver that modifies live volumes was still receiving corruption fixes this month; and no closed driver has an independent test behind its claims.

Our recommendation is to build the writer in stages: first new files only, on plain single-volume containers, on image files, with every commit verified before it lands; then the same on software-encrypted volumes; then delete; then overwrite. Each stage passes through a macOS round-trip harness before the next begins. The decisions this needs from Juan are at the end.

Everything was checked on 2026-11-24. The six notes in [notes/write/](notes/write/) hold the evidence and the full source lists. The clean-room rules were followed: no source of a forbidden project was opened, and four points where the boundary came close are listed under [Clean-room record](#clean-room-record).

## What we learned from macOS's own output

The fixtures in `fixtures/out/` were read as bytes: seven images, 32 checkpoints, nine volumes, all written by macOS 27.2.1. They are small, fresh and cleanly unmounted, so each finding needs repeating on larger and older volumes. They already settle more than the reference does.

- A checkpoint is one map block and one superblock in the descriptor ring, plus four or five ephemeral objects in the data ring. Every checkpoint rewrites all of them, changed or not.
- Changing one catalog leaf does not copy its ancestors. The leaf moves, the volume's object map absorbs the move, and the cost is the leaf, the object-map path, the two superblocks and the checkpoint.
- A freed block goes on a free queue with its bitmap bit still set. The small internal pool reuses a block two transactions after it was freed at the earliest. No main free queue released anything in any image.
- Not every checkpoint left in the ring is usable. On six of seven images the oldest one names a chunk-info block that a later transaction has reused, so falling back more than a step or two is not something a writer can rely on.
- Block accounting closes exactly on all seven images, and `fsck_apfs` recounts it. A writer's arithmetic can be tested against Apple's.
- The reaper had already run on three "fresh" images, after a volume deletion and at the end of encrypting a volume. A non-idle reaper is a state a writer will meet.
- On encrypted volumes all 75 data extents have `crypto_id` equal to their first physical block, including on the volume encrypted after it was filled, and all carry an extent flag (0x01) that the reference does not define. Catalog nodes are encrypted with their physical block as tweak; object maps, the extent-reference tree and volume superblocks are plaintext. This contradicts the reference's page 37.
- Catalog leaves written by macOS range from 97% to 13% full, with unsorted, unmerged free lists inside nodes. `fsck_apfs` accepts all of it, so a writer need not imitate Apple's split points.
- An unmodified clone shares its source's data-stream identifier; a write gives the clone its own and splits the reference counts. This is the state linux-apfs-rw got wrong in its issue 133.
- Every file a user created is stored with owner and group 99, which macOS shows as the current user.
- The reference is wrong in at least five places against these images: the storage type of three object identifiers, the meaning of `nx_xp_desc_index`, and the `crypto_id` rule.

## 1. Prior art

Detail: [notes/write/01-prior-art.md](notes/write/01-prior-art.md).

| Writer | Modifies live volumes | Encrypted volumes | Volumes with snapshots | Evidence of reliability |
|---|---|---|---|---|
| linux-apfs-rw (kernel module) | Yes, opt-in | No | Yes | Seven defects found by outside testers in four weeks of autumn 2026; its maintainer wrote on 2026-11-23 "I still have a bunch of corruption bugs to deal with" |
| winapfs (the same code on Windows) | Yes, opt-in | Read only | Planned | One week old; its `fsck_apfs` validation is "still pending" |
| Paragon APFS for Linux | Yes | Read only | Read only | Vendor claims only; no review or test found |
| Paragon APFS for Windows | Yes | Not stated | Forces the volume read-only | Forum reports of crashes and one of a lost partition table |
| OWC MacDrive 12 | Yes | Claimed, since May 2026 | Claimed | No test; version 11's changelog records APFS corruption fixes 4, 12 and 15 months after launch |
| go-apfs-v2, ferrosys, mkapfs | No: build new images | No | go-apfs-v2 builds them in | Checked against `fsck_apfs`; none has an allocator, free queues or crash consistency |

- Nobody outside Apple has a general writer shown to be reliable. No open implementation writes an encrypted volume.
- linux-apfs-rw's write support has been complete on plain volumes since March 2023. Most of the 2026 defects were found by randomised tests on macOS-made images that compared file contents with a model, with macOS and Linux writing in turn. Two of them passed both `fsck_apfs` and the project's own checker.
- Apple expects foreign writers enough to give them an identity field (`apfs_modified_by`) and a few rules of conduct, and its mount path enforces more than the reference states.
- The two FUSE writers of other foreign formats took seven months (NTFS-3G, by an NTFS developer on existing code) and three years (exfat-fuse) to call themselves stable, on simpler formats.

## 2. What a correct write path needs

Detail: [notes/write/02-container-layer.md](notes/write/02-container-layer.md) and [notes/write/03-filesystem-layer.md](notes/write/03-filesystem-layer.md).

| Part | In the reference | Must be learned from macOS output |
|---|---|---|
| Object header, identifiers, transaction ids | Enough to implement | Nothing more; the fixtures confirm it |
| Checkpoint ring | Reading: yes. Commit order: no | Flush order, when block 0 is written, how the data ring wraps, checkpoints with more than one map block |
| Container and volume superblocks | Fields documented; which ones a commit touches is not | Six undocumented fields at the end of the volume superblock; whether `fsck_apfs` checks the counters |
| Space manager and free queues | Struct listings only | When a queued block may be released, what bounds the queues, allocation zones, containers with more than one chunk-info block |
| Object maps | Lookups: yes. Updates and snapshots: no | Which mappings a snapshot pins |
| Reaper | Struct listings only | What queues work for it; what to do when it is busy |
| B-tree nodes: layout and insert | Enough to implement | Whether `fsck_apfs` walks free lists or accepts an empty leaf |
| B-tree split, merge, rebalance | One sentence | Nothing is required beyond correct ordering and counts, on the evidence so far |
| Inodes, directory entries, names and the hash | Enough, with one error in the hash description | Which Unicode version macOS folds with (repository issue 23) |
| Extents and allocated size | One line per field | Preallocation past end of file; an "unwritten" extent flag on newer volumes |
| Holes, clones | Flag descriptions only | Now known from the fixtures; clone groups on newer volumes are not |
| Hard links, directory statistics, volume counters | Partly | State after a file returns to one link; the current directory-statistics record |
| Snapshots under writes | Partly | Everything; no fixture has a snapshot made by macOS |

The parts a reader can skip are the parts a writer cannot: allocation, deferred frees and commit ordering. Each row's third column is a concrete experiment in a macOS VM, listed in the notes. The first five to run are under [Before design](#before-design).

## 3. Encrypted volumes

Detail: [notes/write/04-encryption-compression-refusals.md](notes/write/04-encryption-compression-refusals.md).

Writing to a one-key (software-encrypted) volume adds little machinery, and the fixtures show what macOS expects:

- A new extent is encrypted in 512-byte units with the volume key, with the tweak counted from the extent's first physical block. The extent record stores that block as `crypto_id` and sets flag 0x01. Holes carry neither.
- A new or copied catalog node is checksummed in plaintext, encrypted with its own block address as tweak, and mapped with the encrypted flag in the object map. Object maps, the extent-reference tree and superblocks stay plaintext.
- Data streams carry the software crypto identifier (4). The single crypto-state record stays as found.
- The keybags, the unlock records, `apfs_meta_crypto`, the crypto flags and `nx_newest_mounted_version` are never touched, so FileVault state stays as macOS left it.
- Data always goes to newly allocated blocks. XTS is deterministic per address, so rewriting a block in place would show an observer of two disk images which parts changed.

A wrong tweak on a catalog node fails its checksum, so macOS reports corruption. A wrong tweak on file data fails nothing and yields silent garbage. Encrypted writes therefore need a read-back that decrypts and compares, before commit and again on macOS. Whether `fsck_apfs` insists that `crypto_id` equal the block is unconfirmed; its message strings suggest it checks. Per-file-key and hardware-bound volumes stay refused, as they are for reading.

## 4. Compression

Detail: the same note, part B.

Tested at file level on macOS 27.2.1: merely opening a compressed file for writing makes macOS decompress it into an ordinary file. Rename, `chmod`, attribute changes and hard links leave it compressed. `cp` produces an ordinary copy.

Recommended policy:

1. New files are always written uncompressed, as macOS does for ordinary writes.
2. Existing compressed files are left alone, and stay readable as now.
3. Deleting one, or truncating it to zero, needs no decoding and can be allowed once delete exists.
4. Any other change to a compressed file is refused at first. Later it is implemented as macOS does it: decode, write an ordinary data stream, remove the compression attribute and its resource fork, and fix the inode flags, all in one transaction.
5. The writer never compresses. It would need four encoders and byte-exact layouts whose errors appear on a Mac as unreadable files, and the first write on a Mac discards the compression anyway.

## 5. What to refuse

Detail: the same note, part C.

A read-write mount should fall back to read-only, with the reason, on any of these:

- snapshots present, or a revert pending (this covers most disks that Time Machine backs up, since it keeps local snapshots);
- a sealed volume, a volume group, or any volume role other than none (system, data, Preboot, Recovery, VM, Time Machine backup and the rest);
- an encryption, decryption or key-rolling transition; per-file keys; hardware crypto; Fusion;
- any feature bit, record kind or flag the writer does not implement;
- a reaper that is not idle; an unclean previous unmount; a failed checksum anywhere the writer looks;
- a container last written by a macOS release newer than any we have tested;
- more than one volume in the container, at first, because the space manager is shared and a bug could damage a volume the user never mounted;
- a device another process holds.

Per file: dataless (cloud-evicted) and purgeable files are not modified, and a name whose case folding russet cannot reproduce exactly is refused for create and rename.

macOS features a foreign write touches:

| Feature | Effect | What the writer does |
|---|---|---|
| FSEvents (`.fseventsd`) | Linux logs no events, so the log has a gap | Empty the log before the first change so macOS starts a new one. That this is enough needs a test |
| Spotlight | The index goes stale | Nothing; document `mdutil -E` |
| Time Machine as source | Falls back to a deep scan when the event log is unusable | Keep modification times correct; such volumes usually have a snapshot and so are read-only here |
| Document versions | Tied to the inode; replace-by-rename orphans them | Preserve the flag and field; never assign one |
| Ownership | With ownership ignored, macOS shows uid 99 as the current user | Store 99 for new files by default |
| Quarantine, provenance, Finder metadata | None | Never invent these attributes; never strip them |
| `apfs_modified_by` | `fsck_apfs` prints the last writer | Record `russet (<version>)`, so any damage is attributable |
| FileVault | None, if the keybags and crypto fields are untouched | Leave them untouched |

## 6. Crash safety

Detail: [notes/write/05-crash-safety-fuse-performance.md](notes/write/05-crash-safety-fuse-performance.md).

A transaction takes effect when a container superblock with the next transaction id and a complete checkpoint is on the medium. A crash loses what came after the last such checkpoint and nothing before it, provided the writer keeps to this order:

1. Write new data and new copies of metadata only to blocks that are free in the last durable checkpoint.
2. Flush the device cache. Without this, a power cut can leave a valid new superblock pointing at blocks that were never written, and the mount rule accepts it.
3. Write the new superblock last.
4. Flush again, or write the superblock with FUA. Only now may `fsync`, `sync` or unmount report success.
5. Only now may blocks freed by the transaction be considered for reuse.

Block 0 is rewritten at clean unmount only. The order follows from the documented mount rule; the order macOS itself uses is not documented.

What a FUSE server must do to keep that promise:

- Use direct writes, and `fdatasync` on the device descriptor as the barrier; it always issues a cache flush. `sync_file_range` is not a barrier.
- Treat a failed write or flush as fatal and stop writing.
- Hold the device exclusively.
- **Make unmount wait.** On a plain `fuse` mount, which russet uses today, the kernel never sends the destroy request, so `umount` returns before the server's last commit and "safe to unplug" is not true. A `fuseblk` mount sends it synchronously and holds the device, but needs root. `fuser` 0.19.0, the release russet builds against, replies to that request before it runs the handler, which would let `umount` return early; its main branch has since changed the order, so russet needs a later release or a git dependency. For mounts that cannot be `fuseblk`, russet needs its own `unmount` command that returns only when the server has committed and exited.
- `sync` reaches a `fuseblk` server from Linux 6.18 and a plain one only from 7.4, so on current distributions the server must commit on a timer and when writing goes idle.
- Offer `fsync` as a group commit: every caller waits for the next whole-container checkpoint. APFS has no log, so that is its cheapest durable unit.
- Two traps in russet's current settings: negative directory entries cached without limit go stale once files can be created, through case and normalisation aliases; and the atomic-truncate option must not be negotiated while russet declines `open` requests.

Devices: when a USB disk does not report its cache type, Linux assumes "write through" and sends no flush at all. Published tests found SSDs that lose flushed data on power loss. A writer can keep its order and warn; it cannot detect a device that lies.

## 7. Verification

Detail: [notes/write/06-verification-risk.md](notes/write/06-verification-risk.md).

No single oracle is enough: `fsck_apfs` validates structure and space accounting and does not look at file contents. In priority order:

1. A model of what was written, compared byte for byte with what russet reads back. It is the only check on Linux that sees wrong contents.
2. Our own invariant checker, run before every commit: every block written was free in the committed state; reachable blocks equal allocated blocks with the right reference counts; counts equal bitmaps; every identifier resolves; trees are ordered; directories, links and counters agree; every new encrypted extent decrypts to what was written.
3. A device guard beneath the writer that refuses any write to a block the committed state has allocated. With it, damage to committed data is ruled out by construction, whatever the writer's logic does.
4. `fsck_apfs -n -W` in a macOS VM (with `-F` for unlocked encrypted volumes), then a mount there and a full manifest, then macOS writes and russet reads the result. One VM per supported macOS release, on main-mac. We estimate 10 to 20 seconds per round trip of a small image.
5. Crash states from a recording device: every prefix of the write log, subsets of writes not yet flushed, and torn writes. Each must open as the state before or after a commit and hold everything whose `fsync` had returned.
6. Operation-sequence fuzzing against the model, on clean images and on damaged ones. On a damaged image no block allocated in the original may change.
7. A census of the record kinds and fields macOS writes for an operation against the ones we write, which surfaces undocumented conventions before they become bugs.
8. `apfsck` as an advisory second opinion; it still fails on three kinds of untouched macOS 27 container. fstests, `fsx` and pjdfstest once delete and overwrite exist. Real drives and unplug tests before any device stage.

Pre-commit verification holds under two conditions: nothing reachable from the committed checkpoint is ever overwritten, including the space manager's own blocks, and the new checkpoint fits in the rings without reaching the committed one's slots. A check of only what the transaction changed costs in proportion to the transaction.

## 8. Performance

No FUSE server that owns its format on a block device has published write figures for 2025 or 2026, so these are inferences to be measured:

| Workload | NVMe | USB SSD |
|---|---|---|
| Large sequential writes | 1 to 2 GiB/s plain, somewhat less encrypted (reads reach 4,348 and 3,340 MiB/s) | Bound by the device |
| Many small files | Low thousands of files a second per writing thread | The same, if commits are batched |
| `fsync` after every file | About a thousand a second where flushes are fast | Set by the bridge and drive |

Writes are slower than reads because the kernel sends one write request per file at a time, and each megabyte pays a copy, a round trip, the cipher and the device write in series.

The writeback cache is not safe for the first version. With it, `write` returns before the server has allocated anything, so running out of space is reported at a later `fsync` or `close`, or never; FUSE has no hook for reserving space; and pages the application believes written die with the server. Write-through with 1 MiB requests is the recommended mode. The first measurements to take, on spider, are in the note.

## 9. Risk and staging

A new writer will contain defects that affect data when it first runs. What can be controlled is which classes remain possible and whether a test meets them before a user does.

| Failure | Seen in other writers | Kept away by |
|---|---|---|
| Silent wrong file contents | Yes, twice, clean under both checkers | No overwrite, truncate or clone at first; model comparison; read-back |
| A volume macOS refuses | No public report | VM mount in every round trip; rollback |
| Damage `fsck_apfs` repairs | Yes | `fsck_apfs -n -W`; never rewriting a field macOS set |
| Recent writes lost after a crash | Yes | Commit order with both flushes; crash-state tests |
| Damage to a sibling volume | No public report | Single-volume containers first; the device guard |

Stages, with proposed gates (the numbers are ours and open to change):

1. **Image files only.** Block devices are refused. Exit: 100 million fuzzed operation sequences with no invariant failure or model mismatch; 10,000 clean macOS round trips per supported release; every crash state of all one- and two-operation workloads valid; 1,000 crash states accepted by macOS.
2. **Real devices behind a flag**, a printed warning and a typed acknowledgement that a backup exists. Entry also needs unplug tests on three USB bridges and one hard disk, and images of 8 GiB and 1 TiB. Exit: eight weeks with no corruption defect and two macOS releases absorbed.
3. **No warning.** Read-write stays an explicit option and never becomes the default.

Scope within those stages:

| Step | Adds | Still excluded |
|---|---|---|
| A. Create-only | New files, directories and symlinks; attributes on them; rename and removal of what the same session created | Any change to a file that already existed |
| B. The same on encrypted volumes | Encrypted extents and catalog nodes | |
| C. Delete | Unlink, rmdir, freeing data, reference counts | Overwrite |
| D. Overwrite | Truncate, in-place and appending writes, rename over an existing file, clone breaking, rewriting compressed files | Snapshots, and the volume kinds in section 5 |

Create-only gives most of the value: the need people state is putting files onto a Mac-formatted drive. It needs the allocator, object-map updates, B-tree inserts with splits and the commit, which every later step needs too. It keeps six of the eleven defects in linux-apfs-rw's public record out of reach, because the operations behind them are not offered. It also frees only old copies of metadata blocks, which can stay on the free queue for macOS to release, so the writer never decides when a freed block is safe to reuse.

A rollback tool comes cheaply with this design: save block 0 and both checkpoint rings before a commit, and the previous state can be restored exactly until macOS next writes to the volume.

Effort, as judgement: step A with its verification harness is about as much work again as the reader was; the harness is half of it. Steps C and D are larger than A, and D carries the bug classes that have hurt other writers.

## Before design

Five experiments in a macOS VM settle the questions the design depends on most. Each is a script and a byte comparison.

1. **Commit order.** Thirty fsynced commits on a 40 MiB image, copying the backing file after each: flush order, block 0 timing, the data ring's wrap.
2. **Acceptance.** Hand-build one create-only transaction on an image, then `fsck_apfs`, mount, write and unmount on macOS, then `fsck_apfs` again. Does macOS accept our commit and reuse our free-queue entries?
3. **Free queues.** Create and delete a 1 MiB file 200 times, recording the queues and bitmap: when macOS releases an entry.
4. **Encrypted extents.** Whether `fsck_apfs` and the kernel require `crypto_id` to equal the block.
5. **Scale.** Sparse images of 20 GiB and 8 TiB: a second chunk-info block, an address block, allocation zones.

The snapshot fixtures already planned in `fixtures/README.md` are needed before any write on a volume with snapshots, which this report keeps out of scope.

## Recommendation

Build it, staged as in section 9, and write the verification harness first.

- Start with step A on image files: create-only, plain volumes, one volume per container, no snapshots, write-through, group commit, every commit checked before its superblock is written, the device guard on.
- Step B, encrypted volumes, comes second. It is a small addition to A and is the part no other open writer has.
- Root mounts of block devices use `fuseblk` so that unmount waits; everything else gets a `russet unmount` command and a stated weaker guarantee.
- Never compress, and refuse everything in section 5.
- Stamp `apfs_modified_by`, and mount read-only on any container last written by a macOS newer than the newest tested.
- Run the five experiments above before the design is fixed.

## Decisions for Juan

Each has options; the first listed is the one we recommend.

1. **Whether to build it now.**
   - Build it in stages, harness first.
   - Defer, and publish the fixtures and format findings for others.
   - Build full POSIX writes in one step. We advise against this: it is where every other writer's corruption came from.
2. **First scope.**
   - Create-only (step A).
   - Add and delete (A and C together). Frees space on the drive, and adds the risk that a wrong free is later overwritten by macOS.
   - Full POSIX.
3. **When encrypted volumes come.**
   - Second, straight after plain create-only.
   - Together with the first step.
   - Last, after delete and overwrite.
4. **Which volumes a first read-write mount accepts.**
   - Only a single-volume container with no snapshots, role none, cleanly unmounted, last written by a tested macOS.
   - Also multi-volume containers, behind a separate opt-in.
5. **How far the staging goes, and the gates.**
   - Images only, then devices behind a flag and a backup acknowledgement, never a default; gates as proposed in section 9.
   - The same stages with lighter gates, for a faster first device release.
   - Images only, permanently, as a tool for preparing images.
6. **Privilege for writing to a real device.**
   - Root with a `fuseblk` mount, so that unmount waits for the last commit. Needs a `fuser` newer than 0.19.0, and a mount made by russet's parent process, since `fuser` makes no `fuseblk` mount itself.
   - Also unprivileged mounts, with `russet unmount` and a warning that plain `umount` does not wait.
7. **What `fsync` promises.**
   - Group commit: `fsync` waits for the next verified checkpoint.
   - One checkpoint per `fsync`: simplest, slowest.
   - Commit only at unmount: simplest to verify, and `fsync` would have to return an error or lie.
8. **Compressed files.**
   - Never compress; refuse content changes to existing compressed files until step D.
   - Decompress on first write from the start, as macOS does.
9. **Owner stored on new files.**
   - 99:99 by default, which macOS shows as whoever is logged in; the caller's ids with `--owner=disk`.
   - The parent directory's owner and group.
10. **Footprint on the Mac side.**
    - Record `russet (<version>)` in `apfs_modified_by`, and empty `.fseventsd` before the first change once a VM test confirms macOS rebuilds it.
    - Record the identity only, and leave `.fseventsd` alone.
11. **Verification investment before any device write.**
    - The macOS VM round-trip harness on main-mac for macOS 27 and 26, our own checker, the recording device and the fuzzers, all before stage 2.
    - `fsck_apfs` and manifests only, and the rest later.
12. **Clean-room boundaries.**
    - Treat go-apfs-v2's writer as facts only, since its README says it began as a study of a GPL tool; add XNU, `fsck_apfs` message strings and the "APFS Internals" prose series to the allowed sources as facts only.
    - Leave `AGENTS.md` as it is.

## Clean-room record

- No source file of linux-apfs-rw, apfsprogs, apfs-fuse, libfsapfs, dissect.apfs, The Sleuth Kit, drat, 7-Zip or Paragon's SDK was opened. Their READMEs, man pages, release notes and issue discussions were read.
- A web search summary quoted a sizing formula for the internal pool taken from two of those projects. The formula was left out; the notes give only the values seen in our fixtures.
- The description of one linux-apfs-rw pull request quotes driver code. Only the maintainer's comment was used.
- go-apfs-v2's writer says it "began as a study of mkapfs" and was "since reimplemented independently". Nothing was ported from it; decision 12 covers it.
- Facts were taken from Apple's XNU source (APSL-2.0), from message strings in macOS's `fsck_apfs` binary, and from a published prose series on APFS internals. None is on the forbidden list; all are described in prose only.

## Key sources

All accessed 2026-11-24. Each note carries its complete list. Seven claims this report leans on were checked a second time, independently of the notes: that the kernel sends the destroy request only to `fuseblk` and virtiofs mounts, that `fsync` on a block device issues a cache flush, `fuser`'s handling of destroy, the MacDrive and Paragon claims, the `sync_file_range` warning, and linux-apfs-rw issue 137. Six held as written. The `fuser` claim held for release 0.19.0 and not for its main branch, and the text above says so.

- Apple, [Apple File System Reference](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf), revision 2020-06-22
- The repository's fixtures, written by macOS 27.2.1, read as bytes, and their saved `fsck_apfs` output
- macOS 27.2.1 manual pages: `fsck_apfs(8)`, `diskutil(8)`, `fsync(2)`, `fcntl(2)`, `clonefile(2)`
- Linux at v7.4-rc4 and v7.3: [`fs/fuse/inode.c`](https://github.com/torvalds/linux/blob/v7.3/fs/fuse/inode.c), [`block/fops.c`](https://github.com/torvalds/linux/blob/v7.3/block/fops.c)
- [fuser](https://github.com/cberner/fuser) 0.19.0
- linux-apfs-rw [README](https://github.com/linux-apfs/linux-apfs-rw/blob/master/README.rst) and issues [130](https://github.com/linux-apfs/linux-apfs-rw/issues/130), [133](https://github.com/linux-apfs/linux-apfs-rw/issues/133), [136](https://github.com/linux-apfs/linux-apfs-rw/issues/136), [137](https://github.com/linux-apfs/linux-apfs-rw/issues/137) (discussion text only)
- [Paragon APFS for Linux](https://www.paragon-software.com/us/home/apfs-linux/); [OWC MacDrive](https://www.owc.com/solutions/macdrive)
- Pillai et al., "All File Systems Are Not Created Equal" (OSDI 2014); Mohan et al., "Finding Crash-Consistency Bugs with Bounded Black-Box Crash Testing" (OSDI 2018); Zheng et al., "Understanding the Robustness of SSDs under Power Fault" (FAST 2013)
- Vangoor, Tarasov and Zadok, "To FUSE or Not to FUSE" (FAST 2017)
