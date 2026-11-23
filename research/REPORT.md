# APFS on Linux: research report

No open-source project on Linux both unlocks an encrypted APFS volume and reads it fast. The one kernel driver (linux-apfs-rw) has the widest read coverage and no decryption at all. The tools that decrypt are single-threaded userspace readers, and the best known of them (apfs-fuse) has been unmaintained since 2023. That gap is the project.

Our recommendation is to build a new read-only driver in userspace on FUSE, with the parser, key handling and codecs as a library, and to leave a kernel front end as a later decision made on measurements. The reasoning is in the next section; the evidence for each part follows, with the detail and full source lists in [notes/](notes/). Everything was checked on 2026-11-23. No benchmark of any APFS implementation on Linux has been published, so every throughput expectation here is inference from general evidence, and the first piece of work should be to measure.

## Recommendation

**Build new, in userspace, read-only.** Four findings decide it.

1. *The volumes that can be decrypted at all live on external media.* Apple states that removable storage is encrypted "in the same manner as an Intel-based Mac without the T2 chip", with every key on the disk. Internal SSDs of T2 and Apple silicon Macs are bound to that machine's Secure Enclave whether FileVault is on or off, and no implementation unlocks them. The supported set is external drives, Time Machine disks, third-party internal drives and pre-T2 Intel Macs. The workload is therefore a drive behind USB or Thunderbolt, at roughly 1 to 3 GB/s.
2. *At those speeds a well-built FUSE server is likely to be bound by the device for large reads.* With large folios (Linux 7.4) a FUSE passthrough server measured 2.0 to 2.2 GiB/s from NVMe, limited by the device, and 3 to 5 GiB/s from memory. AES-XTS runs at 4 to 12 GB/s per core on current x86, so the cipher is not the limit in either placement. The kernel keeps a real lead on small random reads, cold metadata walks and CPU time. A read-only mount narrows the metadata gap, because nothing on the volume changes: lookups and attributes can be cached in the kernel indefinitely, and the page cache can be kept across opens.
3. *A kernel driver would stay out of tree for good.* The 2025 attempt to upstream linux-apfs-rw through staging was turned away; a VFS maintainer wrote "I didn't hear a reason why FUSE driver wouldn't cover 99% of the usecases". Since 7.2 the kernel documents that niche filesystems should use FUSE. Out of tree means DKMS, a reboot and firmware prompt on every Secure Boot machine, and build breakage on nearly every kernel release (the existing module carries 216 version checks).
4. *Mounting foreign media in the kernel is the riskier design.* The kernel's CVE authority does not treat bugs triggered by corrupt images as security issues, and an APFS stick plugged into a desktop puts untrusted metadata in front of ring-0 code. In userspace the same bug is a crashed process that can be sandboxed and fuzzed with ordinary tools.

**Why not extend linux-apfs-rw.** It is the only credible kernel base: GPL-2.0-only, packaged by Debian, Ubuntu, Arch and NixOS, reads all four compression codecs, sealed volumes and Fusion, and its maintainer answers reports within days. But encryption there collides with its I/O design. File data is read through buffer heads and `mpage`, which has no hook for per-extent decryption, so adding encryption means rebuilding the read path, in a tree that promises kernels back to 4.12, behind one container-wide lock, with one maintainer whose agreement every large change needs. The result would still carry the delivery and security costs above. Its maintainer wrote on 2026-11-18 that he "may get to work on [encryption] soon", so the two efforts can help each other: our unlock tool, format notes and macOS-generated fixtures are useful to that driver whatever we build.

**Why not a new kernel driver.** On performance alone it is the best design (iomap, large folios, a decoded node cache, decryption at read completion), and [notes/03-performance.md](notes/03-performance.md) describes it. It costs the most, duplicates years of reverse engineering already in linux-apfs-rw, and has no route into mainline. If measurements later show the userspace driver short on a workload that matters, the kernel work should go into linux-apfs-rw, not a second module.

**What would change this.** A requirement for peak small-file or random-read performance on fast internal NVMe; a decision that only Juan's own servers matter, where DKMS is no burden; or a benchmark showing FUSE far below the device on the kernels in use.

## First version

