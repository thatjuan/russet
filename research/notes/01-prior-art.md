# Prior art

State of the APFS implementations that run on Linux, checked on 2026-11-23 against each project's code, commit log and issue tracker. Each section gives what the source shows, with numbered references, then what we conclude, marked "Conclusion". "Unconfirmed" marks anything not verified in a source that was opened.

Mainline Linux has no APFS driver. At v7.4-rc4 the tree has neither `fs/apfs` nor `drivers/staging/apfs` [47]. Of the open-source options, one is a kernel module (linux-apfs-rw) and the rest are userspace readers. No project both decrypts volumes and has a data path built for speed.

## Comparison matrix

| Project | Form | Read | Write | Software encryption | Hardware-bound volumes (T2, Apple silicon internal) | decmpfs codecs | Snapshots | Sealed volumes | Fusion | Case- and normalisation-insensitive lookup |
|---|---|---|---|---|---|---|---|---|---|---|
| linux-apfs-rw | Kernel module, out of tree | Yes | Experimental, off by default; no compressed, sealed or Fusion writes | None. Refuses volumes with the `ENC_ROLLED` or `PFK` flags, warns on others [2] | No | zlib, LZVN, LZFSE, LZBITMAP, in xattr and resource fork, read only [3][4] | Mount by name (`snap=`), create by ioctl; no list or delete call found [1][7] | Reads through the file-extent tree; no hash verification; read-only [2][7] | Read with `tier2=`; writes refused [1][2] | Both [6] |
| apfs-fuse | FUSE daemon, libfuse 2 or 3 | Yes | No | Password or personal recovery key; one volume key, no per-file key handling found [29][32] | No [29] | zlib, LZVN, LZFSE, LZBITMAP ("experimental") [33] | List with `apfsutil`, mount by xid [29] | Reads through the file-extent tree; no hash verification [31] | Read (`-f`) [29] | Both [29] |
| libfsapfs (`fsapfsmount`) | C library, FUSE or Dokan mount tool | Yes | No | Password or recovery password [36] | No [35] | zlib, LZVN, raw, LZFSE (type 12 fails, issue 94); no LZBITMAP [35][38] | Enumerated by the API; README lists snapshots as unsupported; no mount option [35][36] | No file-extent-tree code found; root lookup fails on a sealed volume (issue 95) [38] | No [35] | Case folding present [37] |
| go-apfs-v2 | Go library and CLI, FUSE mount of images | Yes | Builds and repacks images; no read-write mount [52] | Password or recovery password; per-file keys (project's claim) [52] | No: "reported as locked" [52] | zlib, LZVN, LZFSE, LZBITMAP [52] | List, create, revert on images [52] | No file-extent-tree read path found; sealing "out of scope" [52] | Unconfirmed | Yes (project's claim) [52] |
| go-apfs | Go library and CLI, no mount | Yes | No | None for APFS volumes [51] | No | LZFSE and LZBITMAP confirmed; others Unconfirmed [51] | Unconfirmed | Read, added 2026-11-17 [51] | Unconfirmed | Unconfirmed |
| dissect.apfs | Python library | Yes | No | Password [53] | No | zlib, LZVN, LZFSE, LZBITMAP [53] | List and open [53] | Read [53] | No ("TODO: Fusion tier2") [53] | Both [53] |
| The Sleuth Kit | C++ forensic library, no mount | Yes | No | Password; some recovery key types skipped as unsupported [54] | No: "hardware decryption is not yet supported" [54] | zlib, LZVN [54] | List, select by xid [54] | No file-extent-tree code found [54] | Warns "may not be fully supported" [54] | Unconfirmed |
| 7-Zip | Archive handler | List and extract | No | None [55] | No | zlib, LZVN, LZFSE in resource fork; LZBITMAP constant commented out [55] | Unconfirmed | Parses integrity metadata and checks SHA-256 digests of file data [55] | Unconfirmed | Not applicable |
| Paragon APFS SDK CE | C++ library and `apfsutil`, no mount | Yes | No; licence forbids adding it [49] | Password, needs OpenSSL [49] | No [49] | "compressed" files; codecs Unconfirmed [49] | Unconfirmed | Predates them (last commit 2019) [49] | Unconfirmed | Both [49] |
| Paragon APFS for Linux | Closed kernel module | Yes | Yes | Read-only [50] | No [50] | Read and write [50] | Read-only [50] | Not stated | No [50] | Unconfirmed |

Project health, from `git` on a clone and the GitHub API. The 24-month window starts 2024-11-23.

