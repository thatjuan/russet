# Verifying a writer, and the risk of shipping one

No single oracle proves a written volume valid. `fsck_apfs` passed two of the seven linux-apfs-rw defects found in autumn 2026, and both changed file contents (note 04, section 3). A credible proof combines Apple's checker, a full read of the volume on macOS, a model of what was written, and an invariant checker of our own. That checker can run before the commit record is written, under two conditions given in section 4. The first writable scope we would choose is new files only, staged and committed as one verified batch, on image files.

Conventions. "Sources say" reports a cited source. "We conclude" and "Judgement" are ours. "Unconfirmed" marks what no source we opened settles. Note 04 is `research/notes/04-write-support.md`; its issue table is used here and not repeated. No VM or device was operated. The local evidence is the manual pages of macOS 27.2.1 and the bytes and logs of our own fixtures.

## A. Verification

### 1. `fsck_apfs` and a macOS mount as oracles

Sources say. The manual page documents these options [M1]:

| Option | Documented effect |
|---|---|
| `-n` | Never repair |
| `-y` | Always repair |
| `-q` | Quick check of whether the device is "clean"; no repairs by default |
| `-l` | Live verification of a container mounted read-write; no repairs; may stall the system |
| `-s` | Print the space verification summary |
| `-S` | Skip iteration of snapshots; top-level snapshot structures are still checked |
| `-o` | Repair overallocations; "please do not run an older fsck_apfs on newer systems with this option" |
| `-b num`, `-c` | Cache block size in KB; cache statistics |
| `-C` | Sync the container before freezing it in live mode |
| `-d` | Extra debugging output |
| `-E path` | Also write the warning and error summary to a path, `-` for stdout |
| `-F` | Force checking of encrypted volumes, which must be unlocked |
| `-M` | Skip checks that need decryption; unencrypted metadata is still checked |
| `-g`, `-x` | Output for other programs; XML output |
| `-W` | Treat warnings as fatal; without it, warnings exit 0 |
| `-T`, `-D` | B-tree node repairs; search free blocks for candidate nodes |

- Exit status: "0 on success, and >0 if error occurs" [M1]. Apple documents no individual values. Disk Utility logs show 8 for a failed check [AC], and 65 appears when the device is mounted with write access [E2].
- `diskutil verifyVolume` and `repairVolume` run "the appropriate fsck program" and verify the underlying APFS container first. The `diskutil(8)` page of macOS 27.2.1 has no `verifyContainer` verb [M2]. Disk Utility's First Aid runs `fsck_apfs -y -x`, so it repairs [E4].
- What it checks, from the phases in our fixture logs: container superblock and checkpoint, space manager, free-queue trees, object maps, encryption key structures, and per volume the superblock, snapshot metadata, fsroot tree and extent-reference tree, then "Verifying allocated space" [FL]. On a damaged volume it compared extent reference counts, the allocation count, the bitmap and a data stream's allocated size against what it computed from the tree [I136].
- What it does not check: 3,192 stale bytes after a truncate and two files sharing one data stream both passed it, and a wrong primary-link name passed it while apfsck objected [I130][I133]. Durability is outside any checker's view: every crash point of a driver that never flushed passed apfsck [I137].
- Versions: "never run an older version of Disk Utility or fsck_apfs on a newer APFS container or volume" [E3].
- Duration: without `-S` it checks every snapshot, and "checking dozens or even hundreds of backup snapshots stored on hard disks can take many hours" [E4][E5].
- At attach: "Disk Arbitration might invoke fsck_apfs -q before mounting an APFS Volume" [M2][E1]. A quick check "hasn't checked anything other than overall integrity of the volume" [E5]. After an unclean unmount block zero may hold an old superblock; mount takes the newest valid checkpoint and falls back to an older one if an ephemeral object is malformed [R1 p. 26].

We conclude:

- The verdict command is `-n -W` on the raw container device, with `-F` after unlocking an encrypted volume, plus `-s` and `-E -` for the record. Any non-zero exit fails, and the text must also say "appears to be OK" for the container and every volume, as `fixtures/make.sh` already requires. It runs on the macOS release that last wrote the image, or a newer one. A second pass with `-y` on a copy shows whether damage is repairable.
- macOS runs no full check at attach, so a structurally damaged volume can mount. What the user then sees is Unconfirmed and should be recorded in the VM for each class of deliberate damage.
- Mounting on macOS and reading every file adds what `fsck_apfs` cannot see: contents through Apple's own decryption and decompression, lookup of every name under Apple's case and normalisation rules, attributes, link counts, and acceptance by the kernel driver, which is separate code from the checker. It also lets macOS write next, the only way the defects of #133 and #136 appeared.

