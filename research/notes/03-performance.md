# Performance

On 2026-11-23 mainline is 7.4-rc4, stable is 7.3.6, and the long-term kernels include 6.18 and 6.12 [S1]. "Read at v7.4-rc4", or any release tag, means we read the source file at that tag. "Measured" means a number published by the cited source. "Inference" marks our own conclusion and "Unconfirmed" anything we could not check in a source we opened. We ran no benchmarks.

## How the two existing implementations read

### linux-apfs-rw (kernel module, commit 6cf6de8, 2026-11-19)

Read from the source [S2]:

- Uncompressed file data goes through the generic mpage helpers with a `get_block` callback: `mpage_read_folio(folio, apfs_get_block)` and `mpage_readahead(rac, apfs_get_block)`. There is no iomap, no direct I/O method in the address-space operations, and no call that enables large folios.
- `apfs_get_block` takes one container-wide read-write semaphore (`nx_big_sem`, described in the header as "a single semaphore for every operation") in shared mode, finds the extent with a catalog B-tree query, and caches one extent per data stream. It clamps the mapping to the rest of the extent, so one call can map many blocks.
- Metadata is read one block at a time through buffer heads on the block device (`__bread_gfp`). `apfs_read_node` allocates a fresh `apfs_node` on every call (its comment: "For now we assume the node has not been read before"). Virtual objects need an object-map lookup first, helped by a 128-slot cache. Objects larger than one block are a TODO.
- Compressed files use separate address-space operations with `read_folio` only, so they get no readahead. Each open file owns one 64 KiB buffer and a mutex. Every 4 KiB page fault copies from that buffer, and the driver decompresses a whole 64 KiB chunk whenever the page falls outside the buffered one. zlib, LZVN, LZFSE and LZBITMAP are supported. A source comment says this path should move to normal readahead.
- Encryption is absent: the README says "Encryption is not yet implemented even in read-only mode", and mount logs "volume is encrypted, may not be read correctly".

Inference: on uncompressed files the module should reach device speed on USB-class drives, because mpage builds multi-page bios and the extent cache avoids a B-tree walk per block. It pays the per-4 KiB page-cache cost that large folios remove. Compressed files are bound by one core working a page at a time with synchronous chunk reads. Cold metadata-heavy workloads repeat full tree walks, with an allocation per node, under one semaphore that writers take exclusively. The maintainer wrote in an issue that the driver is "slower than exfat for sure" and that he had not profiled kernels other than 5.3 [S29].

### apfs-fuse (commit 66b86bd, 2023-03-12)

Read from the source [S3]:

- It uses the low-level FUSE API (`fuse_lowlevel_ops`) and the single-threaded `fuse_session_loop`. It registers no `init` handler and sets neither `direct_io` nor `keep_cache`, so the kernel caches file pages but drops them on every open (`FOPEN_KEEP_CACHE` is the flag that prevents this [S18]).
- Each read allocates a zero-filled `std::vector` of the request size, looks up one extent per loop iteration, calls `pread64` on a device opened without `O_DIRECT`, decrypts in place and replies with `fuse_reply_buf`, which copies the data to the kernel.
- Decryption is a portable table-driven AES (`Te0` lookup tables, no AES-NI) with two AES-128 keys, in 512-byte units. The tweak is `crypto_id + block index` for file extents and the physical address for metadata blocks flagged `OMAP_VAL_ENCRYPTED`.
- A compressed file is decompressed in full into memory at `open`.
- B-tree nodes are cached in a `std::map` capped at 8,192 nodes ("max. 32 MB") behind a mutex. Entry and attribute timeouts are 86,400 s.

Inference: throughput is bound by one thread, by two copies and double caching per read, by the request size (the kernel default is 32 pages, 128 KiB, per request [S14]) and, on encrypted volumes, by software AES.

libfsapfs's `fsapfsmount` uses the high-level API (`struct fuse_operations`, `fuse_new`, `fuse_loop`) [S4]. Paragon's driver is closed source and we did not examine it.

## What a fast kernel read path needs

The iomap documentation states the principle: iomap "asks the filesystem for the largest space mappings that it can create for a given file operation", which amortises mapping calls. It describes buffer heads as "shattered remnants of the old buffer cache" and says of the buffer-head flag "Do not add more uses of this" [S38].

Read at v7.4-rc4 unless a tag is given [S39]:

| Filesystem | File data reads | Large folios | Metadata cache |
|---|---|---|---|
| XFS | iomap | yes | own buffer cache (`xfs_buf`: hash table, LRU, vmalloc for multi-page buffers) |
| ext4 | iomap read path (`ext4_iomap_readahead`) beside the older `ext4_mpage_readpages` | yes, from 6.16 | block-device buffer cache (`sb_bread`) |
| btrfs | own extent I/O code | yes, from 6.17 | `extent_buffer` objects in an xarray, backed by a private inode's page cache |
| erofs | iomap for plain data, own code for compressed | yes | page cache via `read_cache_folio` |
| exfat | iomap, `iomap_dio_rw` | not found in the files checked | `sb_bread` |
| ntfs3 | iomap readahead from 7.0, `iomap_dio_rw` | not found in the files checked | `sb_bread` |
| ntfs (new driver, 7.1) | iomap, "no buffer heads" per its author [S26] | Unconfirmed | Unconfirmed |
| bcachefs | not in mainline (absent at the v6.18 tag) | Unconfirmed | Unconfirmed |

The maintained drivers for Microsoft's formats (exfat, ntfs3, ntfs) now read through iomap, while older ones such as hfsplus still use buffer heads (`block_read_full_folio`). That buffer heads were raised as an obstacle when the APFS module was proposed for staging in 2025 is Unconfirmed (we opened only the cover letter [S41]). Mainline has no APFS code: `fs/` and `drivers/staging/` at v7.4-rc4 contain no apfs directory.

Inference, design consequences for an APFS driver:

- Map whole extents through `iomap_begin` and use `iomap_readahead` with large folios. FUSE's numbers below show what large folios buy.
- Cache B-tree nodes as decoded, checksum-verified objects with a shrinker, as XFS and btrfs do. APFS nodes can exceed one block, which the buffer-head approach in linux-apfs-rw does not handle.
- Cache object-map translations and per-inode extent maps, so that reads and lookups avoid repeated tree walks.
- Let the VFS dentry and inode caches absorb repeated lookups. The driver's job is fast cold lookups and `readdir`.
- Take direct I/O from `iomap_dio_rw` and mmap from `filemap_fault`. Compressed and encrypted files need buffered I/O.

## FUSE as of Linux 7.4-rc4

| Feature | First release | Evidence |
|---|---|---|
| Passthrough to a backing file | 6.9 | [S5], `passthrough.c` absent at v6.8, present at v6.9 |
| `fs.fuse.max_pages_limit` sysctl | 6.13 | `sysctl.c` at tags [S14] |
| FUSE over io_uring | 6.14 | [S9], `dev_uring.c` present at v6.14 |
| Large-folio code paths, not enabled | 6.16 | pull request [S13] |
| FUSE buffered I/O built on iomap helpers | 6.17 onwards | `file.c` at tags [S14], [S19] |
| io_uring buffer pools and zero copy | 7.3 | commit `43f8343858eb`, 7.3 pull [S11] |
| Large folios enabled | 7.4-rc1 | commit `b46e09667411` [S12] |
| DAX-device backing and extent maps (famfs) | 7.4-rc1 | 7.4 pull, `ext_map.c` [S8] |
| fuse-iomap (kernel does file I/O to the block device) | not merged | no iomap opcodes in the 7.4-rc4 UAPI header [S18] |

Passthrough covers `read`, `write`, `splice` and `mmap` on a backing file, needs `CAP_SYS_ADMIN`, and limits stacking depth [S6]. Read at v7.4-rc4: `fuse_backing_open_file` accepts a regular file, or since 7.4 a DAX character device with `CAP_SYS_RAWIO`, and returns `EINVAL` for anything else, a block device included [S7]. The 7.4 extent maps translate file ranges to DAX devices only ("backing is not dax device" is an error) [S8]. Passthrough therefore cannot serve a file that lives as extents on a raw block device, and because it bypasses the server it cannot decrypt or decompress. It does not help APFS.

FUSE over io_uring replaces `/dev/fuse` reads and writes with `IORING_OP_URING_CMD`, per-core queues and commit-and-fetch [S9]. Measured by Bernd Schubert (RFC v2, May 2024, 32-core Xeon E5-2650, `passthrough_hp` patched to skip the final I/O, units not stated): 128 KiB paged reads with one job 1117 to 1921 (1.72x), 1 MiB paged reads 1902 to 1942 (1.02x), 1 MiB direct reads 2023 to 3998 (2.42x), creates per second with one thread 3,944 to 10,121 (2.57x) [S10]. Caveat: pre-merge code and a server that did no storage I/O. Zero copy in 7.3, measured by Joanne Koong (two Xeon Gold 6138, fio 1 MiB `O_DIRECT`, two jobs, tmpfs-backed): direct reads about 5.1 to 8.9 GB/s. On a device-bound NVMe at about 2 GB/s the gain shrinks to 10–16%. Zero copy needs `CAP_SYS_ADMIN` [S11]. Buffer sizing for the rings was still being debated at LSFMM 2026 [S42].

