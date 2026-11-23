# Write support

Position: ship version 1 read-only. The only open APFS writer for Linux has been in development since about 2019, is read-only by default, and had volume-corrupting and silently data-changing bugs found in it in October and November 2026. Apple's format reference was written for read-only access and leaves the allocator, the reaper, Fusion and encryption rolling as bare struct listings. The evidence and the conditions for adding write later follow.

Conventions: "Ref p. N" is a page of Apple's *Apple File System Reference* [R1]. Driver links are pinned to commit `6cf6de8` of linux-apfs-rw (19 Nov 2026) and `b9c4cb4` of apfsprogs (12 Nov 2026). "What the sources say" reports; "What we conclude" is our inference. "Unconfirmed" marks anything not verified from a source we opened.

## 1. What a correct writer must keep consistent

### What the sources say

The reference's revision date is 2020-06-22, printed in every page footer [R1]. Its first revision (2018-09-17) describes itself as a "New document that describes the data structures used for read-only access to Apple File System on unencrypted, non-Fusion storage" (Ref p. 180). Later revisions added software encryption (2019-01-24) and sealed volumes (2020-06-22) (Ref pp. 179–180). The linux-apfs-rw README calls it "the (very incomplete) official specification" [D1].

| Structure | What a writer must maintain | Source |
|---|---|---|
| Container superblock and checkpoints | Each transaction ends by writing a checkpoint: ephemeral objects into the checkpoint data area, checkpoint-map blocks and a new `nx_superblock_t` into the descriptor area. Both areas are ring buffers. Mount picks the valid superblock with the highest transaction id and falls back to an older checkpoint if any ephemeral object is malformed. | Ref pp. 8, 26–27 |
| Objects | Every object carries a Fletcher-64 checksum, object id and transaction id. Physical objects live at a block address, ephemeral objects in the checkpoint, virtual objects are found through an object map keyed by (oid, xid). Transaction id 0 "must not" reach disk. | Ref pp. 7, 11, 12 |
| Object maps | Container omap and one omap per volume; each has a snapshot tree keyed by xid. Mappings a snapshot still needs must survive. | Ref pp. 44–49 |
| Space manager | Chunk-info blocks, allocation bitmaps, an internal pool with its own bitmaps, and three free queues (internal pool, main, tier 2), each a B-tree of (xid, paddr) entries. Blocks freed in a transaction go through a free queue before reuse. | Ref pp. 159–163; driver `spaceman.c` [D2] |
| Reaper | Deletes objects too large for one transaction, keeping resumable state. | Ref pp. 26, 164–168 |
| File-system tree | Inode, dstream, file-extent, directory (hashed names on case- or normalisation-insensitive volumes), sibling-link, xattr and crypto-state records, plus counters in the volume superblock. Physical extents are reference-counted in a separate extent-reference tree. | Ref pp. 78, 102–105, 115, 137 |
| Snapshots | Creating one moves the current extent-reference tree to the snapshot and starts an empty one; it also adds snapshot-metadata records and an omap snapshot entry. | Ref pp. 55, 117–118; driver `snapshot.c` [D3] |
| Encryption | Each extent's `crypto_id` selects a crypto-state record, or is the AES-XTS tweak on one-key volumes. A writer must encrypt new extents with the right key and tweak and keep crypto-state reference counts. | Ref pp. 104, 137 |
| Feature flags | Unknown incompatible flag: "must not mount". Unknown read-only-compatible flag: mount read-only. | Ref pp. 29, 53 |
| Sealed volumes | `APFS_INCOMPAT_SEALED_VOLUME`: "This volume can't be modified." The fs-tree is a hashed B-tree. | Ref pp. 69, 150 |

The driver shows what this costs in code. Its commit path flushes the device, writes the checkpoint superblock, and flushes again ([`transaction.c` L22–70][D4]). Before freeing or overwriting an extent it queries whether the block range belongs to a snapshot ([`extents.c` L1245–1342][D5]). It serialises every operation behind one container-wide semaphore ([`apfs.h` L333–334][D6]).

Real-world volumes add states that a freshly formatted test image never shows. Time Machine "saves one snapshot of your startup disk approximately every hour, and keeps it for 24 hours" [A1], so a Mac's data volume normally has snapshots. macOS over-allocates extents past end of file (issue #136, below). The driver also has to handle a feature it knows only as "extent prealloc flag", with the comment "I fear I might be missing something. I will never be certain though" ([`super.c` L1547–1556][D7]).