### 2. A round-trip harness on macOS VMs

Design, ours:

| Step | Where | What runs |
|---|---|---|
| 1 | Linux | Copy a macOS-made template; apply a seeded operation sequence through russet; run our checker; write the expected manifest from the model |
| 2 | Transfer | Sparse-aware copy to the Mac, then into the VM through the VM manager |
| 3 | VM | Attach without mounting; `fsck_apfs -n -W`; mount with stored owners; walk the tree into a manifest; compare with the expected one |
| 4 | VM | Apply a seeded macOS sequence; unmount; `fsck_apfs` again; second manifest; detach |
| 5 | Linux | russet verifies against the second manifest, runs the full checker, writes again; repeat |

- The manifest extends the fixture format, which already has paths, types, modes, owners, link counts, sizes, hashes, modification times, symlink targets and attribute hashes [FX]. It needs BSD flags, the other times, and a lookup of each name in its other case and normalisation forms.
- Automate all of it: one VM per supported macOS release, reverted to a clean snapshot per batch, many small images per boot.
- Determinism: fixed seeds on both sides, an allow-list for what macOS adds by itself (`com.apple.provenance` on each file, `.fseventsd` "depending on timing" [FX]), and the macOS build recorded with each verdict. Block addresses will still vary: the over-allocated block of #136 "comes and goes with timing" [I136].
- Cost, an estimate to be measured: 10 to 20 seconds per round trip of a small image, since six fixtures take half a minute including creation [FX]. That is several thousand round trips per VM per day. The licence allows two macOS VMs per Mac (note 05).

### 3. Differential testing against macOS

Apply one operation script to two copies of a starting image, once by macOS in the VM and once by russet.

| Comparable | Not comparable |
|---|---|
| Logical tree: names, contents, sizes, attributes, modes, link counts | Block addresses, object and transaction identifiers |
| `fsck_apfs` and apfsck verdicts | Timestamps, UUIDs, the `modified_by` history |
| File, directory and symlink counters | Free space exactly: macOS preallocates on its own schedule [I136] |
| Structural invariants holding on both | Checkpoint count: macOS commits on its own timers |
| A census of record kinds, flags and extended fields per operation | |

Judgement: the census is the most useful comparison. It shows which records and fields Apple writes for an operation that we do not, so an undocumented convention such as over-allocation surfaces before it becomes a bug. It reads our own images as bytes, inside the clean-room rules.

Prior work. Three of the 2026 reports came from randomised tests checked against a model, two of them running macOS and Linux in turn [I130][I133][I136]. Metis runs a file system beside a reference implementation and compares abstract states; it found 12 bugs in five file systems [METIS]. SibylFS turned an executable POSIX model into an oracle with over 21,000 tests [SIBYL]. Amazon validated a Rust storage node by property-based testing against reference models and kept 16 issues out of production [SHARD].

### 4. An invariant checker of our own, run before commit

| Invariant | Catches |
|---|---|
| Every block written before the commit record was free in the committed state, or is a ring slot outside the committed checkpoint | In-place damage to committed data, sibling volumes included |
| Every new object has a valid checksum, the new transaction identifier, the right type and identifier | Malformed objects, as in #15 |
| Reachable blocks equal allocated blocks: each referenced once, or with a reference count equal to its referrers; none allocated and unreferenced | Double allocation, leaks, the orphan extents of #134 |
| Bitmap bits that changed equal blocks newly referenced plus blocks queued as freed; every other bit is unchanged | Freeing a block that belongs to another volume |
| Free counts, per-chunk counts and the volume's allocation count equal the bitmaps | The counter errors of #136 |
| Every virtual identifier resolves through its object map to a block carrying that identifier | Dangling or stale mappings |
| B-tree keys ordered within and across nodes; parent keys, levels and entry counts consistent | Bad splits and merges |
| Each directory entry names an existing inode; child and link counts match; the stored hash matches the normalised name; no two names are equal under the volume's rules; the primary link name matches | The link-name defect of #130, duplicate names |
| The allocated size of each data stream equals its extents; volume counters are consistent | #136, counter drift |
| On an encrypted volume each new extent decrypts, with its `crypto_id`, to the bytes that were written | A wrong key or tweak, which is silent wrong contents |
| The tree read back through the read path equals the model or the staged batch | Whatever a model can state |