Scope:

- Read-only mount of an APFS container on a block device, a partition or a raw image file, by volume name or index, with snapshots selectable.
- Unencrypted volumes and software-encrypted volumes, unlocked with a password or a personal recovery key. The passphrase comes from a terminal, a file descriptor or a key file, never the command line.
- A clear refusal, with the reason, for volumes bound to a Secure Enclave, volumes part-way through encryption or decryption, and volumes that need per-file keys.
- All four transparent-compression codecs (zlib, LZVN, LZFSE, LZBITMAP), inline and in the resource fork; extended attributes and resource forks; hard links, symlinks, sparse files and clones; case-insensitive and normalisation-insensitive lookup; sealed system volumes read without hash verification.

Built for speed from the start:

- A multi-threaded low-level FUSE server, using the io_uring transport (6.14 and later) and large requests where the kernel offers them.
- Unlimited entry and attribute timeouts, `readdirplus`, and the page cache kept across opens, since a read-only volume cannot change underneath the kernel.
- Whole extents read in one request, decrypted with hardware AES in 512-byte units, and 64 KiB compression chunks decompressed in parallel.
- A cache of decoded, checksum-verified B-tree nodes and object-map translations.

Left out of the first version: any write; Fusion drives; institutional and iCloud recovery keys (their record format is undocumented and no reader decodes them); encrypted disk-image wrappers (`encrcdsa`, sparsebundles), which are a separate layer; hash verification of sealed volumes; a kernel module; desktop auto-mount.

Three pieces of work should come first, because they retire the largest unknowns:

1. **Measure.** Benchmark linux-apfs-rw, apfs-fuse and raw device reads on one external SSD (large files, small files, a cold tree walk, compressed files) to set targets. Nobody has published this.
2. **Unlock a volume written by macOS 27.** A tester found that macOS 27.0.1 writes a keybag entry layout that apfsprogs' checker cannot parse, and macOS 26 changed the key-blob metadata. apfs-fuse predates both. Whether the documented unlock path still works on a current external volume is unconfirmed, and it is the project's reason to exist.
3. **Build the fixture generator.** The image recipes in [notes/05-practical-constraints.md](notes/05-practical-constraints.md) were verified on macOS 27.2.1, including APFS-level encryption of a raw image and every compression type.

## 1. Prior art

Detail: [notes/01-prior-art.md](notes/01-prior-art.md).

| Project | Form | Encryption | Codecs | Sealed | Writes | State |
|---|---|---|---|---|---|---|
| linux-apfs-rw | Kernel module, out of tree, GPL-2.0-only | None; refuses or warns | All four | Reads, no verification | Experimental, off by default | Active, one maintainer, v0.3.22, last commit 2026-11-19 |
| apfs-fuse | FUSE, GPL-2.0-or-later | Password, personal recovery key | All four | Reads, no verification | No | No commit since 2023-03-12; 35 open pull requests |
| libfsapfs | Library and FUSE tool, LGPL-3.0-or-later | Password, recovery password | No LZBITMAP | Cannot read | No | Revived in 2026 after 16 quiet months; forensic use |
| apfsprogs | mkfs and checker, GPL-2.0 | Checker only | n/a | Parses metadata | mkfs | Active; `apfsck` fails on current macOS images with encrypted volumes |
| go-apfs-v2 | Go library, FUSE mount of images, MIT | Password, recovery password | All four | No | Builds images | A year old, one main author |
| Paragon APFS for Linux | Closed kernel module | Read-only | Read and write | Not stated | Yes | x86 only; no T2, no Fusion |

- Mainline Linux has no APFS driver and none is on its way.
- linux-apfs-rw's write path lost or silently changed data in seven reports between October and November 2026, found by outside testers comparing against macOS.
- Both existing FUSE readers serve requests on one thread. apfs-fuse uses table-driven AES with no hardware acceleration and decompresses a whole file at open.
- Reusable under their licences: apfs-fuse's key management (GPL-2.0-or-later), go-apfs-v2 (MIT), Apple's lzfse (BSD-3-Clause) and libzbitmap (GPL-2.0+ or MIT). libfsapfs and dissect.apfs can be read as references only.