Large folios, measured in the enabling commit (libfuse `passthrough_hp`, buffered fio, one job, 4 GiB file): on tmpfs, cold sequential reads at 1 MiB rose from 3,079 to 5,181 MiB/s and warm ones from 2,403 to 5,123 MiB/s. On XFS over NVMe, cold sequential reads were device-bound (1,999 to 2,181 MiB/s) while "system cpu utilization was roughly halved". Random 4 KiB and 128 KiB reads were neutral [S12]. The folio order is capped so that a folio fits one request: the minimum of `max_write`, `max_read` and `max_pages`. `max_pages` still exists, defaulting to 32 pages and capped at 256 unless the sysctl raises it [S14]. The 7.3 pull also lists "Don't limit buffered read to 128k" [S11].

fuse-iomap is Darrick Wong's series adding `FUSE_IOMAP_BEGIN` and `FUSE_IOMAP_END`: the server supplies mappings and the kernel moves file data directly to and from the block device, initially for servers with `CAP_SYS_RAWIO` [S15]. Measured by Wong with fuse2fs: streaming page-cache I/O rose from 60–90 MB/s to 2–2.5 GB/s, and direct I/O reached 2.5–8 GB/s [S15]. The v9 cover letter (May 2026, on 7.1-rc4) reports about 95% of kernel ext4 for streaming direct I/O, 110% for streaming buffered, 85% for random buffered and 80% for random direct, measured with dynamic debugging on [S16]. It is not in mainline at 7.4-rc4. Whether it is queued for 7.5 is Unconfirmed. Inference: if it lands it gives near-kernel data throughput for unencrypted, uncompressed APFS files while metadata stays in userspace. It cannot decrypt or decompress, because the kernel reads the device itself.

Other mechanisms:

- Splice: in 7.4 `SPLICE_F_MOVE` no longer moves pages into the page cache ("Always copy") [S44]. The FAST 2017 study found splice worth 6–14% on 1 MiB reads [S23].
- Multi-threaded servers: in the same study, 32-thread 4 KiB random reads on SSD improved from −82.5% to −27.6% against ext4 once the server was multi-threaded and tuned [S23].
- Virtiofs DAX depends on `VIRTIO_FS` and does not apply [S43]. The writeback cache does not affect a read-only mount.

## ublk and device-mapper

ublk (in the tree since 6.0) lets a userspace daemon serve `/dev/ublkbN` over io_uring. By default each I/O copies data once between the request pages and the server's buffer. Zero copy through registered buffers exists (the UAPI appears at the v6.15 tag) and requires a trusted server with `CAP_SYS_ADMIN`. Recovery flags let a device survive a daemon crash [S20]. The only measured number we opened is Ming Lei's comment that zero copy gave about 5x IOPS on a null target at 64 KiB and 512 KiB [S21].

dm-crypt's table takes a cipher, key, `iv_offset`, device and offset. Its `plain64` IV is the 512-byte sector number plus `iv_offset` [S22]. APFS's tweak follows the same arithmetic when its base is known: Apple documents `crypto_id` as the AES-XTS tweak when the volume has `APFS_FS_ONEKEY` [S37], and apfs-fuse multiplies it by block size over 512 and increments per 512-byte unit [S3].

Inference: a "virtually decrypted container" is expressible but not practical. The layer would have to know, for every block, whether it is plaintext container metadata, another volume's data under a different key, or this volume's data, and with which tweak. That is the volume's extent map and object map restated as a device-mapper table or a ublk reverse map, with one segment per extent, stale after every write. It could serve read-only imaging of one volume. Under a driver it duplicates the filesystem.

## Measured evidence

We found no published benchmark comparing the APFS tools with each other (kernel module, apfs-fuse, fsapfsmount, Paragon) or with ext4, btrfs or NTFS on the same disk. The module's tracker has closed performance reports without reproducible numbers [S29]. An apfs-fuse fork publishes an in-memory microbenchmark of its decompression cache (3,906 MiB/s cold, 17,960 MiB/s warm, hardware unstated), which does not measure storage throughput [S28].

General evidence on kernel versus FUSE:

| Source | Workload and hardware | Number | Caveat |
|---|---|---|---|
| Vangoor et al., FAST 2017 [S23] | Filebench, Stackfs over ext4, Xeon E5530, Intel X25-M SSD, kernel 4.1 | Sequential read, one thread: within 3% of ext4. Random 4 KiB read, one thread, SSD: −32% to −40%. Reading 1M 4 KiB files with 32 threads: −74% untuned on SSD; −50.5% untuned and −4.5% tuned on HDD. Worst case −83%. CPU up to +31% | SATA-era SSD, kernel from 2015 |
| RFUSE, FAST 2024 [S24] | fio and NullFS, 80-core Xeon, PCIe 4.0 SSD, kernel 5.15 | Empty CREATE on stock FUSE: 18.1 µs in userspace plus 39 µs waking the caller. Per-core rings cut latency 53% and gave 2.27x FUSE's random-read throughput. Sequential throughput matched ext4 at 32 threads and trailed it with few | Research prototype on kernel 5.15 |
| Koong, 7.4 commit [S12] | fio through `passthrough_hp` | Cold sequential reads: device-bound at 2.0–2.2 GiB/s on NVMe, 3.1–5.2 GiB/s on tmpfs | Server passes through to XFS; no decryption or B-tree work |
| ntfs-3g vs Paragon ntfs3, user result on OpenBenchmarking, 2020 [S25] | Compile Bench, i7-2630QM, SATA, kernel 5.8 | Read compiled tree 160 vs 1,602 MB/s; compile 109 vs 908 MB/s; initial create 39 vs 215 MB/s | One user run; ntfs-3g tuning unknown |
| exfat-fuse vs kernel-style exfat, project README [S27] | fio in a VM, kernel 4.14, NVMe | Sequential read 751 vs 1,283 MB/s (ext4 1,283); random read 1.6 vs 26 MB/s | Old kernel, VM, vendor README |
| New ntfs vs ntfs3, Namjae Jeon, 2026 [S26] | iozone 1 GB, hardware unstated | Reads equal (about 399–430 MB/s); four-thread writes 105 vs 50 MB/s at 4 KiB; `ls -lR` of 400k files 28.3 vs 32.9 s | Author's numbers. Two kernel drivers differ mostly on writes and metadata |

Practical ceiling: StorageReview measured a USB4 portable SSD at 2,993 MB/s sequential read and USB 3.2 Gen 2x2 drives at 1,355–1,800 MB/s [S40]. The roughly 1 GB/s of 10 Gbit/s USB drives and the several GB/s of internal NVMe come from the brief and are Unconfirmed here. Inference: for cold sequential reads of large uncompressed files from a USB drive, the device is the limit for any competent design, FUSE with large folios included. The designs differ in CPU cost, small random reads, metadata-heavy workloads, and compressed or encrypted files.

## Decryption cost and placement

Measured AES-XTS throughput, single thread:

| CPU | Number | Method |
|---|---|---|
| AMD Zen 4 | AES-NI 4,247 MB/s; VAES AVX2 9,588 MB/s; VAES AVX-512 10,868 MB/s | AES-256-XTS decryption, 4,096-byte messages, kernel module calling the skcipher API [S30] |
| Intel Sapphire Rapids | AES-NI 4,848 MB/s; VAES AVX-512 12,176 MB/s | same [S30] |
| Intel i5-2520M (2011) | 1,550 MiB/s | `cryptsetup benchmark`, aes-xts 256b [S33] |
| Cloudflare Xeon server (2020) | 1,900 MiB/s | `cryptsetup benchmark` [S32] |
| Banana Pi M5 (ARMv8 with `aes`, `pmull`) | 554 MiB/s | `cryptsetup benchmark` [S33] |

The VAES code first shipped in 6.10 (file absent at v6.9, present at v6.10) [S31]. Gains with 512-byte messages are smaller than with 4,096-byte ones, for example +117% against +155% on Zen 4 [S30], which matters because APFS encrypts in 512-byte units [S3]. In 7.4 the XTS code moved into `lib/crypto` as library functions [S31]. Eric Biggers notes that `cryptsetup benchmark` understates fast ciphers because of AF_ALG system-call overhead [S30]. Throughput on current ARM64 cores (Apple silicon, Cortex-A76 and later) is Unconfirmed.

Where decryption can sit:

- In the kernel driver. Since 7.3, fscrypt has no filesystem-layer decryption workqueue. Block-based filesystems attach a blk-crypto context to each bio and the block layer decrypts, in hardware or in blk-crypto-fallback from a workqueue at bio completion [S35][S34]. Read at v7.4-rc4: blk-crypto's modes are AES-256-XTS, AES-128-CBC-ESSIV, Adiantum and SM4-XTS, so there is no AES-128-XTS mode [S34]. An APFS driver must therefore call `xts(aes)` itself on the folios when the read bio completes, with the tweak taken from the extent it has just mapped. dm-crypt does this work in `kcryptd` workqueues and can run inline since 5.9 (`no_read_workqueue`) [S22]. Cloudflare measured the cost of the queues on a ramdisk: 1,126 MB/s plain against 147 MB/s through default dm-crypt, roughly doubled by removing them [S32]. bcachefs's crypto placement is Unconfirmed.
- In a dm or ublk layer beneath the filesystem. Not practical, for the reasons above.
- In a FUSE daemon with AES-NI. The cipher runs at the same speed as in the kernel (inference: same instructions). The added cost is the transport: Koong's baseline of about 5.1 GB/s for two jobs of 1 MiB direct reads against tmpfs is the ceiling before any cipher work, and zero copy needs `CAP_SYS_ADMIN` [S11].