Can it run before the commit? Sources say a checkpoint becomes current when its superblock is the valid one with the highest transaction identifier, and that the descriptor area is a ring [R1 p. 26]. We conclude that a transaction's new blocks, written to space the committed state calls free and to the next ring slots, are invisible to any mount until that superblock exists. A checker can open the candidate state from a superblock held in memory, read it back from the device through the verifying read path, and decide. A failure abandons the transaction with nothing to undo. Two conditions apply:

1. The writer never overwrites a block reachable from the committed checkpoint. That includes the space manager's own bitmap blocks; the reference lists fields that suggest a ring for them (`sm_ip_bm_free_head`, `sm_ip_bm_free_tail`) and describes none [R1 p. 162]. Unconfirmed: that every structure can be written copy-on-write the way Apple expects.
2. The new checkpoint fits in the rings without reaching the committed checkpoint's slots. On our fixtures the descriptor area is 8 blocks at 40 to 100 MiB and 20 blocks at 1.2 GiB, two per checkpoint, and the data area 124 to 1,340 blocks at four or five per checkpoint [FL]. Unconfirmed: the sizes on large containers.

The device trait should enforce the first invariant too: a wrapper that holds the committed bitmap and refuses any write to an allocated block rules out in-place damage whatever the writer's logic does.

Cost. Every rewritten object carries the new transaction identifier, so a walk that stops at subtrees older than the transaction visits only what changed. A delta check therefore costs in proportion to the transaction and needs no list from the writer. A full check walks all metadata: the reader's cold walk runs at 218,122 entries a second on NVMe (README), so seconds for half a million files there; a hard disk behind USB is unmeasured. A locked sibling volume cannot be walked; for it the bitmap rule in row four and an unchanged superblock are the whole check. Reading new data back to compare hashes doubles data I/O.

Limits, judgement: the checker shares our reading of the format with the writer and cannot catch a shared misreading. Two practices reduce that. Every invariant must hold on every image macOS has written. Each invariant also gets a deliberately damaged image that it must flag, compared with what `fsck_apfs` says of the same damage.

### 5. Crash-consistency testing

| Method | How crash states are made | Found | Fit |
|---|---|---|---|
| ALICE and BOB (Pillai et al., OSDI 2014) | Reorders and drops operations of a trace under a model of each file system's persistence properties | 60 vulnerabilities in 11 applications; properties vary across six file systems [ALICE] | Its terms (ordering, atomicity) state what we promise |
| CrashMonkey and ACE, "B3" (Mohan et al., OSDI 2018) | Records block I/O; crashes after persistence calls; enumerates small workloads exhaustively | 24 of 26 known bugs, 10 new; most need three or fewer operations [B3] | Direct: every sequence of one to three supported operations |
| Hydra (Kim et al., SOSP 2019) | Fuzzer with pluggable checkers, one for crash consistency, on a library OS | 91 new bugs in ext4, Btrfs and F2FS; 11 crash-consistency bugs, two verified file systems among them [HYDRA] | One checker per bug class |
| Chipmunk (LeBlanc et al., EuroSys 2023) | Records writes to persistent memory and replays them into crash images | 23 new bugs in five file systems [CHIP] | Record and replay |
| dm-log-writes, dm-flakey | Kernel targets. The first logs every write, holding unflushed ones until the next flush to "simulate the worst case scenario with regard to power failures" [KLW]; the second drops, fails or corrupts writes on a schedule [KFL] | The missing flush of #137: 39 of 40 points after `fsync` held old state [I137] | Cross-check that our log matches what reaches the device |
| FiSC, eXplode (OSDI 2004, 2006), Metis (FAST 2024) | Model checking: explore operations and crash points systematically | 32 bugs in three file systems; 36 across 17 storage systems [FISC][EXPL] | Small-scope exhaustive runs, cheap on a memory device |

We conclude. russet reaches the device through one trait, so a recording implementation logs every write and flush deterministically, with no kernel support. From a log, generate:

- every prefix of the write sequence, which is what a killed server leaves and includes every flush boundary;
- for the writes since the last flush, every subset when there are few and a sample otherwise, in any order;
- torn writes: part of a multi-sector write new, the rest old or garbage. Thirteen of fifteen SSDs tested under power faults showed shorn writes, bit corruption or worse [ZHENG].

Each state must open as exactly the state before or after a commit, pass the full checker, and hold all data whose `fsync` had returned. A sample of states where the superblock persists and one of its checkpoint blocks does not should go to macOS: the reference says mount falls back [R1 p. 26], and the commit order is undocumented (note 04). Judgement: the kernel orders buffered writes itself, so writes should bypass the page cache or be synced before the log counts them as ordered; a dm-log-writes run confirms it.