## 2. Encryption

Detail, to implementation level: [notes/02-encryption.md](notes/02-encryption.md).

- Key hierarchy: the container keybag (found through `nx_keylocker`, AES-XTS keyed by the container UUID) holds the wrapped volume key and the location of the volume keybag (keyed by the volume UUID), which holds one wrapped key-encryption key per user or recovery key. PBKDF2-HMAC-SHA256 on the password, with a per-record salt and iteration count, unwraps the KEK (RFC 3394), and the KEK unwraps the volume key.
- Data: XTS-AES-128 in 512-byte units. The tweak is the unit number derived from the node's physical address for metadata, and from the extent's `crypto_id` for file data. `crypto_id` can differ from the block address, so the tweak must come from the extent record.
- Container metadata, object maps and volume superblocks are plaintext; file-system tree nodes and file data are encrypted. Several volumes with different keys share one container. A dm-crypt layer under the file system therefore cannot work; decryption belongs in the read path after the extent lookup.
- Apple's reference (last revised 2020-06-22) names the structures and says it "describes only software encryption". The key-blob format, the KDF, the key sizes and the tweak arithmetic are reverse engineered. The reference says keybags are wrapped with RFC 3394; three implementations use AES-XTS.

| Volume | Unlock off the Mac |
|---|---|
| External "APFS (Encrypted)", Time Machine disk, pre-T2 Intel FileVault, third-party internal drive | Yes, with password or personal recovery key |
| Encrypted disk image | Yes, through a separate image-decryption layer |
| Internal SSD of a T2 or Apple silicon Mac, FileVault on or off | No: keys are bound to the Secure Enclave |
| Institutional and iCloud recovery records | Not supported anywhere; format undocumented |

## 3. Performance

Detail: [notes/03-performance.md](notes/03-performance.md).

- linux-apfs-rw reads plain files through buffer heads with multi-block mapping, so large reads should reach device speed, but compressed files get no readahead and are served a page at a time behind a per-file mutex, and every operation takes one container-wide semaphore.
- FUSE today: passthrough (6.9) accepts only regular backing files and cannot decrypt, so it does not help. The io_uring transport arrived in 6.14, zero copy in 7.3 (root only), large folios in 7.4. A series that lets the kernel read file data straight from the block device using mappings from the server (fuse-iomap) is not merged, and could not serve encrypted or compressed files in any case.
- General evidence: FUSE is near parity on sequential reads and 30 to 80 percent slower on random and metadata-heavy work in a 2017 study; ntfs-3g was roughly ten times slower than the in-kernel ntfs3 in one user's benchmark.
- Decompression is the tighter limit: LZFSE and LZVN decode at about 0.7 to 0.8 GB/s per core and zlib at about 0.3, below a fast external drive, so chunks must be decompressed in parallel.

## 4. Write support

Detail: [notes/04-write-support.md](notes/04-write-support.md).

Read-only first is the sensible scope. Apple's reference was written for read-only access; the space manager, the reaper and the order in which a checkpoint must be committed are undocumented ("No overview available." appears 47 times). The only open writer, about seven years in, was still receiving corruption fixes in November 2026, including one where merely reading a file on a read-write mount made `fsck_apfs` declare the volume corrupt. Even Paragon's commercial driver is read-only on encrypted volumes. Our estimate of relative effort is 1 for a read-only reader, plus 0.3 to 0.5 for encryption, plus 0.15 to 0.25 for compression, and plus 3 to 5 for writes on plain volumes. Users who need a writable view can put overlayfs over the read-only mount, though whether overlayfs accepts a case-insensitive lower layer needs a test.

## 5. Practical constraints

Detail: [notes/05-practical-constraints.md](notes/05-practical-constraints.md).