Inference: at 4–12 GB/s per core, AES-XTS is not the bottleneck for USB-class devices in any placement. The kernel driver is both fastest and simplest, because the tweak is known at the moment the extent is mapped and decryption lands in the page cache with no further copy. Decrypt in a workqueue for large readahead batches so several cores share the work, and inline for small reads.

## Decompression

decmpfs stores data in 64 KiB chunks (`APFS_COMPRESS_BLOCK 0x10000`), in the resource fork or inline in the xattr, as zlib, LZVN, LZFSE, LZBITMAP or uncompressed [S2].

Measured by lzbench 2.4 (EPYC 9555P, one thread, Silesia corpus) [S36]:

| Codec | Decompression | Compressed size |
|---|---|---|
| LZFSE | 732 MB/s | 31.9% |
| LZVN | 799 MB/s | 38.1% |
| zlib 1.3.2 | 297–318 MB/s | 31.9–36.5% |
| libdeflate 1.26 | 783–832 MB/s | 30.5–34.7% |

We found no LZBITMAP figure (Unconfirmed). Inference: a compressed file decodes at 0.3–0.8 GB/s per core, below a USB4 drive's raw speed, so compressed reads are CPU-bound unless chunks are decompressed in parallel. Whether the kernel's `lib/zlib_inflate` performs like zlib or like libdeflate is Unconfirmed.

How in-tree filesystems integrate this (read at v7.4-rc4 [S39]):

- erofs decompresses in readahead straight into page-cache folios, keeps compressed pages in a managed cache, and runs the work in per-CPU kthread workers or a workqueue.
- squashfs's `readahead` uses a "page actor" to decompress directly into the pages being read.
- btrfs submits a compressed bio and decompresses at completion, with at most 128 KiB per extent.
- ntfs3 reads a whole compression frame and fills all of its pages (`ni_read_frame`).

Inference: an APFS driver should implement `readahead` so that each 64 KiB chunk in the window is read with one bio and decompressed on a workqueue into its folios. A 64 KiB folio matches one chunk. linux-apfs-rw's per-file buffer and mutex prevent both readahead and parallel decompression.

Licences: the LZFSE and LZVN decoders bundled in linux-apfs-rw are Apple's reference code under BSD-3-Clause, and its LZBITMAP decoder (libzbitmap) is "GPL-2.0+ OR MIT" [S2]. Mainline `lib/` at v7.4-rc4 has zlib, lz4, lzo, xz and zstd but no LZFSE or LZVN [S39], so a kernel driver carries its own copy, as the 2025 staging series did [S41]. A userspace server can link liblzfse and libdeflate.

## Write path

APFS is copy-on-write with checkpoints. In-memory state is written periodically to the checkpoint data area as ephemeral objects, followed by a checkpoint map and a new container superblock in the descriptor area [S37]. Per transaction a writer must:

- copy every modified B-tree node to a new block, up to the root;
- update the object map for each relocated virtual object;
- update the space manager's bitmaps and free queue;
- write the ephemeral objects and the new superblock.

linux-apfs-rw pins buffer heads until commit (it disables normal writeback and caps buffers per transaction), issues two device cache flushes per checkpoint, and implements `fsync` as "Just flush the whole transaction for now" [S2]. Inference: each `fsync` costs a container-wide checkpoint and two flushes under the single semaphore, so readers stall during commits. A faster writer needs delayed allocation, extent-sized writeback through iomap and batched checkpoints.

## Comparison

All cells are inference built on the evidence above, except where a source is cited.