### 6. Fuzzing the writer

- Sequences against a model. `proptest`'s state-machine support generates transitions from a reference model, applies them to the system under test, checks invariants after each, and shrinks a failure by deleting transitions [PT]. A `cargo fuzz` target that decodes a sequence with `arbitrary` adds coverage guidance for long runs. After every commit run the checker, then compare the tree with the model. Device errors, a full volume and crash points are inputs too; #130 and #134 both involved an error path.
- Damaged images. Janus mutates image metadata and generates system calls for that image, and reported 90 kernel bugs across eight file systems [JANUS]. It ran on a library OS to get a fresh state per run, which a library with a memory device already has. The existing checksum-repairing mutator supplies the image side [FZ]. syzkaller mounts supplied images and cannot build valid ones (note 05).
- Judgement on refusal: yes, a writer should refuse on any checksum failure. A reader can fail one request; a writer trusts the space manager, and if the bitmap is wrong any allocation can destroy live data. Opening read-write should require the full check to pass, and a later failure should abandon the transaction and leave the mount read-only. The fuzz property: after any sequence on a damaged image, no block allocated in the original has changed.

### 7. Existing suites through FUSE

| Suite | Catches | Needs | Applies from |
|---|---|---|---|
| fstests `generic/` | Regressions across the POSIX surface | `FSTYP=fuse`, `FUSE_SUBTYP`, a `/sbin/mount.fuse.<subtype>` helper, test and scratch devices [XF] | Full POSIX writes |
| `fsx` | Wrong data in one file under random writes, truncates, mapped I/O and hole operations [FSX] | Overwrite and truncate | Overwrite scopes; it targets the class of #130 |
| `fsstress` (group `stress` [XG]) | Crashes and hangs under metadata load; pair it with a check afterwards | Delete and rename | Scope (b) |
| pjdfstest | POSIX call semantics [PJD] | Root | Any scope, for the calls offered |

- Groups that will not run or will fail without the feature: `punch`, `zero`, `collapse`, `insert`, `prealloc`, `clone`, `dedupe`, `quota`, `acl`, `encrypt`, `casefold`, `swap`, `shutdown`, `freeze`, `idmapped` [XG].
- Unconfirmed: how fstests makes a scratch file system for `FSTYP=fuse` when the format has no `mkfs`; we would restore a macOS-made template. In November 2025 the configuration for a FUSE server of a real on-disk format (fuse2fs) was still under review [XE].
- LTP runs system-call tests in a directory chosen with `TMPDIR` [LTP] and adds little over the rows above.
- Judgement: these suites assume delete and overwrite, so they gate full POSIX support and cannot gate a create-only step. They also need a case-sensitive volume.

### 8. `apfsck` as a second structural oracle

Sources say: "an experimental tool", "only intended for testing", which reports and never repairs. `-c` reports signs of a recent crash, `-u` unknown features, `-w` "unexplained inconsistencies that may or may not be corruption"; it exits 0 if there was nothing to report and 1 otherwise [PM]. It objected to the primary-link name that `fsck_apfs` passed, and to an inconsistent stream size after macOS appended to a shared stream [I130][I133]. Its three failures on untouched macOS 27 containers (8 GiB or more, any encrypted volume, any LZVN file) were still open on 2026-11-24 [P24][P25][P26].

We conclude: run it with `-c -u -w` on templates that avoid those three conditions, record its verdict on the untouched template, and count only new complaints. It cannot gate encrypted volumes.

### 9. Real devices

Images cannot show a bridge that misreports its cache. Linux strips flushes for a device that reports no volatile cache [KWC], and the kernel logs in two reports show drives announced as "Assuming drive cache: write through" and "Write cache: disabled" [I17][I103]. Nor can they show unplugging mid-write, bus resets, write errors mid-transaction, or the structures of containers of real size, such as allocation zones at 8 GiB [P24].

A protocol, judgement: sacrificial drives only, formatted by macOS; a full raw copy before each session; write, unmount, check on macOS, compare manifests; then unplug tests on a hub with switchable port power, each followed by the same checks, with the flush requests seen at the block layer recorded as #137 did. Attach test drives to a macOS VM where possible. Unconfirmed: that the VM manager passes USB storage through.

## B. Risk and staging

### 10. The realistic chance of data loss