| Project | Licence | Last commit | Last tag or release | Commits in 24 months | Authors in 24 months | Open / all issues | Open PRs |
|---|---|---|---|---|---|---|---|
| linux-apfs-rw [8] | GPL-2.0-only; bundled lzfse BSD-3-Clause; libzbitmap GPL-2.0+ OR MIT | 2026-11-19 | v0.3.22, 2026-10-13 | 106 of 451 | 4 (one with 101) | 12 / 86 | 2 |
| apfsprogs [24] | GPL-2.0 | 2026-11-12 | v0.2.1, 2025-06-02 | 11 of 530 | 2 | 6 / 14 | 0 |
| apfs-fuse [29] | GPL-2.0-or-later | 2023-03-12 (`master`); 2024-04-15 (`wip`) | None | 0 | 0 | 98 / 178 | 35 |
| libfsapfs [35][39] | LGPL-3.0-or-later | 2026-11-20 | 20261030, marked experimental | 22 of 227; none from 2024-08 to 2025-11 | 3 (one with 20) | 9 / 85 | 1 |
| go-apfs-v2 [52] | MIT | 2026-11-22 | v0.18.0, 2026-10-07 | 374 (repository created 2025-10-29) | 5 (one with 327) | Unconfirmed | Unconfirmed |
| go-apfs [51] | Apache-2.0 | 2026-11-17 | v1.0.32, 2026-11-17 | 79 of 175 | 7 | Unconfirmed | Unconfirmed |
| dissect.apfs [53] | AGPL-3.0 | 2026-06-18 | 1.1, 2025-12-04 | 8 of 8 | 4 | Unconfirmed | Unconfirmed |
| The Sleuth Kit [54] | Unconfirmed | APFS file last touched 2026-03-30 | 4.15.0, 2026-04-15 | Unconfirmed | Unconfirmed | Unconfirmed | Unconfirmed |
| 7-Zip [55] | Unconfirmed | 2026-11-07 | 26.06, 2026-11-07 | Unconfirmed | Unconfirmed | Unconfirmed | Unconfirmed |
| Paragon APFS SDK CE [49] | Custom, BSD-style with a no-write clause | 2019-07-16 | None | 0 | 0 | Unconfirmed | Unconfirmed |

Distro packaging, from Repology [61]. "Not listed" means Repology shows no package.

| Project | Debian | Ubuntu | Fedora | Arch / AUR | NixOS | Other |
|---|---|---|---|---|---|---|
| linux-apfs-rw | `linux-apfs-rw` (binary `apfs-dkms`, per an issue title [8]): 0.3.0 in 12, 0.3.13 in 13, 0.3.22 in 14 and unstable | 0.3.2 in 22.04 and 24.04, 0.3.18 in 26.04, 0.3.21 in 26.10 | Not listed | `linux-apfs-rw-dkms` 0.3.22; AUR `linux-apfs-rw-dkms-git` | `linuxPackages.apfs` 0.3.20 in 26.05, 0.3.22 in unstable | Gentoo 0.3.13; Alpine edge 0.3.8 |
| apfsprogs | 0.2.0 in 13, 0.2.1 in 14 and unstable | 0.2.1 in 26.04 | Not listed | `apfsprogs` 0.2.1; AUR `apfsprogs-git` | 0.2.1 | openSUSE Tumbleweed 0.2.1 |
| apfs-fuse | Not listed | Not listed | `apfs-fuse` in 39 to 45 and EPEL 10 | AUR `apfs-fuse-git` r101.66b86bd | `apfs-fuse` 0-unstable-2023-03-12 | Alpine edge 0_git20230312 |
| libfsapfs | 20240429 in 13, 14 and unstable | 20201107 in 24.04, 20240429 in 26.04 | Not listed | Not listed | Not listed | openSUSE Tumbleweed 20261030 |

The kernel module also ships inside the t2linux kernel patch set, which tracked it to "v0.3.22-8" on 2026-11-20, and The Register reported in March 2026 that KDE Linux was adding it, at 0.3.18 [62].

## linux-apfs-rw

Source shows. Mounts are read-only unless `readwrite` is given or the module is built with `CONFIG_APFS_RW_ALWAYS` [1]. The README says: "Encryption is not yet implemented even in read-only mode" and "Writes to fusion drives will likely never be supported" [1]. `apfs_check_vol_features()` returns `-EINVAL` for `APFS_INCOMPAT_ENC_ROLLED` ("encrypted volumes are not supported"), `APFS_INCOMPAT_PFK` and `APFS_INCOMPAT_SECONDARY_FSROOT`, and for any other encrypted volume only warns "volume is encrypted, may not be read correctly" [2]. A volume that was once encrypted and later decrypted keeps the `ENC_ROLLED` flag and is refused (issue 112) [19]. Sealed volumes mount read-only; lookups go through the file-extent tree and hashed catalog nodes, and the driver contains no SHA-256 or integrity-metadata verification [2][7]. LZBITMAP decoding comes from the author's own `libzbitmap` [4][60]. Clones use `remap_file_range`, snapshots are created through an ioctl driven by `apfs-snap`, and sparse files, hard links and xattrs are implemented [7][24]. Resource forks are not exposed as such (issue 53, open) [23]. Volumes flagged as having dataless snapshots mount read-only; the author has no sample of one (issue 86, open) [18].

The README claims "all kernel versions since 4.12", with testing "focused on 5.18 and above"; the tree has version guards up to 7.4, added on 2026-11-18 [1][8]. Data I/O goes through buffer heads and `mpage_read_folio()`; one read-write semaphore per container covers every operation ("For now, a single semaphore for every operation") [5]. Writes are tested on 4 KiB pages only: the mount warns otherwise, and appending to a file hangs on 16 KiB-page kernels such as Asahi's (issue 139, open) [14][16].

Known data-integrity reports, all from October and November 2026:

- Issue 136, fixed by commit 949677e: "When Linux updates that file's inode for any reason, even just the access time when reading it, the driver rewrites the dstream's `alloced_size` as the size rounded up to blocks. After that, `fsck_apfs` finds the volume corrupt." The maintainer replied: "I guess nobody is using the driver for writing all that much, or else this would have been noticed before." [10]
- Issue 133, fixed by commit 6cf6de8: a `cp` clone made on Linux "stays tied to the original. When macOS later writes to the original, the copy changes too." Clones made by older versions keep the shared data stream [11].
- Issue 137, fixed by commit 4986b63: "The driver never sends a flush or FUA write." [13]
- Issue 130, open: after a random write test "12 files have wrong contents" while `fsck_apfs` reports no errors. The reporter later attributed part of this to ENOSPC and reduced one case to stale bytes after truncate and extend [12].
- Issue 135, open: a rename over a file found under a different case stores the wrong spelling [15].
- On the mailing list in March 2025 the author wrote: "I recently fixed a terrible corruption bug for all shared containers above 1.32 TiB in size." [42]

Performance evidence is thin. The README says of `cknodes`: "Right now this has a severe performance cost" [1]. Lookup on normalisation-sensitive volumes scans the directory: "we just check every single file in the directory for no reason" [6]. Compressed reads pre-read the whole stream because the author is "not confident I can get that right" with readahead [4]. Issue 46 reported `sync` taking 51.9 s against 3.4 s on exFAT for 98.9 MB; the maintainer could not reproduce it and wrote: "Slower than exfat for sure, but that's expected because I haven't done any profiling for kernel versions other than 5.3." [17] No benchmark of the driver was found.

On write safety the maintainer wrote in October 2024: "For filesystems with very simple features (case-sensitive, no snapshots, etc), the driver has been tested to death, and I don't expect normal users to suffer corruption", and that risk grows "the farther your filesystem is from the ones I usually test on" [21].

Trajectory. One maintainer, Ernesto A. Fernández, wrote 101 of the 106 commits in the window; cadence runs from zero to nineteen commits a month, with a tagged release every two to three months, and much of the work is kernel-compatibility fixes [8]. He answers bug reports within days: issue 137 was filed on 2026-11-08 and fixed on 2026-11-10 [13]. Three outside patches were merged in October 2026 and two pull requests are open, one of them a sealed-volume fix [8][22]. He has said he does not plan to submit the driver upstream (see "Upstreaming") [9]. On encryption he wrote in March 2025, "Right now we don't support any form of encryption. It's the biggest missing feature I believe", and on 2026-11-18, "I expect a lot of issues with encryption, but I think I may get to work on it soon." [42][27]

Conclusion. This is the only maintained open-source code that mounts APFS in the Linux kernel and the only one that writes. Its read path covers every decmpfs codec, sealed volumes and Fusion. Its write path still loses data in cross-platform use, and its buffer-head I/O and single lock limit parallelism.

## apfsprogs

Source shows. Four tools: `mkapfs`, `apfsck`, `apfs-snap` and `apfs-label` [24]. `apfsck` reports and never repairs [25]. It decrypts the container keybag to check its structure but leaves the volume keybag as "TODO: actually check the volume keybag", and it parses sealed-volume integrity metadata [26]. On containers written by macOS 27 it stops early in three cases: an encrypted volume present ("Keybag entry: is too big", issue 25), an LZVN resource-fork file (issue 26), and until commit b9c4cb4 any container of 8 GiB or more (issue 24) [27]. The kernel driver's regression suite is `apfsck` plus `apfstests`, a fork of xfstests last pushed in 2021 [28].

Conclusion. `apfsck` is the strictest independent checker available, stricter than Apple's by its author's account [45], but it needs repair before it can gate tests on current macOS images that contain encrypted volumes or compressed files.

## apfs-fuse

Source shows. A read-only C++ FUSE driver with the features in the matrix [29]. Keys are derived with PBKDF2-HMAC-SHA256 and RFC 3394 unwrap; file blocks are decrypted with the volume key and the extent's crypto id as tweak [31][32]. The AES is the project's own C++; commit 1f041d7 is titled "Fixed LTO problems (#164), at the expense of encryption speed" [33]. The daemon runs `fuse_session_loop()`, the single-threaded libfuse loop, on both the FUSE 2 and FUSE 3 paths [30]. The README still lists LZFSE as unsupported, but commits of January 2023 added LZBITMAP and "remaining compression algorithms" [29][33].

Known problems. Issue 193 (open): "apfs-fuse sits at 100% CPU and doesn't respond" inside zlib inflate [34]. PR 227 (open): a zero crypto id plus block index makes the driver decrypt plaintext extents on a volume part-way through encryption, which "can result in corrupted file contents" [34]. Issue 221 (open): on macOS 26.5.2 FileVault the Data volume cannot be unlocked because `DecodeVEK` ignores new fields, and on a physical M1 the "container key bag did not decrypt under any convention I tried" [34].

Trajectory. No commit on `master` since 2023-03-12, no release ever, 35 open pull requests, and an open issue titled "Abandoned?" that the maintainer has not answered [34]. Of the forks pushed in 2026, one (Dandi007) is 47 commits ahead with reader error-handling fixes and tests; the others checked are zero to three commits ahead [63].

Conclusion. apfs-fuse is the reference for how software unlock works, and its GPL-2.0-or-later code can be reused in a GPL-2.0 project. It is unmaintained, serialises every request, and by one report does not unlock current FileVault volumes.

## libfsapfs