- Kernels in the field run from 5.14 (RHEL 9) through 6.12 (Debian 13) and 7.0 (Ubuntu 26.04) to 7.3. A userspace driver must work on the oldest FUSE protocol it supports and take the faster transports when present.
- Licensing: a userspace driver is free to choose. Anything meant to be shared with kernel code must be GPL-2.0-compatible; `GPL-2.0-only OR MIT` follows kernel practice but can only cover code we wrote. Apple's reference is copyrighted, grants no licences, and says it is intended "only for Apple-branded products".
- Testing: golden images generated on macOS with a manifest of paths, hashes, xattrs and compression types; fuzzing the parser with a mutator that repairs checksums; `fsck_apfs -n` on every fixture (it runs without root); other readers as cross-checks. `apfsck` cannot gate tests until it reads current encrypted containers.
- Images: `diskutil apfs addVolume … -passphrase` and `diskutil apfs encryptVolume` on an attached raw image give real APFS encryption. `hdiutil create -encryption` encrypts the image file instead and is useless as a fixture. Snapshots, volume groups and a personal recovery key need root or a macOS VM.

## Uncertain

- All performance expectations, until measured.
- Whether software-encrypted volumes written by macOS 26 and 27 unlock with the known procedure.
- Recovery-key string canonicalisation and password normalisation.
- Behaviour on volumes written by macOS 10.13 through 26; every fixture so far comes from macOS 27.
- Whether overlayfs accepts our mount as a lower layer.
- Whether Apple holds patents that bear on this. Two searches found no list; that is not an answer.

## Decisions for Juan

1. Own a new driver, or put the effort into linux-apfs-rw. We recommend the first, while sharing fixtures and format notes with that project.
2. Licence: GPL-2.0-only, permissive, or dual. It also decides which existing code developers may copy from.
3. Language for the core. A memory-safe language suits a parser of hostile media and rules out reuse inside an out-of-tree kernel module, which is consistent with recommendation 1.
4. Whether a kernel module is ever in scope, and so whether DKMS and Secure Boot enrolment are acceptable.
5. Which distributions and kernels count, in particular RHEL 9's 5.14.
6. Whether desktop auto-mount of untrusted media is a goal.
7. Whether to take legal advice on Apple's reference terms, patents and "APFS" in the project's name.
8. Whether fixtures are generated on a Mac and committed, or built in macOS CI, and where large real-world images are kept.

## Key sources

All accessed 2026-11-23. Each note carries its complete list. Eight claims the recommendation rests on were fetched a second time, independently of the notes, and held: the linux-apfs-rw README on encryption and read-only mounts, the current kernel versions, Apple's statement on removable storage, the 2025 staging thread, the kernel's new-filesystem document, the large-folio commit and its figures, the io_uring transport in 6.14, and apfsprogs issue 25.

- Apple, [Apple File System Reference](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf), revision 2020-06-22
- Apple Platform Security, [Volume encryption with FileVault in macOS](https://support.apple.com/guide/security/volume-encryption-with-filevault-sec4c6dc1b6e/web)
- [linux-apfs-rw](https://github.com/linux-apfs/linux-apfs-rw) at commit 6cf6de8, with its issues [133](https://github.com/linux-apfs/linux-apfs-rw/issues/133), [136](https://github.com/linux-apfs/linux-apfs-rw/issues/136) and [137](https://github.com/linux-apfs/linux-apfs-rw/issues/137)
- [apfs-fuse](https://github.com/sgan81/apfs-fuse) at commit 66b86bd; [libfsapfs](https://github.com/libyal/libfsapfs); [apfsprogs](https://github.com/linux-apfs/apfsprogs) and its [issue 25](https://github.com/linux-apfs/apfsprogs/issues/25)
- [RFC v2: staging: apfs](https://lore.kernel.org/all/20250319-apfs-v2-0-475de2e25782@ethancedwards.com/), March to May 2025
- Kernel documentation, [Adding new filesystems](https://docs.kernel.org/filesystems/adding-new-filesystems.html)
- Kernel commit [b46e0966](https://github.com/torvalds/linux/commit/b46e0966741143366b5e9aafd3e85e297fd2f365), "fuse: enable large folios"
- E. Biggers, [Faster AES-XTS on modern x86_64 CPUs](https://patchwork.kernel.org/project/linux-crypto/cover/20240329080355.2871-1-ebiggers@kernel.org/)
- Vangoor, Tarasov and Zadok, [To FUSE or Not to FUSE](https://www.usenix.org/conference/fast17/technical-sessions/presentation/vangoor), FAST 2017