Evidence. About seven years into its write work, linux-apfs-rw yielded seven defects to outside differential testing in under four weeks; two were invisible to both checkers and one was triggered by reading (note 04). Its maintainer in 2024: "99.99% of users would be fine I think, but the remaining 0.01% would want to murder me for eating their data" [I81]. ntfs3 and HFS+ were still receiving corruption fixes years after merging, and NTFS-3G took batches of CVE fixes in 2021 and 2022 (note 04). A new MIT writer in Rust describes its APFS output as "round-tripped through a real macOS mount" and "not yet `fsck_apfs`-clean" [FT]. No report of macOS refusing a volume after Linux writes was found (note 04; Unconfirmed that none exists).

Judgement: a new writer will contain data-affecting defects when it first runs. We control which classes remain possible and whether an oracle meets them before a user does.

| Class | Evidence | Seen by | Reduced by |
|---|---|---|---|
| Silent wrong file contents | #130, #133: clean under both checkers | Model comparison, read-back before commit, macOS manifest | No overwrite, truncate or clone |
| A volume macOS refuses or panics on | None public | Mount in the VM | Checkpoint rollback (section 13) |
| Damage `fsck_apfs` repairs | #134 after its first fix, #136 | `fsck_apfs -n -W` | Never rewriting records macOS wrote |
| Recent writes lost after a crash | #137 | Crash states, flush counts | One commit with a flush on each side |
| Damage to sibling volumes | None public | The bitmap rule, the device guard, manifests of every volume before and after | Never freeing a block the session did not allocate |
| A torn write of block 0 or a ring superblock | #71: 82 of 1,000 crash states sent to macOS 27 and 26. A torn block 0 with garbage after its first sector is not recognised; a torn ring superblock mounts as the earlier checkpoint but fails `fsck_apfs -n -W`. macOS's own writes of these blocks share the exposure | The macOS crash sample, counted apart by signature | Writing block 0 only at unmount, changed only in its first sector |

Specific to APFS: the volumes of a container share its free space and one space manager [R1 p. 26], so a wrong bit can free a block of a volume nobody mounted, an encrypted one included; the allocator is undocumented; Apple changes the format unannounced, as with the keybag layout of macOS 27.0.1 (note 04). Specific to russet: Rust and a checked read path remove memory-safety faults and panics on hostile input, and no logic errors. A userspace server also dies more easily than a kernel, so the unclean-stop path will run in normal use.

### 11. Staging

How others staged it, sources say:

| Project | Staging |
|---|---|
| NTFS-3G | First beta 2006-07-14, "stable" 1.0 on 2007-02-21. Refusals came later: mount denied under Windows 8 fast restart (2013), read-only fallback when hibernated (2017) [NT] |
| linux-apfs-rw | Read-only unless `readwrite` is given, with a corruption warning; a build flag for packagers since 2024 [I81] |
| ntfs3 | Merged without a label; corruption reports and a replacement driver within five years (note 04) |
| bcachefs | Carried an experimental label; its author announced "the experimental label is coming off in 6.18" [BC], and the code left the kernel in 6.18 (note 05) |
| OpenZFS | Per-feature states disabled, enabled and active; a pool with an unsupported active feature imports read-only only if that feature is read-only compatible [ZF] |

The OpenZFS lesson is that the gate belongs to on-disk features. APFS has comparable flag classes (note 04), and russet can add an allow-list of record kinds and of the last writer's version.

Gates, all judgement; the numbers are proposals:

| Stage | Entry | Exit |
|---|---|---|
| (i) Image files only; block devices refused | Checker calibrated on every macOS-made image we hold; device guard on | 100 million fuzzed sequences since the last change to format code with no invariant failure or model mismatch; 10,000 macOS round trips per supported release with no warning under `-W` and no manifest difference; every crash state of all one- and two-operation workloads valid, three-operation ones sampled; 1,000 crash states accepted by macOS |
| (ii) Real devices behind a flag, a printed warning and a typed backup acknowledgement | Stage (i) exit; rollback tool and version switch tested; device protocol passed on three bridges and one hard disk, 100 unplugs each; images of 8 GiB and 1 TiB (sparse) pass | Eight weeks of fuzzing with no corruption defect opened; two macOS releases absorbed with no surprise reaching a user; no confirmed field report |
| (iii) Read-write without the warning | Stage (ii) exit; an outside tester has attacked it | None: read-write stays an explicit option, never a default |

What the numbers mean: zero failures in n independent trials bounds the failure rate below about 3/n at 95% confidence, for the tested distribution only. Clean round trips say nothing of a feature combination the generator never produced. B3 supports the small-workload gate [B3]. #130's first failure came after roughly 25,000 operations on one image [I130], so runs must be long and must fill volumes.

### 12. Narrower first steps