Source shows. A read-only forensic library with `fsapfsinfo` and `fsapfsmount`; status "experimental" [35]. `fsapfsmount` calls `fuse_loop()`, the single-threaded loop [36]. The ChangeLog TODO still lists checksum validation of B-tree nodes, key bags and the object map [37]. Open issues: the root directory of a sealed volume is "not found" (95), a volume with a multi-level snapshot metadata tree cannot be opened (93), LZFSE in a resource fork fails (94) [38]. The repository went from August 2024 to November 2025 without a commit and has since had 22, including LZFSE support (2026-08-02) and a contributed parser for the extended key-encryption-key metadata that recent macOS writes (2026-09-13) [39]. It has unit tests for most structures and five OSS-Fuzz targets [35].

Conclusion. libfsapfs is maintained by one person for forensic use. Its LGPL-3.0-or-later licence rules out copying code into a GPL-2.0-only kernel module (our reading of the licences, not a statement by either project). Its format documentation (`documentation/Apple File System (APFS).asciidoc`) is the reusable part.

## Upstreaming

Source shows. On 2025-02-27 Ethan Carter Edwards proposed upstreaming linux-apfs-rw [40]. Theodore Ts'o replied: "I don't see the use of bufferheads as a fundamental barrier to the mainline kernel; certainly not for staging", and advised removing the out-of-tree compatibility code first [41]. Edwards posted "[RFC PATCH 0/8] staging: apfs: init APFS module" on 2025-03-14 and v2 on 2025-03-19, adding 27,056 lines under `drivers/staging/apfs` [44][45]. Reviewers said:

- Greg Kroah-Hartman: "I don't mind adding this to staging", but "I'll wait for an ACK from the filesystem developers" [44].
- Christian Brauner: "Sorry, I don't want new filesystems going through the generic staging tree." Kroah-Hartman then dropped the series: "I'll not worry about this patch series at all" [44].
- Dan Carpenter: "I don't think this filesystem should be merged. The real upstream is out of tree." [45]
- Jan Kara, May 2025: "so far I didn't hear a reason why FUSE driver wouldn't cover 99% of the usecases", and "the bar (in terms of usecases) to get the new filesystem driver merged is relatively high" [45].
- Fernández: "The real obstacle is that I have no idea how to convince people that this is a good idea", and "Personally, I just don't mind maintaining the driver out of tree." [45]

The thread ends on 2025-05-21. A lore.kernel.org search for subject "apfs" from 2025-06-01 returns 22 messages, none about an APFS driver [46]. In the driver's issue 68 Fernández later wrote: "upstream is no longer interested in picking up new filesystems without a good reason, so I don't plan to ever submit it myself" [9]. The May 2026 LSFMM session on merge policy quoted Brauner that "the bar should be quite high"; APFS was not discussed [48].

Conclusion. No APFS driver is heading upstream. A new kernel driver should be planned as permanently out of tree, which means carrying per-release compatibility work: the existing driver needed build fixes for most releases from 6.14 to 7.4 in the window [8].

## Paragon

Source shows. The SDK Community Edition was published in 2019 and last changed on 2019-07-16; it is a read-only library with a test utility, reads encrypted volumes when built with OpenSSL, and states "No support for hardware-encrypted APFS volumes" [49]. Its licence permits modification only if it does "not implement and/or enable APFS write functionality" [49]. The commercial "APFS for Linux" is a closed kernel module: kernels "2.6.36 up to 7.0.x", "macOS versions 10.13 High Sierra to 15 Sequoia", read-write, "Read-only access to APFS encrypted volumes", "No support for Fusion Drive and T2 Security Chip encryption", and "only x86 and x86-64 architectures" [50]. Version number and price are not on the page.

Conclusion. Neither is a base. The commercial product is the only driver that claims compressed writes, and the only kernel driver that claims encrypted reads. No other commercial Linux APFS driver was found; that none exists is Unconfirmed.

## Other readers

- go-apfs-v2 (Go, MIT, begun October 2025, one main author) is the broadest newcomer. It is a toolkit for disk images: a read-only go-fuse mount, FileVault unlock including per-file-key volumes, all four codecs, and a writer that builds new images checked against `fsck_apfs` and `apfsck` [52]. Its status file says of hardware-wrapped keybags: "cannot be unlocked and are reported as locked"; and "Writing an encrypted volume is not supported and is not planned" [52]. Whether it opens block devices is Unconfirmed.
- go-apfs (Go, Apache-2.0) is a parser and extraction CLI for firmware images. Sealed-volume reading and LZBITMAP landed on 2026-11-17. It defines keybag structures but has no APFS volume unlock [51].
- dissect.apfs (Python, AGPL-3.0, first commit October 2025) covers password unlock, snapshots, sealed volumes and all four codecs in under 5,000 lines of Python, tests included [53].
- The Sleuth Kit and 7-Zip are maintained but narrow, as the matrix shows [54][55]. drat (C, GPL-3.0) is a recovery tool with no commit since 2024-01-07 [56].
- winapfs (Windows, GPL-2.0, first release November 2026) runs linux-apfs-rw, with portability patches, in user mode behind a kernel-API shim (`src/kshim`) on WinFsp, and bundles apfs-fuse's library, which is where its encrypted-volume reading appears to come from [57].
- Rust crates published in 2026 include `apfs` 0.4.1 (README: "Encrypted volumes not supported"; packaged as `rust-apfs` 0.2.4 in Debian unstable and Fedora), `apfs-core`, `hadris-apfs`, `ferrosys` and `fs-apfs`, whose description claims FileVault reading. They were read at README level only; their capabilities are Unconfirmed [58][61].
- Asahi Linux has no APFS driver. `asahi-bless` carries a small hand-written parser for the container superblock, object map and volume superblocks [59]. In the 2025 thread Nick Chan and Sven Peter named two uses for a kernel driver: reading the xART volume for Secure Enclave support, and loopback storage on iOS-class devices [45].