| | In-kernel driver (iomap, large folios) | FUSE, high-level or single-threaded (today's tools) | FUSE low-level, io_uring, large folios (7.4) | FUSE with iomap, if it lands | ublk or dm decrypting layer under a kernel driver |
|---|---|---|---|---|---|
| Sequential read ceiling | Device-bound; page cache at memory speed | One core and 128 KiB requests | Device-bound at about 2 GiB/s measured, 3–5 GiB/s from RAM [S12] | About 95–110% of kernel ext4 for streaming I/O [S16] | Kernel driver speed less one copy per I/O, or zero copy with `CAP_SYS_ADMIN` |
| Random read latency | Block layer only | Two context switches and two copies per read | Tens of µs per round trip [S24]; 15–40% behind ext4 in the 2017 study [S23] | About 80–85% of kernel [S16] | Adds a userspace round trip per block I/O |
| Metadata-heavy work (find, du, git status) | Best: in-kernel node cache plus dcache | Worst: one upcall per lookup, serialised | Per-core queues help (creates 2.6x over `/dev/fuse` [S10]); still one upcall per uncached lookup | Same as low-level FUSE; iomap helps data only | Same as kernel driver once metadata is cached |
| CPU cost | Lowest | Highest | About half the system CPU of small folios [S12]; above kernel | Near kernel for data | Kernel driver plus daemon |
| Encrypted volumes | `xts(aes)` at bio completion; 4–12 GB/s per core [S30] | Software AES in apfs-fuse | AES-NI in the daemon; transport-bound | Not possible for encrypted files; falls back to the plain FUSE path | Needs a per-block key and tweak map; impractical |
| Compressed files | Chunk decompression in readahead, parallel | Whole file at open in apfs-fuse | Daemon threads decompress; one extra copy | Falls back to the plain FUSE path | No help |
| Install friction | Out-of-tree module: DKMS, Secure Boot signing, kernel API churn | A package; no root for the daemon | Needs a 6.14+ kernel, 7.4 for large folios; zero copy needs root | Needs an unmerged kernel feature and `CAP_SYS_RAWIO` | Module plus daemon plus root |
| Crash blast radius | Kernel oops or memory corruption on hostile images | One process | One process | One process; kernel touches only data blocks | Daemon crash is recoverable [S20]; the kernel driver still parses the image |
| Development speed | Slowest: kernel debugging, API changes across releases | Fastest | Fast; ordinary userspace tooling | Fast, on an API still under review | Slowest: two components |

## Recommendation, on performance alone

Build the in-kernel driver on iomap with large folios, a decoded B-tree node cache, per-inode extent caches, decryption at read completion and chunked decompression in readahead. It is the only option that is fast on all four axes that separate designs: small random reads, metadata-heavy workloads, encrypted volumes and compressed files. It also follows exfat, ntfs3 and the new ntfs driver.

Two qualifications follow from the evidence. First, for the main use case of copying large files off a USB drive, a multi-threaded low-level FUSE server on a 7.4 kernel is likely to be device-bound as well, so there the kernel driver saves CPU time and little else. Second, if the metadata and mapping logic can also run as a FUSE server, the project keeps an install path without a module, and fuse-iomap, if merged, would give that server kernel-class throughput for plain files.

## Measured, read and inferred

- Measured by others and cited: every figure in the evidence, AES-XTS and codec tables, and the FUSE numbers from the two commits, Schubert's RFC and Wong's cover letters.
- Read by us in source: how linux-apfs-rw, apfs-fuse and fsapfsmount read; which release tags contain each FUSE feature; that FUSE backing accepts only regular files and DAX devices; that blk-crypto has no AES-128-XTS mode; that fscrypt dropped its own workqueue in 7.3; which filesystems use iomap and large folios.
- Inference: every throughput expectation for an APFS driver or server, the dm and ublk assessment, the uncited cells of the comparison table, and the recommendation.
- Unconfirmed: AES-XTS on modern ARM64 cores; LZBITMAP and kernel inflate speed; the 1 GB/s USB and multi-GB/s NVMe ceilings; whether fuse-iomap is queued for 7.5; bcachefs internals; the new ntfs driver's large-folio and metadata-cache design; buffer heads as a stated upstreaming obstacle; Paragon's design.

## Sources

All accessed 2026-11-23.

- [S1] The Linux Kernel Archives, release list.
- [S2] linux-apfs/linux-apfs-rw at commit 6cf6de8: `inode.c`, `extents.c`, `compress.c`, `node.c`, `btree.c`, `apfs.h`, `apfs_raw.h`, `super.c`, `transaction.c`, `file.c`, `README.rst`, `lzfse/`, `libzbitmap.c`.
- [S3] sgan81/apfs-fuse at commit 66b86bd: `apfsfuse/ApfsFuse.cpp`, `ApfsLib/BTree.h`, `BTree.cpp`, `ApfsDir.cpp`, `ApfsVolume.cpp`, `DeviceLinux.cpp`, `Crypto/Aes.cpp`, `Crypto/AesXts.cpp`.
- [S4] libyal/libfsapfs, `fsapfstools/fsapfsmount.c`.
- [S5] Kernelnewbies, Linux 6.9 (FUSE passthrough).
- [S6] Kernel documentation, FUSE passthrough.
- [S7] `fs/fuse/backing.c` and `fs/fuse/passthrough.c` at v7.4-rc4.
- [S8] `fs/fuse/ext_map.c` at v7.4-rc4; commit [`e8bc74b6ed1b`](https://github.com/torvalds/linux/commit/e8bc74b6ed1b107f67ee7c362e9f6c1b035e2fe9) "fuse: add extent map I/O support"; merge [`03973f7f3556`](https://github.com/torvalds/linux/commit/03973f7f3556b769a3dd5104f166614d446351c9) (fuse-update-7.4).
- [S9] Kernelnewbies, Linux 6.14 (FUSE io_uring).
- [S10] LWN copy of Bernd Schubert, "fuse: fuse-over-io-uring", RFC v2, 2024-05-29.
- [S11] Commit `43f8343858eb` "fuse: add zero-copy over io-uring"; merge [`9cebfe650448`](https://github.com/torvalds/linux/commit/9cebfe6504488198b012e746bc6b313f88b95439) (fuse-update-7.3).
- [S12] Commit `b46e09667411` "fuse: enable large folios".
- [S13] Miklos Szeredi, "[GIT PULL] fuse update for 6.16".
- [S14] `fs/fuse/inode.c`, `fs/fuse/sysctl.c`, `fs/fuse/file.c`, `fs/fuse/fuse_i.h` at v7.4-rc4, compared with tags v6.12 to v7.3.
- [S15] Jonathan Corbet, "Toward fast, containerized, user-space filesystems", LWN, 2025-11-06.
- [S16] Darrick Wong, "[PATCHBOMB v9] fuse/libfuse/e2fsprogs: faster file IO for containerized ext4 servers", May 2026 (list mirror).
- [S18] `include/uapi/linux/fuse.h` at v7.4-rc4.
- [S19] LWN copy of Joanne Koong, "fuse: use iomap for buffered reads + readahead", 2025-09-08.
- [S20] Kernel documentation, ublk; [`drivers/block/ublk_drv.c`](https://github.com/torvalds/linux/blob/v7.4-rc4/drivers/block/ublk_drv.c) and `include/uapi/linux/ublk_cmd.h` at tags v5.19, v6.0, v6.14, v6.15.
- [S21] LWN, "Zero-copy I/O for ublk, three different ways" (comments, March 2023).
- [S22] Kernel documentation, dm-crypt; `drivers/md/dm-crypt.c` at v7.4-rc4.
- [S23] Vangoor, Tarasov, Zadok, "To FUSE or Not to FUSE: Performance of User-Space File Systems", FAST 2017.
- [S24] Cho et al., "RFUSE: Modernizing Userspace Filesystem Framework through Scalable Kernel-Userspace Communication", FAST 2024.
- [S25] OpenBenchmarking.org result 2009090-NE-NTFSCOMPA83, "ntfs-comparison", 2020-09-09.
- [S26] LWN copy of Namjae Jeon, "ntfs filesystem remake", v6, 2026-02-03.
- [S27] arter97/exfat-linux README.
- [S28] coldrazer/APFS-Wonder README.
- [S29] linux-apfs-rw issue 46, "It works very slowly on physical medias".
- [S30] Eric Biggers, "[PATCH v2 0/6] Faster AES-XTS on modern x86_64 CPUs", 2024-03-29 (Patchwork).
- [S31] Commits [`996f4dcbd231`](https://github.com/torvalds/linux/commit/996f4dcbd231ec022f38a3c27e7fc45727e4e875), [`e787060bdfa3`](https://github.com/torvalds/linux/commit/e787060bdfa35f8b40ef4d277a345ee35b41039f), `aa2197f56647`, [`3cd46a78eeee`](https://github.com/torvalds/linux/commit/3cd46a78eeee8f1be545492a9de6dc37cd7d69d9), [`2bd6888849d6`](https://github.com/torvalds/linux/commit/2bd6888849d6d2d5497c2470cc71c8d2cb170523); `arch/x86/crypto/aes-xts-avx-x86_64.S` at tags v6.9 and v6.10.
- [S32] Ignat Korchagin, "Speeding up Linux disk encryption", Cloudflare, 2020-03-25.
- [S33] Gentoo wiki, "User:T1n/cryptsetup benchmark"; Banana Pi forum, ["ARM Crypto Extensions"](https://forum.banana-pi.org/t/arm-crypto-extensions/15401), 2023.
- [S34] `include/linux/blk-crypto.h` at v7.4-rc4; kernel documentation, [inline encryption](https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/block/inline-encryption.rst).
- [S35] `Documentation/filesystems/fscrypt.rst` at v7.4-rc4; commit [`a43ea998fa57`](https://github.com/torvalds/linux/commit/a43ea998fa57) "fscrypt: Remove unused functions and workqueue"; `fs/crypto/bio.c` present at v7.2, absent at v7.3.
- [S36] inikep/lzbench README, benchmark table.
- [S37] Apple, "Apple File System Reference".
- [S38] Kernel documentation, iomap design.
- [S39] Mainline source at v7.4-rc4: `fs/xfs/xfs_aops.c`, `xfs_buf.c`, `xfs_icache.c`; `fs/ext4/inode.c`, `readpage.c`, `super.c`; `fs/btrfs/btrfs_inode.h`, `extent_io.c`, `compression.c`, `compression.h`; `fs/erofs/data.c`, `inode.c`, `zdata.c`; `fs/exfat/inode.c`, `file.c`, `super.c`; `fs/ntfs3/inode.c`, `file.c`, `frecord.c`, `fsntfs.c`; `fs/ntfs/aops.c`; `fs/squashfs/file.c`; the `fs/`, `lib/` and `drivers/staging/` listings; tags v6.15 to v7.3 for dating.
- [S40] StorageReview, "SanDisk Extreme PRO with USB4 Review", 2025-05-06.
- [S41] LWN copy of Ethan Carter Edwards, "staging: apfs: init APFS filesystem support", RFC v2, 2025-03-19.
- [S42] Jake Edge, "Buffer sizes for FUSE io_uring", LWN, 2026-08-03.
- [S43] `fs/fuse/Kconfig` at v7.4-rc4.
- [S44] Commit `80beb226de50` "fuse: don't move pipe buffers into the page cache".

[S1]: https://www.kernel.org/
[S2]: https://github.com/linux-apfs/linux-apfs-rw/tree/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c
[S3]: https://github.com/sgan81/apfs-fuse/tree/66b86bd525e8cb90f9012543be89b1f092b75cf3
[S4]: https://github.com/libyal/libfsapfs/blob/main/fsapfstools/fsapfsmount.c
[S5]: https://kernelnewbies.org/Linux_6.9
[S6]: https://docs.kernel.org/filesystems/fuse/fuse-passthrough.html
[S7]: https://github.com/torvalds/linux/blob/v7.4-rc4/fs/fuse/backing.c
[S8]: https://github.com/torvalds/linux/blob/v7.4-rc4/fs/fuse/ext_map.c
[S9]: https://kernelnewbies.org/Linux_6.14
[S10]: https://lwn.net/Articles/976031/
[S11]: https://github.com/torvalds/linux/commit/43f8343858eb942d7f7c49964b31c54dcc314890
[S12]: https://github.com/torvalds/linux/commit/b46e0966741143366b5e9aafd3e85e297fd2f365
[S13]: https://lkml.indiana.edu/hypermail/linux/kernel/2506.0/01171.html
[S14]: https://github.com/torvalds/linux/blob/v7.4-rc4/fs/fuse/inode.c
[S15]: https://lwn.net/Articles/1044432/
[S16]: https://ratatoskr.run/fuse-devel/2026/05/17002539/t
[S18]: https://github.com/torvalds/linux/blob/v7.4-rc4/include/uapi/linux/fuse.h
[S19]: https://lwn.net/Articles/1037176/
[S20]: https://docs.kernel.org/block/ublk.html
[S21]: https://lwn.net/Articles/926376/
[S22]: https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/admin-guide/device-mapper/dm-crypt.rst
[S23]: https://www.usenix.org/conference/fast17/technical-sessions/presentation/vangoor
[S24]: https://www.usenix.org/conference/fast24/presentation/cho
[S25]: https://openbenchmarking.org/result/2009090-NE-NTFSCOMPA83
[S26]: https://lwn.net/Articles/1057052/
[S27]: https://github.com/arter97/exfat-linux
[S28]: https://github.com/coldrazer/APFS-Wonder
[S29]: https://github.com/linux-apfs/linux-apfs-rw/issues/46
[S30]: https://patchwork.kernel.org/project/linux-crypto/cover/20240329080355.2871-1-ebiggers@kernel.org/
[S31]: https://github.com/torvalds/linux/commit/aa2197f566479a204fcadb3205160837c3b82f66
[S32]: https://blog.cloudflare.com/speeding-up-linux-disk-encryption/
[S33]: https://wiki.gentoo.org/wiki/User:T1n/cryptsetup_benchmark
[S34]: https://github.com/torvalds/linux/blob/v7.4-rc4/include/linux/blk-crypto.h
[S35]: https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/filesystems/fscrypt.rst
[S36]: https://github.com/inikep/lzbench
[S37]: https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
[S38]: https://docs.kernel.org/filesystems/iomap/design.html
[S39]: https://github.com/torvalds/linux/tree/v7.4-rc4/fs
[S40]: https://www.storagereview.com/review/sandisk-extreme-pro-with-usb4-review
[S41]: https://lwn.net/Articles/1014948/
[S42]: https://lwn.net/Articles/1085618/
[S43]: https://github.com/torvalds/linux/blob/v7.4-rc4/fs/fuse/Kconfig
[S44]: https://github.com/torvalds/linux/commit/80beb226de50