What people ask for, sources say: a mount "suddenly becomes read-only unexpectedly while copying a bunch of files into it" [I90]; a packager's tester "could copy new files but never write over existing ones" [I81]; a 2 TB external disk mounted at a directory named `Backup` [I17]; a vendor telling a user "Linux devices can't write to drives formatted in this way, so in order to backup to them you'll have to reformat them" [RO]. Two requests to apfs-fuse name no use [F80][F171]. The evidence is thin and points one way: putting files onto a Mac-formatted drive.

Every option needs the allocator, object-map inserts, B-tree inserts with splits, extent-reference records, directory hashing, counters and the checkpoint commit.

| Scope | User value | Extra machinery | Classes avoided | What remains |
|---|---|---|---|---|
| (a) Create-only | Copying onto the drive. `rsync` by default writes "a new copy of the file" and moves it into place [RS], so it needs rename of a file made in the same session | Attributes and times on new files | Clone breaking (#133); extent splitting; stale data after truncate (#130); over-allocation fix-ups (#136), provided no record of an existing file is rewritten and access times are never updated; rename case rules (#135) | Allocator, splits, counters, name collisions, error paths; a failed copy cannot be removed |
| (b) Add and delete | Also freeing space | B-tree deletes, reference-count decrements, freeing data, shared extents of macOS clones | Partial overwrite, rename-over | A wrong free is later overwritten by macOS: silent loss in another file |
| (c) Whole-file replace | Saving an edited document | (b) plus rename-over | Partial overwrite | (b) plus #135 |
| (d) Only what russet created | A fresh shuttle drive, which exFAT already serves | A formatter macOS accepts; the other project's made large containers that macOS "will probably reject" [I17], and [FT] is not yet clean | Unknown records left by macOS, until macOS first writes there | The shared space manager, if the container is Apple's |
| (e) Staged batch, verified, then one commit | As (a); deletes and renames of new files never reach the disk | Metadata staged in memory; data streamed into free space | Everything in (a), plus interleaved transactions and partial progress; a crash before the commit changes nothing | `fsync` cannot be honoured before the commit, and must say so |

Judgement on (d): its benefit is that a fresh volume holds nothing the user cannot copy again. That is guidance for stage (ii). The allow-list of section 13 gives the technical half and works on Apple-made volumes too.

### 13. Operational safeguards

- Refuse read-write on anything unknown or unsupported: feature flags, record kinds or fields off the allow-list, snapshots, encryption in transition, sealed or Fusion volumes, a non-empty reaper, a block-zero superblock older than the newest checkpoint, low free space. Judgement.
- Dry run: the same path with the device guard discarding writes, ending in a report of what would be added.
- Rollback. The descriptor ring held four checkpoints on our 40 to 100 MiB fixtures and has room for ten at 1.2 GiB [FL]; `plain-ci` reached only transaction 4 after being formatted, filled with 5,024 files and detached. A batch commit uses one slot and overwrites nothing the previous checkpoint references, so a tool can verify that checkpoint and invalidate the newer superblocks. Saving block zero and both rings to a file before the commit makes the restore exact. It works only until macOS next mounts the volume read-write.
- Backup advice before the first write. A snapshot is no substitute: stock macOS will not snapshot an external volume for a user [FX], and early stages refuse volumes that have one.
- A `modified_by` entry: a 32-byte identifier, a timestamp and the last transaction, in a history of eight [R1 pp. 60–61]. `fsck_apfs` prints the last one [FL], so damage is attributable. Unconfirmed: how macOS treats an identifier it does not know.
- A version switch: read-write only when the newest `modified_by` version is one we have run through the gates (macOS 27.2.1 writes `apfs_kext (3288.41.1)` [FL]). Anything newer mounts read-only until a release raises the limit.

## Recommendation

Verification stack, in priority order:

1. A model with a byte-for-byte read-back, in every test: the only oracle on Linux that sees wrong contents.
2. Our invariant checker with the device guard, before every commit, in tests and in the product.
3. `fsck_apfs -n -W` and a full manifest on macOS, on each supported release, with macOS writing in turn.
4. Crash states from the recording device.
5. Sequence fuzzing against the model, on clean and on damaged images.
6. The differential census against macOS.
7. apfsck, advisory.
8. Real devices, before stage (ii).
9. fstests, `fsx` and pjdfstest once the scope includes delete and overwrite.

Staging: (i) images only, (ii) devices behind a flag and an acknowledgement, (iii) no warning and never a default, with the gates of section 11.

First scope: (e) with (a). New files and directories on unencrypted volumes without snapshots, staged in a session and committed as one batch that is fully checked first, with a dry run and a saved ring for rollback. Encrypted volumes follow once the read-back of decrypted extents has run clean on macOS. Reasoning: it is the use people state. It takes seven of the eleven rows of note 04's table out of reach, six by not offering the operation (#130, #133, #134, #135, #136, #139) and one that was kernel code (#138). The full check becomes affordable, since it runs once per batch, and crash consistency reduces to one commit point.

Evidence: the options and exit status of `fsck_apfs`, the bugs that passed it, the ring sizes of our fixtures, the mount procedure, the published results of the testing methods, the record of other writers. Judgement: the invariant list, the feasibility of the pre-commit check on structures the reference does not describe, every gate number, the choice of scope, and the belief that the macOS round trip covers the checker's blind spot.

## Unconfirmed

- What macOS shows for each kind of damaged container, and whether any damage panics it.
- `fsck_apfs` on a locked volume with neither `-F` nor `-M`, the meaning of its exit values, and its speed on large volumes.
- Whether every space-manager structure can be written copy-on-write as macOS expects.
- Checkpoint ring sizes on large containers, and how many checkpoints a macOS mount consumes.
- macOS's reaction to a foreign `modified_by` identifier.
- fstests' scratch handling for a FUSE server with no `mkfs`, and USB passthrough to the VMs.

## Sources

All accessed 2026-11-24.

- [M1] `fsck_apfs(8)`, macOS 27.2.1 (26B131), page dated May 6, 2023; read locally.
- [M2] `diskutil(8)`, macOS 27.2.1, page dated 11 June 2024; read locally.
- [R1] Apple, *Apple File System Reference*, revision 2020-06-22. https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
- [FX] `fixtures/README.md`; [FZ] `fuzz/README.md`; notes 04 and 05 in `research/notes/`, this repository.
- [FL] `fixtures/out/*.fsck.txt`, and the container superblocks and checkpoint descriptor areas of `plain-ci`, `enc-new`, `gpt`, `compressed` and `multi`, read as bytes.
- [E1] The Eclectic Light Company, "How APFS mounts an external disk: 1 Basics", 2023-03-30. https://eclecticlight.co/2023/03/30/how-apfs-mounts-an-external-disk-1-basics/
- [E2] The Eclectic Light Company, "Last Week on My Mac: Giving a fsck", 2025-03-23. https://eclecticlight.co/2025/03/23/last-week-on-my-mac-giving-a-fsck/
- [E3] The Eclectic Light Company, "What to do when APFS has problems", 2025-10-07. https://eclecticlight.co/2025/10/07/what-to-do-when-apfs-has-problems/
- [E4] The Eclectic Light Company, "Getting more from Disk Utility's First Aid", 2023-04-04. https://eclecticlight.co/2023/04/04/getting-more-from-disk-utilitys-first-aid/
- [E5] The Eclectic Light Company, "How should you check an APFS backup store?", 2021-11-18. https://eclecticlight.co/2021/11/18/how-should-you-check-an-apfs-backup-store/
- [AC] Apple Support Communities, "What is File system check exit code is 8 when performing an FSCK?" (seen as a search result; the page was not opened). https://discussions.apple.com/thread/253751087
- [I17] https://github.com/linux-apfs/linux-apfs-rw/issues/17
- [I81] https://github.com/linux-apfs/linux-apfs-rw/issues/81
- [I90] https://github.com/linux-apfs/linux-apfs-rw/issues/90
- [I103] https://github.com/linux-apfs/linux-apfs-rw/issues/103
- [I130] https://github.com/linux-apfs/linux-apfs-rw/issues/130
- [I133] https://github.com/linux-apfs/linux-apfs-rw/issues/133
- [I136] https://github.com/linux-apfs/linux-apfs-rw/issues/136
- [I137] https://github.com/linux-apfs/linux-apfs-rw/issues/137
- [P24] https://github.com/linux-apfs/apfsprogs/issues/24
- [P25] https://github.com/linux-apfs/apfsprogs/issues/25
- [P26] https://github.com/linux-apfs/apfsprogs/issues/26
- [F80] https://github.com/sgan81/apfs-fuse/issues/80
- [F171] https://github.com/sgan81/apfs-fuse/issues/171
- [PM] `apfsck(8)`, Debian manual pages. https://manpages.debian.org/testing/apfsprogs/apfsck.8.en.html
- [FT] `fstool` 0.5.4 README (MIT), released 2026-11-12. https://docs.rs/crate/fstool/latest
- [ALICE] T. S. Pillai et al., "All File Systems Are Not Created Equal: On the Complexity of Crafting Crash-Consistent Applications", OSDI 2014. https://www.usenix.org/conference/osdi14/technical-sessions/presentation/pillai
- [B3] J. Mohan et al., "Finding Crash-Consistency Bugs with Bounded Black-Box Crash Testing", OSDI 2018. https://www.usenix.org/conference/osdi18/presentation/mohan
- [HYDRA] S. Kim et al., "Finding Semantic Bugs in File Systems with an Extensible Fuzzing Framework", SOSP 2019 (abstract seen through a search result), and the project README. https://github.com/sslab-gatech/hydra
- [JANUS] W. Xu et al., "Fuzzing File Systems via Two-Dimensional Input Space Exploration", IEEE S&P 2019 (abstract seen through a search result). https://scholarworks.unist.ac.kr/handle/201301/79779
- [CHIP] H. LeBlanc et al., "Chipmunk: Investigating Crash-Consistency in Persistent-Memory File Systems", EuroSys 2023 (abstract seen through a search result). https://par.nsf.gov/biblio/10469308
- [METIS] Y. Liu et al., "Metis: File System Model Checking via Versatile Input and State Exploration", FAST 2024. https://www.usenix.org/conference/fast24/presentation/liu-yifei
- [FISC] J. Yang et al., "Using Model Checking to Find Serious File System Errors", OSDI 2004 (seen through a search result). https://www.usenix.org/legacy/events/osdi04/tech/yang.html
- [EXPL] J. Yang, C. Sar and D. Engler, "eXplode: a Lightweight, General System for Finding Serious Storage System Errors", OSDI 2006 (seen through a search result). https://www.usenix.org/legacy/events/osdi06/tech/full_papers/yang_junfeng/yang_junfeng_html/index.html
- [SHARD] J. Bornholt et al., "Using Lightweight Formal Methods to Validate a Key-Value Storage Node in Amazon S3", SOSP 2021 (seen through a search result). https://www.cs.utexas.edu/~bornholt/papers/shardstore-sosp21.pdf
- [SIBYL] T. Ridge et al., "SibylFS: formal specification and oracle-based testing for POSIX and real-world file systems", SOSP 2015 (seen through a search result). https://www.cl.cam.ac.uk/~pes20/papers/topic.SibylFS_abstracts.html
- [ZHENG] M. Zheng et al., "Understanding the Robustness of SSDs under Power Fault", FAST 2013 (seen through a search result). https://www.usenix.org/conference/fast13/technical-sessions/presentation/zheng
- [KLW] Kernel documentation, "dm-log-writes". https://docs.kernel.org/admin-guide/device-mapper/log-writes.html
- [KFL] Kernel documentation, "dm-flakey". https://docs.kernel.org/admin-guide/device-mapper/dm-flakey.html
- [KWC] Kernel documentation, "Explicit volatile write back cache control". https://docs.kernel.org/block/writeback_cache_control.html
- [XF] fstests, `README.fuse`. https://raw.githubusercontent.com/kdave/xfstests/master/README.fuse
- [XG] fstests, `doc/group-names.txt`. https://raw.githubusercontent.com/kdave/xfstests/master/doc/group-names.txt
- [XE] Z. Lang, "Re: [PATCH 01/33] misc: adapt tests to handle the fuse ext[234] drivers", linux-ext4, 2025-11-07. https://lists.openwall.net/linux-ext4/2025/11/07/7
- [FSX] fstests, `ltp/fsx.c`, header and operation list. https://raw.githubusercontent.com/kdave/xfstests/master/ltp/fsx.c
- [PJD] pjdfstest README. https://github.com/pjd/pjdfstest
- [LTP] Linux Test Project, "Setting up tests". https://linux-test-project.readthedocs.io/en/latest/users/setup_tests.html
- [PT] Proptest book, "State machine testing". https://proptest-rs.github.io/proptest/proptest/state-machine.html
- [NT] NTFS-3G release history. https://github.com/tuxera/ntfs-3g/wiki/NTFS-3G-Release-History
- [BC] "Re: [GIT PULL] bcachefs changes for 6.17", LKML, 2025-08-10. https://lkml.indiana.edu/hypermail/linux/kernel/2508.1/01664.html
- [ZF] OpenZFS, `zpool-features(7)`. https://openzfs.github.io/openzfs-docs/man/master/7/zpool-features.7.html
- [RO] Roon Labs Community, "And... why can't I backup?", reply of 2020-12-21. https://community.roonlabs.com/t/and-why-cant-i-backup/132822/3
- [RS] `rsync(1)`, `--inplace`. https://download.samba.org/pub/rsync/rsync.1