## What nobody does

1. Decrypt and perform. Every implementation that unlocks a volume is a userspace reader: apfs-fuse and `fsapfsmount` serve requests on one thread [30][36], dissect.apfs is Python, and go-apfs-v2's mount is unmeasured. The kernel module has no decryption [2]. No benchmark of any of them was found.
2. Unlock hardware-bound volumes. Every project lists T2 and Apple-silicon internal volumes as unsupported [29][35][49][50][52][54]. One report says the container keybag on a physical M1 does not decrypt with the container UUID at all [34]. Ts'o's reading in 2025 was that Linux "would need to talk to the secure enclave" [43].
3. Unlock current FileVault layouts reliably. By one report apfs-fuse fails on macOS 26 Data volumes [34]; libfsapfs gained the newer key-encryption-key metadata in September 2026 [39]; `apfsck` cannot parse the macOS 27 keybag [27].
4. Write to an encrypted volume. No open-source Linux code does, and Paragon's product is read-only there [50].
5. Verify a sealed volume while serving it. The kernel module and apfs-fuse read sealed volumes without checking hashes [2][31]; libfsapfs cannot read them [38]; only 7-Zip checks file digests, during extraction [55].
6. Combine LZBITMAP with unlock in maintained code. LZBITMAP alone is covered by linux-apfs-rw, go-apfs, dissect.apfs and go-apfs-v2 [4][51][52][53]. Of the mounting tools that also unlock, apfs-fuse is unmaintained and go-apfs-v2 is a year old.
7. Write compressed files, write to Fusion drives, or repair a volume. The driver's author has ruled out the first two [1][27], and `apfsck` only reports [25].
8. Write safely on 16 KiB pages [14].
9. List or delete snapshots from the kernel driver; it mounts and creates them [7].
10. Use iomap and folios throughout, or lock more finely than one semaphore per container [5][9].
11. Test against macOS in CI. The cross-platform bugs of 2026 were found by outside reporters running randomised tests on both systems [10][11][12].

## Most credible base to extend

All of this section is conclusion.

For a kernel driver, linux-apfs-rw is the only credible base. It is GPL-2.0-only with correctly licensed bundled code [20], claims kernels from 4.12 and is kept building up to 7.4 [1][8], is packaged by Debian, Ubuntu, Arch and NixOS [61], already reads every codec, sealed volumes and Fusion, and has a maintainer who reviews outside patches and fixes reports within days [8][13]. A competing in-kernel reader would need years to reach the same coverage of undocumented record types.

What extending it costs:

- Encryption is absent from top to bottom: keybag parsing, key unwrap, a way to pass a key or passphrase at mount, and decryption in both the metadata and file-data read paths. Data reads use `mpage` with buffer heads, which has no hook for per-block decryption, so the encryption work overlaps with the iomap and folio conversion the author has not started ("At the very least I would need to get rid of buffer heads first, and I haven't even looked into that") [5][9].
- Parallel reads need the container-wide semaphore split [5]. The author names locking and ENOSPC handling as known weaknesses [9].
- Write support needs a cross-platform test rig before it can be trusted; the 2026 reports came from two outside testers [10][11][12][13].
- Test coverage is external: no tests in the repository, an xfstests fork from 2021, and an `apfsck` that fails on current encrypted or compressed images [27][28].
- The code is consistent kernel C, about 24,900 lines at the top level including Unicode tables. A `grep` of the clone finds 72 `TODO` comments and version guards for nearly every release from 6.3 to 7.4.
- There is one maintainer. Changes of this size mean either his agreement or a long-lived fork, and upstream Linux is closed to the result for now [9][45].

For crypto, licences decide what can be copied. apfs-fuse's key management is GPL-2.0-or-later and can be ported into the kernel module; go-apfs-v2 is MIT and can also be reused, including its per-file-key logic; libfsapfs (LGPL-3.0-or-later), dissect.apfs (AGPL-3.0) and go-apfs (Apache-2.0) can be read as references only [29][35][51][52][53].

For a userspace mount there is no strong base. apfs-fuse would need its threading, caching and crypto replaced, and its maintainer is gone. libfsapfs is built for forensic correctness and misses sealed volumes, LZBITMAP and Fusion. go-apfs-v2 has the widest feature list but is young and single-author. winapfs shows a third route: the kernel driver's core compiled against a shim in user mode, which would let one codebase serve a FUSE front end and a kernel module [57]. Jan Kara's position that FUSE covers the use cases, and his note that work is "in progress to heavily reduce" FUSE overhead, point at userspace as the route upstream maintainers prefer [45].

## Not confirmed

