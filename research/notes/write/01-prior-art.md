# Writing APFS off a Mac: prior art

Nobody outside Apple has a writer for APFS that is both general and shown to be reliable. Four kinds of writer exist: one open kernel driver that mutates live volumes and is still fixing corruption (linux-apfs-rw, and winapfs, which runs the same code on Windows); three closed drivers whose reliability claims have no independent test behind them (Paragon for Linux, Paragon for Windows, OWC MacDrive); and open image builders that only create new containers (go-apfs-v2, ferrosys, mkapfs). This note builds on [note 04](../04-write-support.md) and corrects it in section 7.

Conventions: "What sources say" reports; "What we conclude" is our inference. "Ref p. N" is a page of Apple's reference [R1]. "Unconfirmed" marks anything not verified from a source we opened. For linux-apfs-rw, apfsprogs and winapfs we read only READMEs, man pages, release notes and issue discussion, never source.

## 1. linux-apfs-rw

### What sources say

**Stated maturity.** The README still reads: "This module is the result of reverse engineering and testing has been limited. If you make use of the write support, there is a real risk of data corruption, so mounts are read-only by default." The `readwrite` option "may corrupt your container, especially if your kernel doesn't use 4 KiB pages." Fusion writes "will likely never be supported" and encryption is not implemented [L1]. Every release, up to v0.3.22 of 2026-10-13, is flagged as a pre-release on GitHub [L2]. The Arch wiki lists it as "Read-only, experimental write support" [W1]; the t2linux wiki says "attempting to write is risky" [W2].

**How write support grew**, from issue replies and release notes:

| Date | State | Source |
|---|---|---|
| 2021-07 | Append only: "truncation is not implemented yet" | [#14][I14] |
| 2023-01 (v0.3.0) | "Writes are still very dangerous and a lot of basic features are completely missing, for example preserving old snapshots" | [L2] |
| 2023-03 (v0.3.1) | Snapshots and clones work; "the last thing that was needed to fully support writes to unencrypted volumes" | [L2] |
| 2024-01 (v0.3.6) | Node split logic reworked "to fix a handful of rarely triggered data corruption bugs" | [L2] |
| 2024-05 (v0.3.9) | Files deleted across several transactions so free queues stop filling; modified-by record changed "to better match the official driver" | [L2] |
| 2024-11 (v0.3.12) | Fixed "a serious data corruption bug for containers bigger than ~1.32 TiB, which is immediately triggered by a writable mount", and a data-loss bug near 7 TiB | [L2] |
| 2026-10 to 2026-11 | Seven externally reported defects (note 04, section 3) | [I130]–[I139] |

**Tracker status on 2026-11-24.** No issue has been opened since #139 [L3]. Changes against note 04's table:

| # | Status now |
|---|---|
| [130][I130] | Open. The stale-data half is fixed. The wrong-link-name half is not: its patch ([PR 132][I132]) is still open because the maintainer declined code written with an LLM and said "I'll come up with a patch myself" |
| [133][I133], [134][I134], [136][I136], [137][I137] | Closed after the reporter confirmed each fix: 11-20, 11-08, 11-08 and 11-12 (note 04 gives patch dates) |
| [135][I135], [139][I139], [90][I90] | Still open |
| [PR 140][I140] | New, 2026-11-23, a read-path consistency change. The maintainer deferred review: "I still have a bunch of corruption bugs to deal with..." |

**The maintainer on write safety.**

- 2024-10: on simple volumes ("case-sensitive, no snapshots, etc") the driver "has been tested to death"; "99.99% of users would be fine I think, but the remaining 0.01% would want to murder me for eating their data"; the warnings are "a bit of an exaggeration at this point" [I81].
- 2025-03, on the kernel list: "reliable enough under linux-only use", but "less confident about our compatibility with the official driver"; his xfstests subset "stopped finding intermittent bugs last year" [M1]. A week later: "I've probably done a lot of damage myself back in the day" [M2].
- 2026-10 and 11: "I guess nobody is using the driver for writing all that much, or else this would have been noticed before" [I136]; "It's very odd that xfstests doesn't catch something like this" [I137]; "16K page writes don't work. I just don't have anywhere to test them" [I139].

**Users.** Successes exist and are few. A packager reported in 2024 that a tester wrote to a Mac's internal drive from Linux and "could still keep using his macOS installation" [I81]. A Debian user wrote to a USB stick in 2025 without trouble [I103]. Two threads report mounts dropping to read-only in the middle of a copy [I17], [I90]. Debian's tracker holds 13 bugs against the package, all build or packaging failures [W3]; Launchpad lists none open [W4]; a Hacker News search returned no user report [W5]. We found no account of macOS refusing a volume after Linux wrote to it. Reddit, Ask Ubuntu and Super User could not be reached with our tools, so their contents are Unconfirmed.

### What we conclude

Write support has been feature-complete on plain volumes since March 2023: under four years, where note 04 says seven. The driver's own test suite went quiet in 2024, and the maintainer drew the right distinction in 2025: consistent with itself, uncertain against Apple's implementation. The 2026 reports bore that out. Most came from randomised tests on macOS-made images that compare every file with a model or with macOS, which xfstests cannot do. The absence of public data-loss stories says little, because by the maintainer's own estimate few people write with it.

## 2. Commercial drivers

### What sources say

| | Paragon APFS for Linux | Paragon APFS for Windows | OWC MacDrive 12 |
|---|---|---|---|
| Form | Closed kernel module, built on the user's machine with DKMS; x86 and x86-64 only, kernels 2.6.36 to 7.0.x [P1] | Windows driver [P2] | Windows driver [O1] |
| Write claim | "Full read/write access to APFS volumes!" [P1] | "APFS (read-write)" [P2]; shipped read-only by default with write "a beta feature" in 2018 [P3] | "Full read/write access to APFS volumes" [O1] |
| Encrypted volumes | "Read-only access" [P1] | "Detects volumes encrypted by FileVault"; access level not stated [P2] | "Full read/write access for encrypted APFS volumes with password authentication" [O1] |
| T2 or hardware-bound, Fusion | Neither supported [P1] | T2 "aren't supported"; containers on one physical store only [P2] | Hardware-encrypted volumes get "improved feedback", i.e. no access [O2]; Fusion not mentioned |
| Snapshots | "Read-only access to APFS snapshots" [P1] | A volume that contains snapshots is "mounted in read-only mode" [P2] | Time Machine snapshots "Full Access" [O1] |
| Compression, clones | Read and write of both "fully supported" [P1] | One compression type unsupported; clones "limited read-only support" [P2] | Not stated |
| Format, check | No format; no checker mentioned [P1] | Neither "in current version" [P2] | Formats and partitions; "Mac disk repair only available with HFS+ formatted disks" [O1] |
| macOS versions named | "10.13 High Sierra to 15 Sequoia" [P1] | "volumes created in macOS 12 Monterey" [P2] | None |
| Price | $39.95 home, $79.95 business, per a coupon listing; Paragon's page shows none [P4] | $24.95 home, $49.95 business, same listing [P4]; 10-day trial [P2] | $59.99 once, $29.99 upgrade, 5-day trial [O1] |
| Cadence | Kernel support "within 1 month after the kernel release"; no public changelog found [P1] | No changelog on the product page [P2] | 11.0 on 2023-06-29, six 11.x releases to 2026-08; 12.0 on 2026-05-27, four 12.x by 2026-07-28 [O2] |

Other products:

- **Paragon APFS SDK Community Edition** "grants read access" only [P5]; its licence forbids adding write (note 05). For embedded and OEM use Paragon offers the Linux driver on other architectures by request [P6]; a separate write SDK is Unconfirmed.
- **Tuxera** lists "Tuxera APFS" for "Linux and Linux-based embedded devices" [T1]. Search snippets call it a FUSE-based, read-only driver with write planned in 2018; those pages failed to load, so this is Unconfirmed. No write product was found.
- **UFS Explorer**, a recovery tool, decrypts APFS "in a non-destructive, read-only manner" [U1].

**Evidence of reliability.**

- MacDrive's changelog is the only vendor record that admits write bugs: "Fixed: Data corruption on very large (more than 12TB) APFS volumes" (11.0.9.0, 2023-10-12); a fix for "a bug that could cause data errors or system crashes" involving Time Machine data on APFS (11.1.1.9, 2024-06-12); "Problems deleting files on APFS volumes when files are part of a snapshot" (11.1.2.13, 2024-10-01) [O2].
- MacDrive 12's claim to be "the only Windows solution with complete APFS crash protection" [O1] has no published test behind it. OWC announced it for 28 April 2026; the changelog dates the first build 27 May [O3], [O2].
- Paragon for Windows: in one MacRumors thread a user reported the first crash in five years of a Windows 10 machine after "accessing a USB APFS drive" (2023); another reported blue screens, after which the "GPT partition scheme gets corrupted and the files on the drive become unaccessible", and was "transferring 2TB data for the 3'rd time" (2024-01); a third wrote "I still can't trust APFS for Windows" (2024-08); a fourth had "issues with with Paragon and MacDrive to the point my system was not stable" [F1]. None says whether writes were involved.
- Paragon for Linux: no review, benchmark, forum thread or bug report found; AlternativeTo shows "No comments or reviews" [P7]. Paragon's page gives no test data [P1].

### What we conclude

The two Paragon products disagree about the same format. The Windows driver goes read-only on any volume with snapshots and will not write clones; the Linux page claims full clone and compression writes. Neither names macOS 26 or 27. MacDrive 12 is the only product that claims to write software-encrypted APFS. The claim is six months old and uncorroborated, and the same vendor's version 11 shipped APFS corruption fixes for fifteen months after launch. No commercial driver advertises an APFS checker or repair, so each depends on Apple's `fsck_apfs` to find its mistakes. No independent evidence shows any of them to be safe, and forum anecdotes suggest the Windows ones are not.

## 3. Other open code that writes APFS structures

### What sources say

| Project | What it writes | Modifies existing volumes? | How it checks output | Leaves out |
|---|---|---|---|---|
| go-apfs-v2 `pkg/apfswrite` (Go, MIT, v0.18.0 of 2026-10-07) [G1]–[G3] | A complete new container from a directory tree: files, links, xattrs, resource forks, compressed files carried through as stored, several volumes, volume groups, snapshots | No. "The whole container is written as one static checkpoint (transaction id 1) ... no copy-on-write mutation." `snapshot create` rebuilds the volume into a new file. `snapshot revert` patches one superblock field, to a copy unless `--force` | Its own reader; `fsck_apfs` and `hdiutil` in macOS CI; a pinned `apfsck` in Linux CI; byte-for-byte extraction against an `hdiutil` mount; byte-identical output across runs | Encrypted volumes ("not supported and is not planned"); block sizes other than 4096 (16384 is rejected by both checkers; at 65536 "`fsck_apfs` spins without reaching a verdict"); sealing, firmlinks, bootability; any read-write mount |
| ferrosys (Rust, MIT OR Apache-2.0, v0.8.0 of 2026-11-11) [G4] | A new container from a source tree. Its empty container matches `newfs_apfs` block for block "on macOS 14, 15, 26 and 27" | No | Comparison with `newfs_apfs` output; other checks Unconfirmed | Reader refuses encrypted, sealed and Fusion; write-side limits Unconfirmed |
| mkapfs (apfsprogs) [G5] | "an experimental tool to create an APFS filesystem with a single volume" | No | Unconfirmed; open issue: fails below 512 KiB [G6] | Everything but an empty volume |
| winapfs (Windows, GPL-2.0, repository created 2026-11-17) [G7] | linux-apfs-rw's write path, in user mode on WinFsp | Yes, opt-in | "Passes its own crash and consistency tests; the macOS `fsck_apfs` check of disks written by winapfs is still pending" | Encrypted and snapshot writes "planned"; Fusion, Time Machine and system volumes refused |

Rust crates that parse APFS (`apfs`, `apfs-core`, `hadris-apfs`, `fs-apfs`, `exhume_apfs`) describe themselves as readers [G8].

go-apfs-v2's writer README says it "began as a study of mkapfs" (GPL-2.0) and "has since been reimplemented independently" [G1].

### What we conclude

Every open writer except the kernel driver avoids the hard part: building an image at one transaction needs no allocator, no free queues and no crash consistency. The builders are still useful. They show which values Apple's implementation checks at mount (section 4), and go-apfs-v2's CI, with three checkers and a content comparison, is the most thorough verification we found. The mkapfs origin of `pkg/apfswrite` needs a decision before russet ports from it, since AGENTS.md allows porting from go-apfs-v2 and forbids apfsprogs.

## 4. How Apple treats foreign writers

### What sources say

**Documentation.** The reference names "an implementation of Apple File System on another platform" among its readers (Ref p. 7). Its first revision covered "the data structures used for read-only access" (Ref p. 180). Its notice grants no licences and says it is for developing "only for Apple-branded products" (Ref p. 181). Apple's retired APFS guide (2018) says: "An open source implementation is not available at this time. Apple plans to document and publish the APFS volume format specification" [A1]. Anything said at WWDC is Unconfirmed; we opened no session.

**Rules the reference gives other implementations:**

| Rule | Page |
|---|---|
| Each volume superblock records who formatted it and the last eight modifiers: a 32-byte program identifier, a timestamp and a last transaction id, newest first. A writer shifts the array and adds itself | pp. 57, 60 |
| The container's newest-mounted-version field: "Other implementations ... must not modify this field" | p. 35 |
| An implementation marks inodes it creates for its own bookkeeping as private and touches only its own; the same for the private directory | pp. 89, 96 |
| Renames across a sync-root boundary: other implementations "should treat requests to perform these operations as errors" | p. 93 |
| Block zero is current only if the device "was last modified by a correct Apple File System implementation" | p. 8 |

**What macOS does on attach.** Disk Arbitration probes each partition and runs `fsck` before mounting an external disk; APFS then takes the latest valid checkpoint and sanity-checks it [A2]. `fsck_apfs -q` only tests whether the device is "clean" [A3]. What macOS does when that check fails is not documented in anything we opened. We found no source showing that macOS reads the modified-by history to warn or refuse: Unconfirmed.

**Observed rejections:**

- macOS "refuses to mount a container whose only checkpoint sits at a raised id with nothing before it"; go-apfs-v2 writes a predecessor checkpoint to get past this [G2].
- Apple's implementation validates values at mount that the reference does not specify, "for example the space manager free-queue node limits" [G1].
- The kernel driver's maintainer warned in 2021 that large containers from his mkfs "the official implementation of apfs will probably reject" [I17].
- `fsck_apfs` declared a volume "corrupt" after Linux merely read a file on a read-write mount [I136]. Whether macOS still mounted that volume is not reported.
- `fsck_apfs -o` repairs over-allocations, with the warning "please do not run an older fsck_apfs on newer systems with this option" [A3].

### What we conclude

Apple expects foreign writers enough to give them an identity field and rules of conduct, and documents none of what they need to allocate space. Its mount path enforces more than the reference states, so those rules have to be found by testing against macOS. A writer should stamp the modified-by history with its name and version, which makes a damaged volume attributable.

## 5. Base rates: time from first write to trust

### What sources say

| Writer | Form | First write | Trusted? | Failures on the way |
|---|---|---|---|---|
| NTFS-3G | FUSE | Announced July 2006 by "one of the senior Linux NTFS developers", forked from Linux-NTFS [N1] | Declared stable 2007-02-21 [N1]; Ubuntu's default from 7.10, 2007-10-18 [N2]. About seven months to "stable", fifteen to a distribution default | CVE batches fixed in 2021.8.22 and 2022.5.17 [N1] |
| exfat-fuse | FUSE | 0.9.0 on 2010-03-21, years before the specification [N3] | 1.0.0 on 2013-01-19 [N3]: about three years | 1.0.1: "unexpected removal of a directory if it is moved into itself"; 1.2.3 (2015): "clusters loss when file renaming replaces target" [N3] |
| exFAT, in kernel | Kernel | Samsung's driver, 2013; mainline 5.4 (2019), a much newer version in 5.7 (2020) [N4] | After Microsoft published the specification on 2019-08-28 [N4] | The 5.7 driver came "with several bug fixes and improved reliability" [N4] |
| ntfs3 | Kernel | Mainline 5.15, 2021 (note 04) | Not settled after five years: the Arch wiki says of ntfs3 and the new `ntfs` driver (Linux 7.1) "There is no objectively best driver at the moment" [N5] | 2023 Ubuntu corruption bug still open (note 04); refuses dirty volumes without `force` [N5] |
| Ext2Fsd | Windows kernel | 2002 [N6] | Never. Last release 2017 | Press warnings of crashes and data loss on ext3 in 2009 and 2012; "Ext2Fsd 0.68 cannot process EXT4 with 64-BIT mode enabled, then it could corrupt your data" [N6] |
| Paragon NTFS for Mac | macOS, closed | Unconfirmed | In wide use; one user: "NTFS for Mac has been solid" [F1] | 2022: after a move to an M1 Mac, "approximately 1 in 4" copied files corrupt with no error shown; a second user on a newer build saw none; a 2021 thread quoted there reports 2–5% [F2] |
| OWC MacDrive, APFS | Windows, closed | 11.0, 2023-06-29 [O2] | Unconfirmed | Corruption fixes at 4, 12 and 15 months [O2] |
| linux-apfs-rw | Kernel | Append-only 2021; complete on plain volumes 2023-03 [I14], [L2] | No: read-only by default [L1] | Section 1 |

Old in-kernel NTFS, HFS+ and the kernel's 2026 policy are covered in note 04.

### What we conclude

The two FUSE writers reached "stable" in seven months and three years. Both had advantages an APFS writer lacks. NTFS-3G was written by an NTFS developer on an existing code base (how many years of Linux-NTFS work that represents is Unconfirmed). exFAT is a FAT descendant with no journal, snapshots or copy-on-write. exfat-fuse still fixed a cluster-loss bug two years after 1.0, and NTFS-3G took security fixes fifteen years after its own. Kernel and closed writers show a second pattern: a change of format or platform (64-bit ext4, Apple silicon, very large volumes, snapshots present) silently breaks a writer that had worked. Userspace does not make a writer more correct, but it confines a crash to one process; the Windows APFS drivers are reported to take the machine down.

## 6. Who writes what, and how far to trust it

| Writer | Mutates live volumes | Encrypted | Volumes with snapshots | Evidence | Trust |
|---|---|---|---|---|---|
| Apple (macOS) | Yes | Yes | Yes | The reference implementation | Full |
| linux-apfs-rw | Yes, opt-in | No | Yes | Public tracker, xfstests subset, apfsck; seven outside defects in four weeks; "a bunch of corruption bugs" outstanding on 2026-11-23 | Simple Linux-made volumes: fair. Volumes shared with macOS: low |
| winapfs | Yes, opt-in | Read only | Planned | One week old; `fsck_apfs` validation "pending" | None yet |
| Paragon APFS for Linux | Yes | Read only | Snapshots read only | Vendor claims only | Unknown |
| Paragon APFS for Windows | Yes | Not stated | Volume forced read-only | Vendor claims; forum reports of crashes and of a lost partition table | Low |
| OWC MacDrive 12 | Yes | Claimed | Claimed | Changelog admits corruption in version 11; no test of 12 | Unknown |
| go-apfs-v2, ferrosys | No, new images | No | go-apfs-v2 builds them in | `fsck_apfs`, `hdiutil`, apfsck, `newfs_apfs` comparison | Good, for building images |
| mkapfs | No, new empty volume | No | No | "experimental" | Test images only |

Tuxera APFS, UFS Explorer, Paragon's SDK CE and the Rust and Go libraries are readers.

## 7. Corrections to note 04

- "Even the commercial writer stops at encrypted volumes and snapshots" holds for Paragon only. MacDrive 12 claims both since May 2026 [O1]; `REPORT.md` section 4 repeats the point.
- "Write work is about seven years old" overstates maturity. Truncation arrived in 2021 and snapshot-safe writes in March 2023 [I14], [L2].
- The issue table undercounts. Release notes record corruption bugs the maintainer found himself: node splits (v0.3.6) and containers above 1.32 TiB (v0.3.12) [L2].
- Half of #130 (the link name) is unfixed; the closing dates of #133 to #137 are in section 1.
- exFAT: Microsoft published the specification on 2019-08-28, before the 5.4 and 5.7 drivers [N4]. The new `ntfs` driver shipped in Linux 7.1 [N5].
- Paragon for Linux is x86 only, lists kernels to 7.0.x and macOS to 15 [P1].

## 8. Lessons for a new writer

1. Test with macOS writing in turn and compare file contents. linux-apfs-rw's own tests went quiet two years before outside testers found seven defects.
2. Use `fsck_apfs -n -W`, apfsck and a byte model together. Each misses what another catches.
3. Start where the image builders already succeed: new files in new extents, on a volume whose every feature is recognised. Refuse snapshots, encryption, sealed, Fusion and unknown flags.
4. Preserve what you do not understand. Issue 136 came from rewriting a field macOS had set, and the reference's rules for private inodes and the mounted-version field ask for the same restraint.
5. Budget for a moving target. In late 2026 the closed drivers name macOS 12 or 15 as their newest.
6. Limit the damage of a failure: abort to read-only on a surprise but never on an expected error (#134), and flush around the superblock write (#137).
7. Stamp the modified-by history with the writer's name and version.
8. Expect years. The fastest userspace precedent took seven months, with an expert author and existing code, on a simpler format.

## Unconfirmed

- Any user account of data loss or macOS refusal after linux-apfs-rw writes (Reddit, Ask Ubuntu, Super User, Stack Exchange and Asahi channels were not searched successfully).
- Independent tests of Paragon's or OWC's write claims; Paragon's version numbers, changelogs and first-party prices; support for volumes written by macOS 26 or 27 in any commercial driver.
- Tuxera APFS being read-only and FUSE-based; any Paragon OEM write SDK; other Windows tools (TransMac, DiskInternals) were not checked.
- Whether macOS acts on the modified-by history, and what it does when the attach-time check fails.
- Apple's WWDC statements on the format.
- ferrosys's verification beyond the `newfs_apfs` comparison; whether the #130 link-name bug has a fix in the driver's tree.

## Sources

All accessed 2026-11-24.

- [R1] Apple, *Apple File System Reference*, revision 2020-06-22. https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
- [A1] Apple, *Apple File System Guide*, FAQ (retired; updated 2018-06-04). https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/APFS_Guide/FAQ/FAQ.html
- [A2] H. Oakley, "How APFS mounts an external disk: 1 Basics", 2023-03-30. https://eclecticlight.co/2023/03/30/how-apfs-mounts-an-external-disk-1-basics/
- [A3] `fsck_apfs(8)` manual page, read locally with `man` on macOS 27. No public URL.
- [L1] linux-apfs-rw README. https://github.com/linux-apfs/linux-apfs-rw#readme
- [L2] linux-apfs-rw release notes, v0.3.0 to v0.3.22. https://github.com/linux-apfs/linux-apfs-rw/releases
- [L3] linux-apfs-rw issue and pull-request lists. https://github.com/linux-apfs/linux-apfs-rw/issues
- [I14] https://github.com/linux-apfs/linux-apfs-rw/issues/14
- [I17] https://github.com/linux-apfs/linux-apfs-rw/issues/17
- [I81] https://github.com/linux-apfs/linux-apfs-rw/issues/81
- [I90] https://github.com/linux-apfs/linux-apfs-rw/issues/90
- [I103] https://github.com/linux-apfs/linux-apfs-rw/issues/103
- [I130] https://github.com/linux-apfs/linux-apfs-rw/issues/130
- [I132] https://github.com/linux-apfs/linux-apfs-rw/pull/132 (discussion only)
- [I133] https://github.com/linux-apfs/linux-apfs-rw/issues/133
- [I134] https://github.com/linux-apfs/linux-apfs-rw/issues/134
- [I135] https://github.com/linux-apfs/linux-apfs-rw/issues/135
- [I136] https://github.com/linux-apfs/linux-apfs-rw/issues/136
- [I137] https://github.com/linux-apfs/linux-apfs-rw/issues/137
- [I138] https://github.com/linux-apfs/linux-apfs-rw/issues/138
- [I139] https://github.com/linux-apfs/linux-apfs-rw/issues/139
- [I140] https://github.com/linux-apfs/linux-apfs-rw/pull/140 (maintainer's comment only)
- [M1] E. A. Fernández, "Re: [RFC] apfs: thoughts on upstreaming an out-of-tree module", 2025-03-07. https://lkml.iu.edu/hypermail/linux/kernel/2503.0/11369.html
- [M2] E. A. Fernández, "Re: [RFC PATCH 0/8] staging: apfs: init APFS module", 2025-03-15. https://lkml.iu.edu/hypermail/linux/kernel/2503.1/10507.html
- [W1] ArchWiki, "File systems". https://wiki.archlinux.org/title/File_systems
- [W2] t2linux wiki, "State of features". https://wiki.t2linux.org/state/
- [W3] Debian bug reports for source package linux-apfs-rw. https://bugs.debian.org/cgi-bin/pkgreport.cgi?src=linux-apfs-rw;archive=both
- [W4] Launchpad, bugs in Ubuntu's linux-apfs-rw. https://bugs.launchpad.net/ubuntu/+source/linux-apfs-rw
- [W5] Hacker News search for "linux-apfs-rw". https://hn.algolia.com/api/v1/search?query=linux-apfs-rw&tags=(story,comment)&hitsPerPage=30
- [P1] Paragon, "APFS for Linux" (home edition page). https://www.paragon-software.com/us/home/apfs-linux/
- [P2] Paragon, "APFS for Windows". https://www.paragon-software.com/home/apfs-windows/
- [P3] J. Vigo, "APFS for Windows enables cross-platform compatibility", TechRepublic, 2018-07-02. https://www.techrepublic.com/article/apfs-for-windows-app-review/
- [P4] Irish Times discounts, Paragon Software listing (third-party prices). https://www.irishtimes.com/discounts/paragon-software
- [P5] StorageNewsletter, "Free Paragon APFS SDK Community Edition", 2019-07-19. https://www.storagenewsletter.com/?p=204365
- [P6] Paragon, "APFS for Linux" (business page). https://www.paragon-software.com/business/apfs-linux/
- [P7] AlternativeTo, "APFS for Linux by Paragon Software". https://alternativeto.net/software/apfs-for-linux-by-paragon-software/about
- [O1] OWC, MacDrive 12 product page. https://eshop.macsales.com/shop/macdrive
- [O2] OWC, "MacDrive Downloads & Changelog". https://software.owc.com/support/macdrive/downloads/
- [O3] OWC blog, "Introducing OWC MacDrive 12", 2026-04-18. https://www.owc.com/blog/introducing-owc-macdrive-12-full-native-support-for-mac-drives-on-windows
- [T1] Tuxera, products page reached from the Tuxera APFS URL. https://tuxera.com/products/tuxera-apfs
- [U1] UFS Explorer, "Decrypting encrypted storages". https://www.ufsexplorer.com/feature-catalog/decrypting-storages/
- [F1] MacRumors forums, "Anybody tried APFS for Windows by Paragon?", 2023-05-27 to 2024-08-18. https://forums.macrumors.com/threads/anybody-tried-apfs-for-windows-by-paragon.2390677/
- [F2] MacRumors forums, "Paragon NTFS on Apple M1: corrupted files", 2022-03-31 onward. https://forums.macrumors.com/threads/paragon-ntfs-on-apple-m1-corrupted-files.2340236/
- [G1] go-apfs-v2, `pkg/apfswrite/README.md`. https://github.com/deploymenttheory/go-apfs-v2/blob/main/pkg/apfswrite/README.md
- [G2] go-apfs-v2, `TOOLS_STATUS.md` and `TOOLS_ROADMAP.md`. https://github.com/deploymenttheory/go-apfs-v2/blob/main/TOOLS_STATUS.md
- [G3] go-apfs-v2, `README.md` and releases. https://github.com/deploymenttheory/go-apfs-v2
- [G4] ferrosys 0.8.0, crate README. https://crates.io/crates/ferrosys
- [G5] `mkapfs(8)` manual page, Debian. https://manpages.debian.org/testing/apfsprogs/mkapfs.8.en.html
- [G6] apfsprogs issue list. https://github.com/linux-apfs/apfsprogs/issues
- [G7] winapfs README. https://github.com/christofilojohn/winapfs#readme
- [G8] crates.io search for "apfs". https://crates.io/search?q=apfs
- [N1] Wikipedia, "NTFS-3G". https://en.wikipedia.org/wiki/NTFS-3G
- [N2] Wikipedia, "Ubuntu version history", Ubuntu 7.10. https://en.wikipedia.org/wiki/Ubuntu_version_history
- [N3] exfat (FUSE) `ChangeLog`. https://raw.githubusercontent.com/relan/exfat/master/ChangeLog
- [N4] Wikipedia, "exFAT". https://en.wikipedia.org/wiki/ExFAT
- [N5] ArchWiki, "NTFS", last edited 2026-11-16. https://wiki.archlinux.org/title/NTFS
- [N6] Wikipedia, "Ext2Fsd". https://en.wikipedia.org/wiki/Ext2Fsd

[I14]: https://github.com/linux-apfs/linux-apfs-rw/issues/14
[I17]: https://github.com/linux-apfs/linux-apfs-rw/issues/17
[I81]: https://github.com/linux-apfs/linux-apfs-rw/issues/81
[I90]: https://github.com/linux-apfs/linux-apfs-rw/issues/90
[I103]: https://github.com/linux-apfs/linux-apfs-rw/issues/103
[I130]: https://github.com/linux-apfs/linux-apfs-rw/issues/130
[I132]: https://github.com/linux-apfs/linux-apfs-rw/pull/132
[I133]: https://github.com/linux-apfs/linux-apfs-rw/issues/133
[I134]: https://github.com/linux-apfs/linux-apfs-rw/issues/134
[I135]: https://github.com/linux-apfs/linux-apfs-rw/issues/135
[I136]: https://github.com/linux-apfs/linux-apfs-rw/issues/136
[I137]: https://github.com/linux-apfs/linux-apfs-rw/issues/137
[I138]: https://github.com/linux-apfs/linux-apfs-rw/issues/138
[I139]: https://github.com/linux-apfs/linux-apfs-rw/issues/139
[I140]: https://github.com/linux-apfs/linux-apfs-rw/pull/140
[R1]: https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
[A1]: https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/APFS_Guide/FAQ/FAQ.html
[A2]: https://eclecticlight.co/2023/03/30/how-apfs-mounts-an-external-disk-1-basics/
[A3]: #sources
[L1]: https://github.com/linux-apfs/linux-apfs-rw#readme
[L2]: https://github.com/linux-apfs/linux-apfs-rw/releases
[L3]: https://github.com/linux-apfs/linux-apfs-rw/issues
[M1]: https://lkml.iu.edu/hypermail/linux/kernel/2503.0/11369.html
[M2]: https://lkml.iu.edu/hypermail/linux/kernel/2503.1/10507.html
[W1]: https://wiki.archlinux.org/title/File_systems
[W2]: https://wiki.t2linux.org/state/
[W3]: https://bugs.debian.org/cgi-bin/pkgreport.cgi?src=linux-apfs-rw;archive=both
[W4]: https://bugs.launchpad.net/ubuntu/+source/linux-apfs-rw
[W5]: https://hn.algolia.com/api/v1/search?query=linux-apfs-rw&tags=(story,comment)&hitsPerPage=30
[P1]: https://www.paragon-software.com/us/home/apfs-linux/
[P2]: https://www.paragon-software.com/home/apfs-windows/
[P3]: https://www.techrepublic.com/article/apfs-for-windows-app-review/
[P4]: https://www.irishtimes.com/discounts/paragon-software
[P5]: https://www.storagenewsletter.com/?p=204365
[P6]: https://www.paragon-software.com/business/apfs-linux/
[P7]: https://alternativeto.net/software/apfs-for-linux-by-paragon-software/about
[O1]: https://eshop.macsales.com/shop/macdrive
[O2]: https://software.owc.com/support/macdrive/downloads/
[O3]: https://www.owc.com/blog/introducing-owc-macdrive-12-full-native-support-for-mac-drives-on-windows
[T1]: https://tuxera.com/products/tuxera-apfs
[U1]: https://www.ufsexplorer.com/feature-catalog/decrypting-storages/
[F1]: https://forums.macrumors.com/threads/anybody-tried-apfs-for-windows-by-paragon.2390677/
[F2]: https://forums.macrumors.com/threads/paragon-ntfs-on-apple-m1-corrupted-files.2340236/
[G1]: https://github.com/deploymenttheory/go-apfs-v2/blob/main/pkg/apfswrite/README.md
[G2]: https://github.com/deploymenttheory/go-apfs-v2/blob/main/TOOLS_STATUS.md
[G3]: https://github.com/deploymenttheory/go-apfs-v2
[G4]: https://crates.io/crates/ferrosys
[G5]: https://manpages.debian.org/testing/apfsprogs/mkapfs.8.en.html
[G6]: https://github.com/linux-apfs/apfsprogs/issues
[G7]: https://github.com/christofilojohn/winapfs#readme
[G8]: https://crates.io/search?q=apfs
[N1]: https://en.wikipedia.org/wiki/NTFS-3G
[N2]: https://en.wikipedia.org/wiki/Ubuntu_version_history
[N3]: https://raw.githubusercontent.com/relan/exfat/master/ChangeLog
[N4]: https://en.wikipedia.org/wiki/ExFAT
[N5]: https://wiki.archlinux.org/title/NTFS
[N6]: https://en.wikipedia.org/wiki/Ext2Fsd