### What we conclude

A reader has to understand each structure. A writer has to reproduce Apple's invariants across all of them in every transaction, including invariants nobody outside Apple has written down. The corruption record in section 3 clusters where the reference is silent: allocation sizes, clone semantics and commit ordering.

## 2. What the reference leaves undocumented

### What the sources say

The text "No overview available." appears 47 times in the reference; 39 of those are in the Space Manager, Reaper, Encryption Rolling and Fusion chapters (our count over a per-page text extraction of [R1]).

| Area | State of the reference | Page |
|---|---|---|
| Space manager | Every struct (`chunk_info_t`, `spaceman_free_queue_t`, `spaceman_phys_t`, allocation zones, internal-pool bitmap constants) is a listing with "No overview available." No field semantics, no allocation or free-queue algorithm. | pp. 159–163 |
| Reaper | Two sentences of purpose; `nx_reaper_phys_t`, the reap list and `apfs_reap_state_t` have no description. Only the omap reap state has field notes. | pp. 164–168 |
| Encryption rolling | Chapter overview is "No overview available."; recovery-block structs listed without semantics. | pp. 169–171 |
| Fusion | Chapter overview is "No overview available."; write-back cache and middle-tree structs listed. The driver notes "the reference seems to have this backwards" about the tier-2 UUID bit ([`super.c` L253–258][D7]). | pp. 172–173 |
| Checkpoint commit | The mount procedure is specified; the order in which a writer must persist a checkpoint is not. The driver's author infers it from the mount rules: "which I guess means that the official driver writes all checkpoint blocks at once" ([`transaction.c` L208–214][D4]). | pp. 26–27 |
| Snapshot metadata extension | `snap_meta_ext_t` fields: "No overview available." | pp. 118–120 |
| Sealed volumes | Hash structures are described, enough to verify; nothing on re-sealing after modification beyond `im_broken_xid`. | pp. 150–158 |

Features found on disk that the 2020 reference does not define, taken from the driver and its checker:

- Incompatible volume flags `0x40`, `0x80` and `0x100`, which the driver labels "Made-up name" (`PFK`, `EXTENT_PREALLOC_FLAG`, `SECONDARY_FSROOT`) ([`apfs_raw.h` L1137–1139][D8]). The reference lists `0x40` only as `APFS_INCOMPAT_RESERVED_40` (Ref pp. 69–70).
- Undocumented inode and directory-entry "purgeable" flags ([`apfs_raw.h` L362, L615–618][D8]) and the versioned space manager, "Undocumented feature, but it's too common to refuse to mount" ([`spaceman.c` L761][D2]).
- apfsck's list of things it refuses to judge includes "Tenant mt record", "0x200 volume flag", "0x10 xattr flag", "Crypto generation flag", "Snapshot's extent delta list xfield" and "Revert in progress" ([apfsck sources][P1]).
- On containers made by macOS 27.0.1, reporters found an undocumented keybag entry layout (padded entries, a different volume-key blob) and allocation zones left at 0..0 until first use ([apfsprogs #25][P3], [#24][P2]).

On Apple's side, The Eclectic Light Company writes: "As Apple seldom provides any information on changes made to APFS, it's anyone's guess as to what is going on", and notes an unexplained major version increment in macOS 12.3 [T1].

Unconfirmed: the macOS release in which each of flags `0x40`–`0x100` first appeared, and whether Apple has changed on-disk structures in macOS 26–27 beyond what those issue reports show.

### What we conclude

The parts a reader can skip are the parts a writer cannot: block allocation, deferred frees, large deletions and commit ordering. The reference has not been revised since June 2020, and macOS 27 writes structures it does not describe, so a writer chases a moving, undocumented target.

## 3. The record of existing writers

### linux-apfs-rw: what exists

README: "This module is the result of reverse engineering and testing has been limited. If you make use of the write support, there is a real risk of data corruption, so mounts are read-only by default." The `readwrite` option "may corrupt your container, especially if your kernel doesn't use 4 KiB pages." "Writes to fusion drives will likely never be supported". "Encryption is not yet implemented even in read-only mode." [D1]

| Write path | Status | Source |
|---|---|---|
| create, mkdir, mknod, symlink, link, unlink, rmdir, rename | Implemented | [`namei.c` L53–61][D9] |
| write, mmap write, fsync, truncate, chmod/chown | Implemented | [`file.c`][D10], [`inode.c`][D11] |
| xattr set and remove | Implemented | [`xattr.c`][D12] |
| Clone (`cp --reflink`) | Implemented | [`file.c` L188][D10] |
| Snapshot create | Implemented by ioctl; no snapshot delete in `snapshot.c` | [`snapshot.c` L386–540][D3] |
| Write to compressed files | No. Compressed inodes get read-only file operations; the author has "decided a while ago to not support compressed writes" | [`compress.c` L452–459][D13], [apfsprogs #26][P4] |
| Encrypted volumes | Refused or warned at mount; no cipher code | [`super.c` L1524–1561][D7], [D1] |
| Sealed, Fusion, dataless snapshots, unknown ro-compat flags | Write refused or mount forced read-only | [`super.c` L1472–1486, L1513–1570][D7] |
| Reaper | Structures defined, never processed | [`apfs_raw.h` L839–884][D8] |
| Page sizes other than 4 KiB | Warned "untested for writes"; maintainer: "16K page writes don't work" | [`super.c` L1264–1266][D7], [#139][I139] |

### linux-apfs-rw: corruption and data-integrity issues

We read 28 of the tracker's threads, chosen by title; build-failure threads were skipped.

| # | Opened | What happened | fsck_apfs / macOS | Fixed? |
|---|---|---|---|---|
| [15][I15] | 2021-07-10 | With `cknodes,readwrite`, first create failed with "bad checksum for the space manager" | Not tested | Yes, 2023-01-31 |
| [17][I17] | 2021-08-20 | Read-write mounts dropped to read-only mid-copy; data reached disk only at unmount; maintainer warned that large containers from his mkfs "the official implementation of apfs will probably reject" | Not reported | Closed 2024-01-08 |
| [90][I90] | 2025-03-02 | Read-write mount "suddenly becomes read-only" while copying files | Not reported | Open; abort-on-error is by design |
| [130][I130] | 2026-10-14 | Randomised stress test: 3,192 stale bytes readable after truncate then write past EOF; wrong primary-link name after hard-linking under another case | `fsck_apfs -n -W`: "appears to be OK" for the stale data; apfsck caught only the link name | Stale-data fix merged ([PR 131][I131]); link fix ([PR 132][I132]) open |
| [133][I133] | 2026-10-29 | A file copied with plain `cp` on Linux shared its data stream with the original; a later macOS write to the original changed the copy | fsck_apfs and apfsck both clean | Yes, 2026-11-19; clones made by older versions stay shared on disk |
| [134][I134] | 2026-10-29 | Removing a non-existent xattr aborted the transaction: mount went read-only and an uncommitted file was lost. The first fix leaked extents | After first fix, fsck_apfs: "minor issues that can be repaired" (orphan extents, overallocation) | Yes, 2026-10-31, after several rounds |
| [135][I135] | 2026-10-29 | Rename over an existing file can store the name in a different case or normalisation than macOS would | Not checked | Open |
| [136][I136] | 2026-10-29 | Reading a file that macOS had over-allocated (an atime update) rewrote `alloced_size` | fsck_apfs: "was found to be corrupt and needs to be repaired" | Yes, 2026-11-06 |
| [137][I137] | 2026-11-08 | Driver never sent a flush or FUA: `fsync`, `sync` and `umount` gave no durability on write-caching disks | Crash points passed both checkers; durability loss only | Yes, 2026-11-10 |
| [138][I138] | 2026-11-10 | The #136 fix caused a NULL dereference on reading regular files, "even on a read-only mount" | Kernel oops | Yes, closed 2026-11-23 |
| [139][I139] | 2026-11-12 | Appending past 4 KiB hangs unkillably on 16K-page kernels, a regression from another fix | Not applicable | Open |

The maintainer's own assessment, across these threads: "I guess nobody is using the driver for writing all that much, or else this would have been noticed before" [I136]; "I keep breaking more things than I fix" [I138]; and in 2024, simple volumes are "tested to death", but "you have a lot of possible combinations of feature and mount flags, plus a lot of only partially documented or reverse-engineered record flags ... that keep piling up" [I81].

None of the threads we read reports macOS refusing to mount a volume after Linux writes. A web search for third-party accounts of such data loss found none. Unconfirmed: that no such case exists.

### apfsck as an oracle

Its man page: "Unless you are an APFS developer, you are probably not interested in this tool. It's only intended for testing"; it reports and never repairs [P5]. It is about 9,400 lines with about 770 `report()` call sites, and declines roughly 60 feature classes as unknown, among them encryption, Fusion, non-empty reaper, defragmentation and deleted snapshots [P1]. In October 2026 it rejected untouched macOS 27 containers in three ways: any container of 8 GiB or more, any container with an encrypted volume, and any volume with an LZVN-compressed file ([#24][P2], [#25][P3], [#26][P4]). Its author: "I was probably the only one using the fsck so it's untidy in several ways and I usually comment things out if I get into trouble with it" [P4]. In the other direction it caught a link-name inconsistency that fsck_apfs missed [I130].

### Other implementations

| Implementation | Writes? | Source |
|---|---|---|
| Paragon APFS for Linux (commercial) | Claims "read and write"; "Read-only access to APFS encrypted volumes"; "Read-only access to APFS snapshots"; "No support for Fusion Drive and T2 Security Chip encryption"; cannot format | [C1] |
| Paragon APFS SDK Community Edition | Read-only; a read-write version "will be available soon" (README last pushed 2021) | [C2] |
| apfs-fuse | "read-only FUSE driver" | [O1] |
| libfsapfs | Read-only, "Status: experimental", no snapshots | [O2] |

Unconfirmed: any independent test of Paragon's write claims, and any public corruption report against it. Even the commercial writer stops at encrypted volumes and snapshots.

### What we conclude

The driver's checker carries a 2019 copyright [P5], so write work is about seven years old, by an author who also wrote a checker and a mkfs. External differential testing against macOS still found seven defects in under four weeks (14 Oct to 8 Nov 2026). Two were invisible to both fsck tools (the stale data in #130, and #133), and one was triggered by reading a file on a read-write mount (#136). Neither checker is a sufficient oracle alone: fsck_apfs does not compare file contents, and apfsck fails on ordinary modern containers.

## 4. Base rate from other reverse-engineered writers

### What the sources say

| Driver | Record | Source |
|---|---|---|
| Old in-kernel NTFS | "very limited, but safe, write support"; "files/directories cannot be created or deleted"; no writes to compressed files. Removed in January 2024 ("fs: Remove NTFS classic"). | [K1], [K2] |
| NTFS-3G (FUSE) | Announced July 2006 and released as 1.0 "stable" on 21 Feb 2007, as a fork of the Linux-NTFS project; batches of CVEs fixed in 2021.8.22 and 2022.5.17. Unconfirmed: how many years of Linux-NTFS reverse engineering it built on. | [N1] |
| ntfs3 (Paragon, in-kernel) | Entered mainline for 5.15 (2021). By April 2022 a contributor reported the maintainer in "total radio silence". An Ubuntu bug from May 2023 reports a shared volume corrupted by moves and renames, needing Windows chkdsk repairs twice; status still "Confirmed". syzbot's April 2026 report: 20 open issues, 88 fixed. | [N2], [N3], [N4] |
| New in-kernel NTFS ("ntfsplus") | Posted in 2025 on the grounds that ntfs3 "still has many problems and is poorly maintained" and lacks full journalling; its authors report 287 xfstests passing against 218 for ntfs3. In mainline at v7.4-rc4 with two maintainers and a companion fsck. | [N5], [K3], [K4] |
| HFS+ | Journalled volumes are forced read-only: "write access to a journaled filesystem is not supported, use the force option at your own risk". In April 2025 the VFS maintainer wrote that hfs and hfsplus were "orphaned filesystems since at least 2014" and "very very close to putting them on the chopping block". Three maintainers then stepped up. Since January 2025, 98 commits touched `fs/hfsplus`; 24 cite syzbot or syzkaller, and six fix volume or allocation-file corruption exposed by xfstests. | [K5], [H1], [K4], [K6] |
| exFAT | In mainline since 2020, maintained by its original submitters. Unconfirmed from a source we opened: that Microsoft's 2019 publication of the specification preceded it. | [K4], [K7] |

Kernel policy since May 2026 (`Documentation/filesystems/adding-new-filesystems.rst`): niche filesystems are pointed to FUSE; new code must use iomap and folios; a mkfs is expected, a fsck "strongly recommended", fstests "highly recommended"; "The filesystem must handle corrupted input gracefully"; volunteer-only filesystems "face higher scrutiny" [K8]. At the LSFMM session behind it, the VFS maintainer said "the bar should be quite high" [L1]. The 2025 attempt to upstream the APFS driver through staging did not land: `fs/` and `drivers/staging/` contain no apfs at v7.4-rc4 [K9], and the driver's author wrote in June 2026 that "upstream is no longer interested in picking up new filesystems without a good reason" [I68]. In the 2025 thread he also wrote "I'm just no longer confident that filesystem compatibility is a reasonable goal" [L2].

### What we conclude

No in-kernel writer in the table became trustworthy quickly. Old NTFS stayed safe by never creating or deleting files. ntfs3, written by a company that sells NTFS drivers, drew corruption reports and a replacement driver within five years of merging. HFS+ still refuses journalled volumes and was receiving corruption fixes in 2025 and 2026. APFS is harder than any of them: copy-on-write, shared space across volumes, snapshots, clones, and an allocator with no public description.

## 5. Safety design if write is ever attempted

Sourced building blocks:

- Refusal gates. The reference requires refusing unknown incompatible flags and going read-only on unknown read-only-compatible flags (Ref pp. 29, 53). linux-apfs-rw adds refusals for sealed, Fusion, dataless-snapshot and encryption-rolled volumes, and requires an explicit `readwrite` option [D7].
- Abort to read-only on any unexpected error, which the driver does by design [I90]. Issue #134 shows the cost of getting the trigger wrong: expected errors must not abort.
- Crash consistency through checkpoints, with flushes around the superblock write [D4], tested with dm-log-writes as in [I137].
- Two oracles plus content checks. `fsck_apfs -n -W` treats warnings as fatal, and `-F` is needed to check encrypted volumes [A2]. The bugs in #130 and #133 passed fsck, so CI also needs byte-for-byte comparison against a model, with macOS and Linux writing in turn. Most of the 2026 bugs above were found that way.
- overlayfs. "The lower filesystem does not need to be writable"; the upper must support xattrs and valid `d_type`; copy-up copies the whole file unless metacopy is enabled [K10]. One obstacle: overlayfs rejects layers whose dentries carry custom hash or compare operations unless the superblock declares a kernel casefold encoding ([`ovl_dentry_weird`][K11]), and linux-apfs-rw implements case-insensitive lookup with exactly such operations [I135]. Unconfirmed: whether overlayfs accepts a case-insensitive APFS lower exposed through FUSE; it needs a test.

What we conclude, as a ladder of write modes by risk:

| Mode | User value | Risk to the Apple volume |
|---|---|---|
| Read-only, plus documented overlay recipe (upper on ext4 or tmpfs) | Editable working view; changes do not reach macOS | None: no block is written |
| Create-only: new files in new extents, no overwrite, no delete, no rename-over | Copying files onto a Mac-formatted disk, the use described in [#17][I17] and [#90][I90] | Still needs the allocator, free queue, omap, fs-tree inserts, checkpoint commit and directory hashing; avoids clones, extent refcount decrements, the reaper and over-allocation handling |
| Full POSIX writes on plain volumes | Parity with linux-apfs-rw | Everything in section 3 |
| Snapshots present, encrypted, sealed, Fusion, 16K pages | Internal Mac disks | Refuse; no open implementation does this |

Create-only removes several bug classes seen above (#130, #133, #136) but still needs the space manager, the least documented part. It belongs in a later milestone.

## 6. Conclusion

Read-only first is the sensible scope. A read-only mount cannot damage the user's data. The only write implementation with a public record still corrupts volumes in ordinary use after years of work. The most valuable targets (internal disks with hourly snapshots, encryption, sealed system volumes) are the ones every writer refuses.

Write could follow when all of these hold:

1. The read-only implementation is stable across macOS-created images from each supported release, including snapshots, clones, compression and encryption.
2. A CI rig exists with a macOS VM running `fsck_apfs -n -W` and `diskutil verifyVolume`, apfsck as a second opinion, and randomised differential tests comparing file contents after alternating Linux and macOS writes.
3. Crash tests replay every flush boundary and require both a clean fsck and intact fsynced data.
4. Scope is create-only on unencrypted, unsealed, non-Fusion volumes with no snapshots and no unknown flags, behind an explicit opt-in, with abort-to-read-only on any surprise.
5. Someone commits to tracking each macOS release, since Apple does not document format changes.

Relative effort, our estimate:

| Scope | Effort (read-only unencrypted = 1) |
|---|---|
| Read-only, unencrypted | 1 |
| + software encryption (keybag unwrap, AES-XTS per extent) | +0.3 to 0.5 |
| + compression (decmpfs: zlib, LZVN, LZFSE, LZBITMAP; inline and resource fork) | +0.15 to 0.25 |
| + write, plain volumes only | +3 to 5, with an open-ended verification tail |

What the estimate rests on: in linux-apfs-rw, the files dominated by modification code (`transaction.c`, `spaceman.c`, `extents.c`, `node.c`, `dir.c`, `inode.c`, `xattr.c`, `snapshot.c`) total about 12,800 of 24,850 lines, and writing also required a 9,400-line checker and a mkfs [D14]. In apfs-fuse, key management is about 19 KB of source and decmpfs about 9 KB, against a core library of roughly 150 KB once Unicode tables and the block dumper are excluded [O1]. We weight the write multiplier above the raw line ratio because of the calendar: about seven years in, corruption fixes were still landing in November 2026. These are size and elapsed-time proxies, so treat the ratios as order-of-magnitude.

## Sources

All accessed 2026-11-23.

- [R1] Apple, *Apple File System Reference*, revision 2020-06-22, 181 pages. https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
- [A1] Apple Support, "About Time Machine local snapshots". https://support.apple.com/en-us/102154
- [A2] `fsck_apfs(8)` manual page, macOS 27.2.1 (page dated May 6, 2023), read locally with `man fsck_apfs`; and `diskutil(8)`, which says `verifyVolume` runs "the appropriate fsck program". No public URL.
- [D1] linux-apfs-rw `README.rst`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/README.rst
- [D2] linux-apfs-rw `spaceman.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/spaceman.c
- [D3] linux-apfs-rw `snapshot.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/snapshot.c
- [D4] linux-apfs-rw `transaction.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/transaction.c
- [D5] linux-apfs-rw `extents.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/extents.c
- [D6] linux-apfs-rw `apfs.h`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/apfs.h
- [D7] linux-apfs-rw `super.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/super.c
- [D8] linux-apfs-rw `apfs_raw.h`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/apfs_raw.h
- [D9] linux-apfs-rw `namei.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/namei.c
- [D10] linux-apfs-rw `file.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/file.c
- [D11] linux-apfs-rw `inode.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/inode.c
- [D12] linux-apfs-rw `xattr.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/xattr.c
- [D13] linux-apfs-rw `compress.c`. https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/compress.c
- [D14] Line counts by `wc -l` over shallow clones of linux-apfs-rw at `6cf6de8` and apfsprogs at `b9c4cb4`. https://github.com/linux-apfs/linux-apfs-rw/tree/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c
- [I15] https://github.com/linux-apfs/linux-apfs-rw/issues/15
- [I17] https://github.com/linux-apfs/linux-apfs-rw/issues/17
- [I68] https://github.com/linux-apfs/linux-apfs-rw/issues/68
- [I81] https://github.com/linux-apfs/linux-apfs-rw/issues/81
- [I90] https://github.com/linux-apfs/linux-apfs-rw/issues/90
- [I130] https://github.com/linux-apfs/linux-apfs-rw/issues/130
- [I131] https://github.com/linux-apfs/linux-apfs-rw/pull/131
- [I132] https://github.com/linux-apfs/linux-apfs-rw/pull/132
- [I133] https://github.com/linux-apfs/linux-apfs-rw/issues/133
- [I134] https://github.com/linux-apfs/linux-apfs-rw/issues/134
- [I135] https://github.com/linux-apfs/linux-apfs-rw/issues/135
- [I136] https://github.com/linux-apfs/linux-apfs-rw/issues/136
- [I137] https://github.com/linux-apfs/linux-apfs-rw/issues/137
- [I138] https://github.com/linux-apfs/linux-apfs-rw/issues/138
- [I139] https://github.com/linux-apfs/linux-apfs-rw/issues/139
- [P1] apfsprogs `apfsck/` sources (`report_unknown` call sites). https://github.com/linux-apfs/apfsprogs/tree/b9c4cb404f88ffab6c4f260bbab29a8fb4784907/apfsck
- [P2] https://github.com/linux-apfs/apfsprogs/issues/24
- [P3] https://github.com/linux-apfs/apfsprogs/issues/25
- [P4] https://github.com/linux-apfs/apfsprogs/issues/26
- [P5] apfsprogs `apfsck/apfsck.8` (copyright 2019). https://github.com/linux-apfs/apfsprogs/blob/b9c4cb404f88ffab6c4f260bbab29a8fb4784907/apfsck/apfsck.8
- [C1] Paragon Software, "APFS for Linux by Paragon Software". https://www.paragon-software.com/business/apfs-linux/
- [C2] Paragon APFS SDK Community Edition README. https://github.com/Paragon-Software-Group/paragon_apfs_sdk_ce
- [O1] apfs-fuse README and `ApfsLib/` file sizes. https://github.com/sgan81/apfs-fuse
- [O2] libfsapfs README. https://github.com/libyal/libfsapfs
- [T1] The Eclectic Light Company, "APFS versions, updates and compatibility", 2023-09-02. https://eclecticlight.co/2023/09/02/apfs-versions-updates-and-compatibility/
- [K1] Linux v6.8 `Documentation/filesystems/ntfs.rst`. https://github.com/torvalds/linux/blob/v6.8/Documentation/filesystems/ntfs.rst
- [K2] Linux commit `7ffa8f3d3023`, "fs: Remove NTFS classic", 2024-01-24. https://github.com/torvalds/linux/commit/7ffa8f3d3023
- [K3] Linux v7.4-rc4 `Documentation/filesystems/ntfs.rst` and `fs/ntfs/Kconfig` (added by commit `47503f989736`, 2026-02-19). https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/filesystems/ntfs.rst
- [K4] Linux v7.4-rc4 `MAINTAINERS` (HFS, HFSPLUS, NTFS, NTFS3, EXFAT entries). https://github.com/torvalds/linux/blob/v7.4-rc4/MAINTAINERS
- [K5] Linux v7.4-rc4 `fs/hfsplus/super.c`. https://github.com/torvalds/linux/blob/v7.4-rc4/fs/hfsplus/super.c
- [K6] Commit history of `fs/hfsplus` since 2025-01-01, listed through the GitHub API. https://github.com/torvalds/linux/commits/master/fs/hfsplus
- [K7] Linux commit history of `fs/exfat/Kconfig` (first commit 2020-03-06). https://github.com/torvalds/linux/commits/master/fs/exfat/Kconfig
- [K8] Linux v7.4-rc4 `Documentation/filesystems/adding-new-filesystems.rst` (commit `e7d43a48a8e9`, 2026-05-21). https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/filesystems/adding-new-filesystems.rst
- [K9] Directory listings of `fs/` and `drivers/staging/` at v7.4-rc4. https://github.com/torvalds/linux/tree/v7.4-rc4/fs
- [K10] Kernel documentation, "Overlay Filesystem". https://docs.kernel.org/filesystems/overlayfs.html
- [K11] Linux v7.4-rc4 `fs/overlayfs/util.c`, `ovl_dentry_weird()`. https://github.com/torvalds/linux/blob/v7.4-rc4/fs/overlayfs/util.c#L202
- [H1] C. Brauner, "Re: [Bug Report] OOB-read BUG in HFS+ filesystem", 2025-04-14. https://lkml.rescloud.iu.edu/2504.1/10355.html
- [N1] Wikipedia, "NTFS-3G". https://en.wikipedia.org/wiki/NTFS-3G
- [N2] The Register, "Problems for the Linux kernel NTFS driver", 2022-04-29. https://www.theregister.com/2022/04/29/problems_for_the_linux_kernel_ntfs/
- [N3] Ubuntu bug 2019153, "ntfs3 kernel driver corrupts volume during file move operations", 2023-05-10. https://bugs.launchpad.net/ubuntu/+source/linux/+bug/2019153
- [N4] "[syzbot] Monthly ntfs3 report (Apr 2026)". https://lkml.iu.edu/hypermail/linux/kernel/2604.0/00275.html
- [N5] N. Jeon, "[PATCH v2 00/11] ntfsplus: ntfs filesystem remake", 2025-11-27. https://lkml.iu.edu/2511.3/07178.html
- [L1] LWN, "Policies for merging new filesystems", 2026-05-28. https://lwn.net/Articles/1074557/
- [L2] E. A. Fernández, "Re: [RFC PATCH 0/8] staging: apfs: init APFS module", 2025-03-15. https://lkml.iu.edu/hypermail/linux/kernel/2503.1/10507.html

[D1]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/README.rst
[D2]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/spaceman.c
[D3]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/snapshot.c
[D4]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/transaction.c
[D5]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/extents.c
[D6]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/apfs.h
[D7]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/super.c
[D8]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/apfs_raw.h
[D9]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/namei.c
[D10]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/file.c
[D11]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/inode.c
[D12]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/xattr.c
[D13]: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/compress.c
[I15]: https://github.com/linux-apfs/linux-apfs-rw/issues/15
[I17]: https://github.com/linux-apfs/linux-apfs-rw/issues/17
[I90]: https://github.com/linux-apfs/linux-apfs-rw/issues/90
[I130]: https://github.com/linux-apfs/linux-apfs-rw/issues/130
[I131]: https://github.com/linux-apfs/linux-apfs-rw/pull/131
[I132]: https://github.com/linux-apfs/linux-apfs-rw/pull/132
[I133]: https://github.com/linux-apfs/linux-apfs-rw/issues/133
[I134]: https://github.com/linux-apfs/linux-apfs-rw/issues/134
[I135]: https://github.com/linux-apfs/linux-apfs-rw/issues/135
[I136]: https://github.com/linux-apfs/linux-apfs-rw/issues/136
[I137]: https://github.com/linux-apfs/linux-apfs-rw/issues/137
[I138]: https://github.com/linux-apfs/linux-apfs-rw/issues/138
[I139]: https://github.com/linux-apfs/linux-apfs-rw/issues/139
[P1]: https://github.com/linux-apfs/apfsprogs/tree/b9c4cb404f88ffab6c4f260bbab29a8fb4784907/apfsck
[P2]: https://github.com/linux-apfs/apfsprogs/issues/24
[P3]: https://github.com/linux-apfs/apfsprogs/issues/25
[P4]: https://github.com/linux-apfs/apfsprogs/issues/26
[K11]: https://github.com/torvalds/linux/blob/v7.4-rc4/fs/overlayfs/util.c#L202
[R1]: https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
[A1]: https://support.apple.com/en-us/102154
[D14]: https://github.com/linux-apfs/linux-apfs-rw/tree/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c
[I68]: https://github.com/linux-apfs/linux-apfs-rw/issues/68
[I81]: https://github.com/linux-apfs/linux-apfs-rw/issues/81
[P5]: https://github.com/linux-apfs/apfsprogs/blob/b9c4cb404f88ffab6c4f260bbab29a8fb4784907/apfsck/apfsck.8
[C1]: https://www.paragon-software.com/business/apfs-linux/
[C2]: https://github.com/Paragon-Software-Group/paragon_apfs_sdk_ce
[O1]: https://github.com/sgan81/apfs-fuse
[O2]: https://github.com/libyal/libfsapfs
[T1]: https://eclecticlight.co/2023/09/02/apfs-versions-updates-and-compatibility/
[K1]: https://github.com/torvalds/linux/blob/v6.8/Documentation/filesystems/ntfs.rst
[K2]: https://github.com/torvalds/linux/commit/7ffa8f3d3023
[K3]: https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/filesystems/ntfs.rst
[K4]: https://github.com/torvalds/linux/blob/v7.4-rc4/MAINTAINERS
[K5]: https://github.com/torvalds/linux/blob/v7.4-rc4/fs/hfsplus/super.c
[K6]: https://github.com/torvalds/linux/commits/master/fs/hfsplus
[K7]: https://github.com/torvalds/linux/commits/master/fs/exfat/Kconfig
[K8]: https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/filesystems/adding-new-filesystems.rst
[K9]: https://github.com/torvalds/linux/tree/v7.4-rc4/fs
[K10]: https://docs.kernel.org/filesystems/overlayfs.html
[H1]: https://lkml.rescloud.iu.edu/2504.1/10355.html
[N1]: https://en.wikipedia.org/wiki/NTFS-3G
[N2]: https://www.theregister.com/2022/04/29/problems_for_the_linux_kernel_ntfs/
[N3]: https://bugs.launchpad.net/ubuntu/+source/linux/+bug/2019153
[N4]: https://lkml.iu.edu/hypermail/linux/kernel/2604.0/00275.html
[N5]: https://lkml.iu.edu/2511.3/07178.html
[L1]: https://lwn.net/Articles/1074557/
[L2]: https://lkml.iu.edu/hypermail/linux/kernel/2503.1/10507.html