- Any performance figure for any implementation.
- Whether hardware-bound keybags are unreadable in principle or only undocumented; the evidence is one issue comment [34].
- Paragon's version, price and behaviour on macOS 26 and 27.
- Whether the 2025 LSFMM summit discussed APFS.
- Licences of The Sleuth Kit's APFS code and of 7-Zip, and capabilities of the 2026 Rust crates beyond their READMEs.
- The highest macOS version linux-apfs-rw copes with: reporters used 27.0.1 and 27.2 images, but no compatibility statement exists [10][12].

## Sources

All accessed 2026-11-23. Repository files were read from clones at the commits named.

1. linux-apfs-rw `README.rst` at 6cf6de8: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/README.rst (accessed 2026-11-23)
2. linux-apfs-rw `super.c`, feature checks, lines 1440–1575: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/super.c#L1440-L1575 (accessed 2026-11-23)
3. linux-apfs-rw `apfs_raw.h`, feature masks (lines 1128–1149) and compression types (lines 1448–1466): https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/apfs_raw.h#L1128-L1149 (accessed 2026-11-23)
4. linux-apfs-rw `compress.c` (codec dispatch lines 239–311, pre-read comment lines 346–356): https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/compress.c (accessed 2026-11-23)
5. linux-apfs-rw `inode.c` lines 34–58 (`mpage` reads) and `apfs.h` lines 333–334 (container semaphore): https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/inode.c#L34-L58 and https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/apfs.h#L333-L334 (accessed 2026-11-23)
6. linux-apfs-rw `dir.c` lines 104–140: https://github.com/linux-apfs/linux-apfs-rw/blob/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c/dir.c#L104-L140 (accessed 2026-11-23)
7. linux-apfs-rw `file.c` (clone operations, lines 173–190), `snapshot.c` (ioctl, lines 484–490; snapshot mount, line 641), `extents.c` (sealed extents, lines 48–73), `btree.c` (line 43): https://github.com/linux-apfs/linux-apfs-rw/tree/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c (accessed 2026-11-23)
8. linux-apfs-rw commit log, tags, issue list and API counts: https://github.com/linux-apfs/linux-apfs-rw/commits/master/ , https://github.com/linux-apfs/linux-apfs-rw/tags , https://github.com/linux-apfs/linux-apfs-rw/issues?q=is%3Aissue ; binary package name from issue 110: https://github.com/linux-apfs/linux-apfs-rw/issues/110 (accessed 2026-11-23)
9. linux-apfs-rw issue 68, "Any plans for upstream?": https://github.com/linux-apfs/linux-apfs-rw/issues/68 (accessed 2026-11-23)
10. linux-apfs-rw issue 136: https://github.com/linux-apfs/linux-apfs-rw/issues/136 ; fix: https://github.com/linux-apfs/linux-apfs-rw/commit/949677e (accessed 2026-11-23)
11. linux-apfs-rw issue 133: https://github.com/linux-apfs/linux-apfs-rw/issues/133 ; fix: https://github.com/linux-apfs/linux-apfs-rw/commit/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c (accessed 2026-11-23)
12. linux-apfs-rw issue 130: https://github.com/linux-apfs/linux-apfs-rw/issues/130 (accessed 2026-11-23)
13. linux-apfs-rw issue 137: https://github.com/linux-apfs/linux-apfs-rw/issues/137 ; fix: https://github.com/linux-apfs/linux-apfs-rw/commit/4986b63 (accessed 2026-11-23)
14. linux-apfs-rw issue 139: https://github.com/linux-apfs/linux-apfs-rw/issues/139 (accessed 2026-11-23)
15. linux-apfs-rw issue 135: https://github.com/linux-apfs/linux-apfs-rw/issues/135 (accessed 2026-11-23)
16. linux-apfs-rw issue 126, "Support for 16k page size": https://github.com/linux-apfs/linux-apfs-rw/issues/126 ; page-size warning in `super.c` lines 1264–1266 (accessed 2026-11-23)
17. linux-apfs-rw issues 46 and 44: https://github.com/linux-apfs/linux-apfs-rw/issues/46 , https://github.com/linux-apfs/linux-apfs-rw/issues/44 (accessed 2026-11-23)
18. linux-apfs-rw issue 86 (dataless snapshots): https://github.com/linux-apfs/linux-apfs-rw/issues/86 (accessed 2026-11-23)
19. linux-apfs-rw issue 112: https://github.com/linux-apfs/linux-apfs-rw/issues/112 (accessed 2026-11-23)
20. linux-apfs-rw issue 117 (licence of bundled lzfse) and SPDX headers of `super.c`, `lzfse/lzfse.h`, `libzbitmap.c`: https://github.com/linux-apfs/linux-apfs-rw/issues/117 (accessed 2026-11-23)
21. linux-apfs-rw issue 81, "Is RO-by-default still necessary?": https://github.com/linux-apfs/linux-apfs-rw/issues/81 (accessed 2026-11-23)
22. linux-apfs-rw PR 140: https://github.com/linux-apfs/linux-apfs-rw/pull/140 (accessed 2026-11-23)
23. linux-apfs-rw issues 53, 90, 105: https://github.com/linux-apfs/linux-apfs-rw/issues/53 , https://github.com/linux-apfs/linux-apfs-rw/issues/90 , https://github.com/linux-apfs/linux-apfs-rw/issues/105 (accessed 2026-11-23)
24. apfsprogs `README`, commit log and tags at b9c4cb4: https://github.com/linux-apfs/apfsprogs/blob/b9c4cb404f88ffab6c4f260bbab29a8fb4784907/README , https://github.com/linux-apfs/apfsprogs/commits/master/ (accessed 2026-11-23)
25. apfsprogs `apfsck/apfsck.8`: https://github.com/linux-apfs/apfsprogs/blob/b9c4cb404f88ffab6c4f260bbab29a8fb4784907/apfsck/apfsck.8 (accessed 2026-11-23)
26. apfsprogs `apfsck/crypto.c` and `apfsck/super.c` (integrity metadata, lines 768–821): https://github.com/linux-apfs/apfsprogs/blob/b9c4cb404f88ffab6c4f260bbab29a8fb4784907/apfsck/crypto.c , https://github.com/linux-apfs/apfsprogs/blob/b9c4cb404f88ffab6c4f260bbab29a8fb4784907/apfsck/super.c#L768-L821 (accessed 2026-11-23)
27. apfsprogs issues 24, 25, 26: https://github.com/linux-apfs/apfsprogs/issues/24 , https://github.com/linux-apfs/apfsprogs/issues/25 , https://github.com/linux-apfs/apfsprogs/issues/26 (accessed 2026-11-23)
28. linux-apfs organisation repositories, including `apfstests`: https://github.com/orgs/linux-apfs/repositories , https://github.com/linux-apfs/apfstests (accessed 2026-11-23)
29. apfs-fuse `README.md`, licence header and branch list at 66b86bd: https://github.com/sgan81/apfs-fuse/blob/66b86bd525e8cb90f9012543be89b1f092b75cf3/README.md , https://github.com/sgan81/apfs-fuse/branches (accessed 2026-11-23)
30. apfs-fuse `apfsfuse/ApfsFuse.cpp` lines 905–945: https://github.com/sgan81/apfs-fuse/blob/66b86bd525e8cb90f9012543be89b1f092b75cf3/apfsfuse/ApfsFuse.cpp#L905-L945 (accessed 2026-11-23)
31. apfs-fuse `ApfsLib/ApfsDir.cpp` lines 491–577 and `ApfsLib/ApfsVolume.cpp` lines 346–363: https://github.com/sgan81/apfs-fuse/blob/66b86bd525e8cb90f9012543be89b1f092b75cf3/ApfsLib/ApfsDir.cpp#L491-L577 (accessed 2026-11-23)
32. apfs-fuse `ApfsLib/KeyMgmt.cpp`: https://github.com/sgan81/apfs-fuse/blob/66b86bd525e8cb90f9012543be89b1f092b75cf3/ApfsLib/KeyMgmt.cpp (accessed 2026-11-23)
33. apfs-fuse commits 1f041d7, d24adbe, 1d3a6bc and `ApfsLib/Decmpfs.cpp`: https://github.com/sgan81/apfs-fuse/commit/1f041d7af5df5423832e54e9f358fd9234773fcc , https://github.com/sgan81/apfs-fuse/commit/d24adbe , https://github.com/sgan81/apfs-fuse/commit/1d3a6bc (accessed 2026-11-23)
34. apfs-fuse issues 193, 200, 217, 221 and PR 227: https://github.com/sgan81/apfs-fuse/issues/193 , https://github.com/sgan81/apfs-fuse/issues/200 , https://github.com/sgan81/apfs-fuse/issues/217 , https://github.com/sgan81/apfs-fuse/issues/221 , https://github.com/sgan81/apfs-fuse/pull/227 (accessed 2026-11-23)
35. libfsapfs `README`, `tests/` and `ossfuzz/` at 4456366: https://github.com/libyal/libfsapfs/blob/4456366ccaf586a7ff54c8cbf6a42f38a9ac8f4b/README (accessed 2026-11-23)
36. libfsapfs `manuals/fsapfsmount.1` and `fsapfstools/fsapfsmount.c` line 556: https://github.com/libyal/libfsapfs/blob/4456366ccaf586a7ff54c8cbf6a42f38a9ac8f4b/fsapfstools/fsapfsmount.c#L556 (accessed 2026-11-23)
37. libfsapfs `ChangeLog` and `libfsapfs/libfsapfs_file_system_btree.c`: https://github.com/libyal/libfsapfs/blob/4456366ccaf586a7ff54c8cbf6a42f38a9ac8f4b/ChangeLog (accessed 2026-11-23)
38. libfsapfs issues 73, 93, 94, 95: https://github.com/libyal/libfsapfs/issues/73 , https://github.com/libyal/libfsapfs/issues/93 , https://github.com/libyal/libfsapfs/issues/94 , https://github.com/libyal/libfsapfs/issues/95 (accessed 2026-11-23)
39. libfsapfs commit log, commits 9c0b6b9 and 8fa38da, releases: https://github.com/libyal/libfsapfs/commits/main/ , https://github.com/libyal/libfsapfs/commit/8fa38da41ac847ad84b428b2dca56bb257040f28 , https://github.com/libyal/libfsapfs/releases (accessed 2026-11-23)
40. E. C. Edwards, "[RFC] apfs: thoughts on upstreaming an out-of-tree module", 2025-02-27: https://lkml.iu.edu/hypermail/linux/kernel/2502.3/09458.html (accessed 2026-11-23)
41. T. Ts'o, reply of 2025-02-28: https://lkml.iu.edu/hypermail/linux/kernel/2502.3/10381.html (accessed 2026-11-23)
42. E. A. Fernández, reply of 2025-03-07: https://lore.kernel.org/all/20250307165054.GA9774@eaf/ (accessed 2026-11-23)
43. T. Ts'o, reply of 2025-03-06 on T2 and Secure Enclave: https://lore.kernel.org/all/20250306180427.GB279274@mit.edu/ (accessed 2026-11-23)
44. "[RFC PATCH 0/8] staging: apfs: init APFS module" thread, read on Patchew: https://patchew.org/linux/20250314-apfs-v1-0-ddfaa6836b5c@ethancedwards.com/ ; lore root: https://lore.kernel.org/all/20250314-apfs-v1-0-ddfaa6836b5c@ethancedwards.com/ (accessed 2026-11-23)
45. "[RFC PATCH v2 0/8] staging: apfs: init APFS filesystem support" thread, read on Patchew: https://patchew.org/linux/20250319-apfs-v2-0-475de2e25782@ethancedwards.com/ ; lore root: https://lore.kernel.org/all/20250319-apfs-v2-0-475de2e25782@ethancedwards.com/ (accessed 2026-11-23)
46. lore.kernel.org searches: https://lore.kernel.org/all/?q=s%3Aapfs+d%3A20250601.. and https://lore.kernel.org/all/?q=s%3Aapfs+d%3A20250101..20250601 (accessed 2026-11-23)
47. torvalds/linux `fs/` listing and `Makefile` (7.4-rc4): https://github.com/torvalds/linux/tree/master/fs , https://github.com/torvalds/linux/blob/master/Makefile (accessed 2026-11-23)
48. J. Edge, "Policies for merging new filesystems", LWN, 2026-05-28: https://lwn.net/Articles/1074557/ (accessed 2026-11-23)
49. Paragon APFS SDK Community Edition `README.md` and `LICENSE.txt`: https://github.com/Paragon-Software-Group/paragon_apfs_sdk_ce (accessed 2026-11-23)
50. Paragon, "APFS for Linux" product page: https://www.paragon-software.com/us/home/apfs-linux/ (accessed 2026-11-23)
51. go-apfs `README.md`, `go.mod`, commit 19d39e6: https://github.com/blacktop/go-apfs , https://github.com/blacktop/go-apfs/commit/19d39e62ed62f3fefd6c00811c9358eadab30dfc (accessed 2026-11-23)
52. go-apfs-v2 `README.md` and `TOOLS_STATUS.md` at 0a757fa: https://github.com/deploymenttheory/go-apfs-v2/blob/0a757facf4c69dae114e788ab22709e90e21f190/TOOLS_STATUS.md (accessed 2026-11-23)
53. dissect.apfs `dissect/apfs/objects/keybag.py`, `stream.py`, `apfs.py`, `objects/fs.py`, `LICENSE`: https://github.com/fox-it/dissect.apfs (accessed 2026-11-23)
54. The Sleuth Kit `tsk/fs/apfs.cpp`, `tsk/fs/apfs_compat.cpp`, `tsk/fs/decmpfs.c`, release 4.15.0: https://github.com/sleuthkit/sleuthkit/blob/develop-4.1x/tsk/fs/apfs.cpp , https://github.com/sleuthkit/sleuthkit/releases (accessed 2026-11-23)
55. 7-Zip `CPP/7zip/Archive/ApfsHandler.cpp` and `HfsHandler.cpp`, release 26.06: https://github.com/ip7z/7zip/blob/main/CPP/7zip/Archive/ApfsHandler.cpp (accessed 2026-11-23)
56. drat `README.md` and commit log: https://github.com/jivanpal/drat (accessed 2026-11-23)
57. winapfs `README.md` and `THIRD_PARTY_NOTICES.md`: https://github.com/christofilojohn/winapfs (accessed 2026-11-23)
58. crates.io search for "apfs"; READMEs of https://github.com/Dil4rd/dpp (directory `apfs`), https://github.com/danifunker/rusty-backup , https://github.com/hxyulin/hadris , https://github.com/gregordinary/ferrosys : https://crates.io/api/v1/crates?q=apfs (accessed 2026-11-23)
59. asahi-bless `src/lib.rs`: https://github.com/AsahiLinux/asahi-nvram/tree/master/asahi-bless (accessed 2026-11-23)
60. libzbitmap: https://github.com/eafer/libzbitmap (accessed 2026-11-23)
61. Repology: https://repology.org/project/linux-apfs-rw/versions , https://repology.org/project/apfsprogs/versions , https://repology.org/project/fusefs:apfs/versions , https://repology.org/project/libfsapfs/versions , https://repology.org/project/rust:apfs/versions (data read through the Repology API; accessed 2026-11-23)
62. t2linux kernel patches commit log: https://github.com/t2linux/linux-t2-patches/commits/main/ ; L. Proven, The Register, 2026-03-17: https://www.theregister.com/2026/03/17/bcachefs_and_apfs_news/ (accessed 2026-11-23)
63. apfs-fuse fork comparison, for example https://github.com/sgan81/apfs-fuse/compare/master...Dandi007:master (accessed 2026-11-23)
