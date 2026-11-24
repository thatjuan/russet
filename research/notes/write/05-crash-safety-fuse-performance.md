# Crash safety, the FUSE write path and write performance

On 2026-11-24 mainline is 7.4-rc4, stable 7.3.6, long-term 6.18.65 and 6.12.119 [K1]. "At v7.4-rc4" means we read that file at that tag. "Ref p. N" is a page of Apple's reference [A1]. "Inference" marks our own conclusion, "Unconfirmed" anything we could not check in a source we opened. We ran no benchmark; the only measurements of our own are byte counts read from the project's fixtures [F1].

A plain `fuse` mount, which russet uses today, cannot make `umount` wait for the server's last commit; a `fuseblk` mount can, and it needs root and a fuser newer than release 0.19.0. `sync` does not reach a plain FUSE server before 7.4. On USB disks whose cache type the kernel cannot read, the block layer sends no cache flush at all.

## A. Crash safety and power loss

### 1. What APFS makes atomic

What the reference says:

- "At the end of each transaction, new state is saved by writing a checkpoint" (Ref p. 26). An interrupted checkpoint "is invalid and therefore is ignored the next time the device is mounted, rolling the file system back to the last valid state" (Ref p. 8).
- Mount takes the container superblock "that has the largest transaction identifier and isn't malformed", checking magic and checksum. If any ephemeral object it lists is malformed, mount goes back to an older checkpoint (Ref p. 26, steps 4 and 5).
- Both checkpoint areas are rings, and each superblock records the position and length of its own checkpoint (Ref pp. 26, 31). The data area must hold at least four checkpoints (Ref p. 36).
- Block zero serves only to find the checkpoint areas. It "might be a copy of the latest version or an old version, depending on whether the drive was unmounted cleanly" (Ref p. 26).

What we conclude. The atomic unit is one container-wide transaction, covering every volume. It takes effect when a superblock with the next xid and a valid checkpoint is on the medium. A crash loses everything after the last durable checkpoint and nothing before it. The fallback rule covers the superblock and the ephemeral objects only: a new superblock that points at tree nodes which never reached the medium still passes step 4, so the writer's ordering has to prevent that case (inference).

Measured on our fixtures, made by macOS 27.2.1 [F1]: every checkpoint uses two descriptor blocks (one map block, one superblock) and four or five data-area blocks. The descriptor area is 8 blocks on the 40 and 100 MiB images, room for four checkpoints, and 20 blocks on the 1.2 GiB image. After a clean detach, block zero carries the newest xid. `plain-ci` holds 5,024 files and ends at xid 4: macOS put the whole fill into at most three transactions.

File data is not always copied. A 2020 study of Catalina found that a 41-byte overwrite through a read-write descriptor "writes to the same set of blocks every time", while a whole-file rewrite went to new blocks [A5]. Metadata is atomic; overwritten data need not be.

macOS and `fsync`. The local manual says `fsync` hands data to the drive, which "may not physically write the data to the platters for quite some time", and adds "This is not a theoretical edge case" [A2]. `F_FULLFSYNC` "asks the drive to flush all buffered data to permanent storage" and is implemented on APFS; `F_BARRIERFSYNC` orders writes without promising persistence [A2]. Apple's guidance is that most apps should use the barrier, and that `F_FULLFSYNC` "represents a best-effort guarantee" [A3].

How often macOS commits unprompted is Unconfirmed. The 2020 study calls the frequency "still unknown"; it found 141 to 223 checkpoints after 65 operations spaced a minute apart [A5].

### 2. Order of writes for one transaction

The reference gives the mount rule and no write order (note 04). The order below follows from the mount rule; it is inference throughout.

| Step | Action | What breaks without it |
|---|---|---|
| 1 | Write new file data and new copies of every changed node only to blocks that are free in the last durable checkpoint and not handed out since. The new checkpoint's ephemeral objects and map blocks may go out now too, into ring slots of the oldest checkpoint. | Writing over a block the last checkpoint references destroys the state a crash must return to. |
| 2 | Flush the device cache. | A drive may persist later writes before earlier ones [A2]. A power cut can then leave a valid new superblock pointing at blocks never written. Mount accepts it, and the volume is corrupt, not rolled back. The reporter of linux-apfs-rw issue 137 raised the same hazard [P4]. |
| 3 | Write the new container superblock into the next descriptor slot, last. | Written earlier, it can become valid before its checkpoint is complete. |
| 4 | Flush again, or write the superblock with FUA. Only now report `fsync`, `sync` or unmount as done. | Nothing is corrupted, but a commit reported as durable is not, and step 5 becomes unsafe. |
| 5 | Release the blocks this transaction freed. | Reused earlier, they are overwritten while the checkpoint a crash returns to still references them. |

Step 5 is the minimum. A stricter writer keeps freed blocks until no checkpoint left in the ring references them, so that a fallback to an older checkpoint also finds intact data; on an 8-block descriptor ring that is three more transactions. The space manager's free queues carry an oldest-xid field but have "No overview available" (Ref p. 160). What macOS does is Unconfirmed.

Block zero need not change per transaction, because mount takes only the area locations from it. Rewrite it at clean unmount, after the last checkpoint is durable, as macOS does [F1]. It is the one metadata block written in place.

### 3. Barriers from a userspace process on Linux

| Mechanism | Kernel behaviour | Verdict |
|---|---|---|
| `fsync` or `fdatasync` on the device descriptor | `blkdev_fsync` writes and waits for the device's dirty page-cache pages, then always calls `blkdev_issue_flush`; "not supported" counts as success. Identical at v6.12, v6.18, v7.3 and v7.4-rc4 [K2]. | The barrier to use. |
| `O_DIRECT` write | Completion means the device accepted it, not that it is durable. The kernel invalidates cached pages over the range before and after the write [K2]. | Use for all writes. |
| `O_DSYNC` or `RWF_DSYNC` on a direct write | Sets FUA when the device supports it; otherwise, at v7.4-rc4, the write is followed by a flush [K2]. | Fits the superblock write: one FUA write replaces the second flush. |
| `sync_file_range` | "does not flush disk write caches and thus does not provide any data integrity" [M1]. | Not a barrier. |
| io_uring | Its fsync reaches the same function; asynchronous `DSYNC` writes always carry FUA, emulated if needed [K2]. | Optional batching. Unmeasured for device writes. |
| Device with no write cache reported | The block layer strips flush and FUA flags and completes an empty flush at once [K4]. | No flush reaches the device; see section 4. |

`O_EXCL` on a block device makes other exclusive opens and kernel mounts fail with `EBUSY` [M1][K3], which stops a second driver, such as a kernel module started by a desktop auto-mounter, from mounting the partition. Plain opens still succeed: blkid can read, and another root process can write. Blocking other writers is reserved for in-kernel mounts [K3]. A writing russet should hold `O_EXCL` wherever the mount is not `fuseblk`.

Buffered and direct I/O on one device share one page cache. A direct write invalidates the cached pages it covers, so russet's buffered small reads then fetch fresh blocks [K2]. The manual advises against mixing the two but says the kernel handles coherency [M1]. Inference: make every write direct. APFS blocks are 4 KiB, so alignment is free, and a failed write is reported by the call that issued it. The larger stale-cache risk is russet's own node cache, keyed by physical address on the assumption that a block never changes.

### 4. Devices that lie or disappear

- Zheng and others cut power to 15 SSDs from five vendors more than 3,000 times: 13 lost data or worse, with "bit corruption, shorn writes, unserializable writes, metadata corruption, and total device failure" [P2].
- In 2022 an Apple engineer tested four NVMe SSDs; half lost data that had been flushed before the power cut, one of them "40% of the time" [A6].
- USB mass storage (Bulk-Only), at v7.4-rc4: `usb-storage` tells the SCSI disk driver to skip the caching mode page for every disk, so the driver asks for all mode pages. When that does not reveal the cache type it logs "Assuming drive cache: write through" and clears the write-cache feature, unless the device has one of two quirk flags, which `unusual_devs.h` sets on two devices each [K5]. With the feature clear, `fsync` on the device sends no SYNCHRONIZE CACHE [K4]. Root can override through the disk's `cache_type` attribute, which accepts "temporary write back" [K5].
- UAS reads the caching page normally. FUA is disabled by quirk for seven JMicron bridge entries [K5].
- That bridges accept a flush and ignore it is asserted by Apple: "Certain FireWire drives have also been known to ignore the request" [A2], and an Apple engineer wrote in October 2026 that the problem "is definitely NOT limited to FireWire and is in fact still with us today" [A4]. For current USB bridges we found no measurement: Unconfirmed.

A writer can keep the order of section 2, warn at mount when the disk's `queue/write_cache` reads "write through", commit soon after writing stops, and treat a failed write or flush as fatal, since the device state is then unknown. It cannot detect a device that acknowledges a flush it did not perform, and file data has no checksum to reveal a torn block. Pulling the cable of a bus-powered SSD is a power cut.

### 5. Unmount and "safe to unplug"

| | Plain `fuse` (russet today) | `fuseblk` |
|---|---|---|
| `FUSE_DESTROY` | Never sent: the kernel sends it only when the mount type set `destroy`, which `fuseblk` and virtiofs do [K6]. | Sent from `kill_sb`, synchronously, before the kernel releases the device [K6]. |
| `umount` returns | When the kernel has torn the connection down. The server learns of it afterwards and runs its own clean-up. | After the server replies to `FUSE_DESTROY`. |
| `sync`, `syncfs` | No request at v6.12 to v7.3 [K6]. From 7.4-rc, `FUSE_SYNCFS` if the server sets `FUSE_HAS_SYNCFS` and `/dev/fuse` was opened with `CAP_SYS_ADMIN` in the initial user namespace [C1]. | `FUSE_SYNCFS` since 6.18 [C2]; none at v6.12 to v6.17 [K6]. |
| Who may mount | Any user, through `fusermount3`. | `CAP_SYS_ADMIN` in the initial namespace; `fusermount3` refuses `blkdev` to non-root ("option blkdev is privileged") [U1]. |
| Device hold | None by the kernel. | The kernel opens the device exclusively [L1]. |

Evidence for the plain-mount gap: "umount(3) returns before op_destroy is even called in fuse2fs", so "the age old advice that it's safe to yank a USB stick after unmount returns is not actually true for fuse2fs" [L1]. A Debian user hit the same thing and worked round it with `sleep 30` [L3].

`fuseblk` has costs:

- The server cannot hold `O_EXCL` itself and must open the device before the mount [L1], as ntfs-3g does [U3].
- With `CONFIG_BLK_DEV_WRITE_MOUNTED=n` "this won't even work" [L1]: the mount opens the device with writers blocked [K3].
- A lazy unmount still returns at once, and russet's parent process unmounts lazily today (DESIGN.md).
- Image files need a loop device.
- `FUSE_RELEASE` has been asynchronous on `fuseblk` since 6.18 [C3], and queued releases can be aborted before `FUSE_DESTROY`. A patch to drain them was posted in October 2025 [L2]; no such step is in `inode.c` or `dev.c` at v7.4-rc4 [K6]. Durability must not depend on `RELEASE`.
- Where an administrator sets `fs.fuse.max_request_timeout`, a server slow to answer has its connection aborted [K11], so the final commit must be short.

fuser 0.19.0, the release in russet's `Cargo.lock`, loses the guarantee as written: on `FUSE_DESTROY` its session loop replies first, leaves the loop, and runs `Filesystem::destroy` afterwards [U2]. fuser's main branch, read on 2026-11-24, runs `destroy` before it replies, so a release after 0.19.0 should carry the fix. libfuse runs the destroy handler and then replies [U1]. fuser's documentation says a mount it makes is neither `fuseblk` nor virtiofs, and it has a `syncfs` method but no `FUSE_HAS_SYNCFS` flag [U2]. russet's parent would make the mount and hand the descriptor over with `Session::from_fd`.

What the kernel delivers otherwise, at v7.4-rc4 [K7][K8]:

- `fsync` on a file: dirty pages are written and waited for, then `FUSE_FSYNC` with the datasync flag. On a directory: `FUSE_FSYNCDIR`. A server that answers `ENOSYS` is never asked again, and every later `fsync` succeeds.
- `close`: `FUSE_FLUSH`, synchronous, its error returned to `close`. `FUSE_RELEASE` is asynchronous and its result ignored; a server that declines `open`, as russet does, receives none.
- Server death (SIGKILL, OOM): the connection aborts. In write-through mode the loss is the server's uncommitted transaction. With the writeback cache, dirty pages not yet sent are lost too, after `write` reported success.

Other block-device FUSE filesystems: ntfs-3g always uses `fuseblk` for block devices, answers both `fsync` calls by syncing the whole device, and closes the volume in `destroy` [U3]; exfat-fuse flushes all nodes and then the device [U4]. Fedora bug 790666 reports NTFS volumes left dirty at shutdown, and the ntfs-3g maintainer replied "(Note : umount does not wait, this is intentional)" [B1]. systemd's shutdown kills remaining processes, exempting only root-storage daemons [B2]; whether it unmounts a FUSE mount before killing a server started from a user session is Unconfirmed.

Inference for russet. Mounted by root on a block device: use `fuseblk`, made by the parent before the server confines itself. Mounted by a non-root user or on an image file: `umount` cannot wait, so provide a `russet unmount` that returns only when the server has committed and exited, and commit when writing goes idle. On `SIGTERM`, commit before asking the parent to unmount.

### 6. `fsync` semantics to offer

Linux applications expect `fsync` to make one file's data and metadata durable, including a cache flush; the directory entry of a new file needs "an explicit fsync() on a file descriptor for the directory" [M1]. The reference documents no log, so the cheapest durable unit APFS has is a whole-container checkpoint, which delivers more than either call asks.

| Option | Correct? | Cost |
|---|---|---|
| Checkpoint on every `fsync` | Yes | Two flushes, the copied tree paths and at least six or seven checkpoint blocks [F1] per call. linux-apfs-rw works this way (note 03); after its flush fix the reporter measured `fsync` at 0.9 ms against 0.17 ms in a VM, and the maintainer called it "a huge hit to performance" [P4]. |
| Group commit: `fsync` waits for the next checkpoint; a short window lets concurrent callers share it; a periodic timer bounds loss for everything else | Yes | The same per commit, shared by concurrent callers. A single-threaded `fsync` loop gains nothing. |
| Data-only flush, no checkpoint | Only for `fdatasync` of an in-place overwrite | One flush. Data in newly allocated blocks is unreachable after a crash without its metadata. |

btrfs avoids the full commit with a tree log that "stores changes without the need of a full filesystem sync" and is replayed at mount; its periodic commit defaults to 30 seconds [D1]. ZFS has an intent log that "satisfies POSIX requirements for synchronous transactions" and commits at least every 5 seconds [D2]. Filesystems without a log sync everything, as ntfs-3g, exfat-fuse and linux-apfs-rw do. A private log is closed to us, because macOS would not replay it. We recommend group commit, with `fsync`, `fsyncdir`, `syncfs` and `destroy` waiting on the same checkpoint.

## B. The FUSE write path

### 7. Write modes

At v7.4-rc4 [K7][K9][K10].

| | Write-through (default) | `FOPEN_DIRECT_IO` | Writeback cache |
|---|---|---|---|
| Where `write` goes | To the server, synchronously; cached pages updated | To the server, synchronously; no page cache | Page cache only; sent later by the flusher, `fsync`, `close` or `munmap` |
| Size, mtime | Server sets them. The kernel raises its size and drops cached attributes after each write, so the next `stat` asks again whatever the lifetime | Same | The kernel owns size, mtime and ctime of regular files, ignores the server's values and sends times by `SETATTR` |
| Shared `mmap` writes | Supported; mapped pages are written back asynchronously even in this mode | Refused unless `FUSE_DIRECT_IO_ALLOW_MMAP` (protocol 7.39) | Supported |
| Requests for one file | One at a time, in order, under the exclusive inode lock | One at a time; in parallel for non-extending writes if the server sets `FOPEN_PARALLEL_DIRECT_WRITES` | Several in flight, in any order, without caller credentials |
| `READ` caused by writes | None | None | Yes, for partial pages, even on a write-only descriptor |
| Errors | Returned by `write` | Returned by `write` | Recorded on the mapping; returned by a later `fsync` or `close` |

A request carries at most the smaller of `max_write` and `max_pages`: 32 pages by default, 256 (1 MiB) negotiable, more through `fs.fuse.max_pages_limit` since 6.13 (note 03). Large folios, enabled in 7.4-rc1, are capped to fit one request; the commit reports write-through writes "neutral" [C6].

Other operations:

- `FUSE_PARALLEL_DIROPS` covers lookups and listings only.
- `FUSE_ATOMIC_O_TRUNC`: the kernel passes `O_TRUNC` in `OPEN` and skips the `SETATTR`. A server that declines `OPEN` then never hears of the truncation, while the kernel sets its size to zero [K7][K8]. Inference: russet must not negotiate this flag. fuser does not set it by default [U2].
- `fallocate` reaches the server with keep-size, punch-hole and zero-range modes only. It is the only way an application can reserve space.
- `copy_file_range` reaches the server (`FUSE_COPY_FILE_RANGE`). `FICLONE` does not: FUSE's file operations have no remap hook, so reflink requests fail in the VFS (inference from the missing hook).
- `SEEK_HOLE` and `SEEK_DATA` reach the server as `FUSE_LSEEK`.
- For `O_APPEND` the kernel computes the offset from its own size. Truncation is a `SETATTR` with a size, sent once in-flight writes have drained.

### 8. Is the writeback cache safe here?

For it: the mode "assumes that all changes to the filesystem go through the FUSE kernel module" [K10], which holds for a single writer with an exclusive device. Its cost fell in 6.16, when the per-page temporary copies went [C4]; writeback moved to iomap with finer dirty tracking in 6.17 [C5]; and large folios in 7.4 add 40–51% to sequential writes on tmpfs [C6]. Unlimited attribute lifetimes do not conflict with it.

Against it:

- Late errors. APFS allocates on every write, so `ENOSPC` is an ordinary outcome. Under writeback it arrives after `write` succeeded: the kernel records it, finishes the folio as written, and reports `ENOSPC` or `EIO` at the next `fsync` or `close` [K7]. An application that checks neither never learns.
- No reservation. FUSE has no hook that tells the server about dirty pages, so the server cannot hold space back for them.
- Server death loses dirty pages the application believes written.
- Writes arrive unordered and concurrent per file, and partial pages cause reads.
- Throttling. FUSE mounts have `strictlimit` set and a `max_ratio` of 1% of the dirty threshold, which the source comment puts at "about 1M of write buffer" on a 1 GB machine [K6][K11]. The buffer is small unless root raises it.

Recommendation: write-through first; revisit writeback once measured. It rests on the late-error and reservation points, which are properties of the kernel code, and on the unmeasured expectation that 1 MiB write-through requests carry large files well. Writeback pays where applications write in small pieces: in 2017, 4 KiB sequential writes lost 9–26% without it and nothing with it [P1].

### 9. Cache lifetimes once the volume is writable

The kernel adjusts its caches for operations it performs itself: writes update size and drop cached attributes; create, unlink and rename drop the directory's attributes, bump its version and expire the entries involved [K7][K8]. So these can stay unlimited: attribute lifetimes, positive entries for the exact spelling used, cached symlink targets, file pages across opens, and directory listings.

These must change (inference):

- Name aliases. The kernel compares names byte for byte, and FUSE has no case-folding hooks at v7.4-rc4 [K8]. On a case-insensitive volume, creating `foo` leaves a cached negative `FOO`, and removing `foo` leaves a cached positive `FOO`. Normalisation variants behave the same on every volume, because russet's lookup ignores normalisation. Negative entries must get a zero lifetime. Positive aliases need a finite lifetime, or explicit invalidation of each spelling the server has answered. This needs a test.
- russet's own caches of nodes, translations and extent lists become mutable state tied to the transaction.
- A copy that shares extents changes the block count of the source file, which the kernel does not learn.

Snapshot mounts stay immutable and keep today's settings.

### 10. Permissions and the sandbox

The server must open the device read-write before it confines itself, which needs root or the group that owns the node. After that nothing more is required: Landlock checks access "during open(2), but not during the subsequent read(2) and write(2) calls", and its device-ioctl right "only applies to *newly opened* device files" [K12]. Reads, writes and `fsync` on a descriptor need no capability. The confinement is as tight as before, but a parser bug can now damage the one device where before it could only read it.

Three things need root before confinement: the `fuseblk` mount, the `/dev/fuse` open that qualifies for `FUSE_HAS_SYNCFS`, and raising the mount's `max_ratio`. A non-root mount gets none of them, and the user should be told that its unmount does not wait.

With `default_permissions` the kernel enforces the modes and owners the server reports. Showing every file as the mounter leaves `chown` with nothing sensible to store and forces a choice of stored owner for new files; `--owner disk` can store the caller's ids, which fuser 0.19.0 passes to create calls [U2]. This is a design decision.

## C. Performance to expect

### 11. Published figures

| Source | Workload and hardware | Number | Caveat |
|---|---|---|---|
| Vangoor et al. [P1] | Filebench, pass-through server over ext4, kernel 4.1, SATA SSD and HDD | Sequential write, one thread: 4 KiB requests without writeback −26.2% (HDD), −9.0% (SSD) against ext4; with writeback and 128 KiB requests within 0.4%. Random 4 KiB writes on SSD with writeback: −27.0%. Creating 4 million 4 KiB files: −57% to −83.3% with one thread | 2015 kernel; server does no allocation |
| Koong [C4] | fio, two jobs, sequential writes, `passthrough_ll` over tmpfs, writeback | 1 KiB: 351 to 341 MiB/s; 4 KiB: 1,818 to 2,246; 1 MiB: 1,851 to 2,685 | Memory-backed |
| Koong [C6] | fio, one job, `passthrough_hp`, writeback | tmpfs, sequential 1 MiB: 1,462 to 2,208 MiB/s. XFS on NVMe: 694 to 833 MiB/s, "device-bandwidth bound", system CPU "roughly halved" | Pass-through server |
| Schubert [L4] | FUSE over io_uring, RFC v2, 32-core Xeon | Creates per second, one thread: 3,944 to 10,121. No write throughput is given | Pre-merge code |
| Wong, via LWN [L5] | fuse2fs | Streaming page-cache reads and writes 60–90 MB/s on plain FUSE; 2–2.5 GB/s with fuse-iomap, which is not merged | Single-threaded server |
| exfat-fuse [P3] | fio in a VM, kernel 4.14, NVMe | Sequential write 1,464 MB/s against 1,832 for a kernel driver; random write 1.6 against 1,885 | Old kernel, vendor README |
| ntfs-3g (note 03) | Compile Bench, 2020 | Initial create 39 MB/s against 215 for Paragon's kernel driver | One user's run |

For ntfs-3g's `big_writes` we found the manual's description (requests of up to 128 KiB where the default was 4 KiB) [U3] and no figure. Apart from the fuse2fs line, we found no 2025–2026 write benchmark of a FUSE server that owns its format on a block device.

### 12. Costs specific to APFS, and what to expect

- Per changed file: a new copy of each tree node from leaf to root, an object-map update per moved node, and extent-reference and space-manager updates. Nodes shared by several changes are copied once per transaction, so the cost per file falls as transactions grow (inference). macOS batches heavily [F1].
- Per commit: six or seven checkpoint blocks on our small images [F1], and two flushes. No source says how many blocks macOS writes in total for a small transaction: Unconfirmed.
- AES-XTS: published per-core figures are for decryption, 4–12 GB/s (note 03); russet decrypts at 7.5 GiB/s on the project's Linux box. Encryption speed is Unconfirmed; we expect it equal (inference).
- Fletcher-64 covers metadata only, so it does not bound data throughput. We found no published figure for it: Unconfirmed.
- Flush latency decides everything that waits on commits, and it is a property of the device.

Expectation, all inference, for write-through with 1 MiB requests:

| Workload | NVMe | USB SSD |
|---|---|---|
| Large sequential writes | 1–2 GiB/s plain, somewhat less encrypted. One request is in flight per file, so each mebibyte pays a copy, a round trip, the cipher and the device write in series; reads reach 4,348 MiB/s with several in flight. | Device-bound. |
| Many small files | Low thousands of files per second per writing thread: a create costs about four round trips at tens of microseconds each (note 03), before any allocator work. | The same, if commits are batched. |
| `fsync` after every file | One checkpoint per call: of the order of a thousand per second where flushes are fast, on the weak evidence of [P4]. | Unknown; set by the bridge and drive. A disk reported as "write through" looks fast because nothing is flushed. |

What to measure first, on the project's Linux box, writing only into a scratch image:

1. Transport ceiling: a server that discards writes, fio sequential at 1 MiB and 4 KiB, one file and eight, write-through and writeback, on 6.12, 7.3 and 7.4-rc.
2. Device path: direct 1 MiB writes with and without encryption.
3. Flush latency: `fdatasync` on the device and a `RWF_DSYNC` write, on NVMe, a loop device and a USB SSD under both USB drivers, recording the reported cache type.
4. Commit cost: k scattered 4 KiB blocks plus the checkpoint blocks and two flushes, as commits per second against k.
5. Requests and time per small file, against the discarding server.
6. Crash tests with dm-log-writes at every flush boundary, as in [P4].
7. Whether `umount` on `fuseblk` blocks while the server sleeps in its destroy handler.

## What a FUSE server must do to keep APFS's crash promise

1. Write new data and metadata only to blocks free in the last durable checkpoint.
2. Flush, write the container superblock last, then flush again or use FUA.
3. Reuse freed blocks only after the checkpoint that freed them is durable.
4. Report `fsync`, `fsyncdir`, `syncfs`, unmount and exit as done only after step 2 returns.
5. Use direct writes and `fsync` on the device descriptor; never `sync_file_range`.
6. Treat a failed write or flush as fatal and stop writing.
7. Hold the device exclusively: `fuseblk`, or `O_EXCL` on a plain mount.
8. Implement `fsync`, `fsyncdir` and `flush`; never answer `ENOSYS`.
9. Make unmount wait: `fuseblk` with the reply to `FUSE_DESTROY` sent after the last commit, or a `russet unmount` that waits for the server to exit.
10. Commit on a timer and when writing goes idle; commit on `SIGTERM` before unmounting.
11. Warn when the device reports no write cache or the mount cannot wait.
12. Rewrite block zero only at clean unmount.
13. Do not negotiate `FUSE_ATOMIC_O_TRUNC` while declining `open`.
14. Give negative entries a zero lifetime on a writable mount.

## Recommended write mode

Write-through, 1 MiB requests, no writeback cache, direct device writes, group commit behind `fsync`. Root mounts of block devices use `fuseblk`; the others use plain FUSE with an explicit unmount command and a stated weaker guarantee.

## Uncertain until measured

- Every throughput and latency expectation in section 12.
- Flush cost and honesty of USB bridges and SSDs; which bridges hide their cache from Linux.
- Whether macOS and `fsck_apfs` accept our commit order, our block-reuse rule and a stale block zero; Apple's deferral rule for freed blocks.
- How often macOS commits unprompted, and its total writes per small transaction.
- Whether fuser can produce a `fuseblk` mount through `fusermount3`, and whether a descriptor opened by `fusermount3` qualifies for `FUSE_HAS_SYNCFS`.
- Whether queued releases can be lost before `FUSE_DESTROY` in practice on 7.4.
- Name-alias behaviour in the dentry cache on case-insensitive volumes.
- systemd's ordering of unmount and server kill for session-started mounts.
- AES-XTS encryption and Fletcher-64 throughput.

## Sources

All accessed 2026-11-24.

- [A1] Apple, *Apple File System Reference*, revision 2020-06-22. https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
- [A2] `fsync(2)` and `fcntl(2)` manual pages, macOS 27.2, read locally. No public URL.
- [A3] Apple, "Reducing disk writes". https://developer.apple.com/documentation/xcode/reducing-disk-writes
- [A4] Apple Developer Forums, "Durability of a directory entry after `rename()` on APFS", reply by a DTS engineer, October 2026. https://developer.apple.com/forums/thread/849633
- [A5] M. van der Slik, "APFS checkpoint management behaviour in macOS", University of Amsterdam, 2020-01-20. https://www.os3.nl/_media/2019-2020/courses/rp1/p08_report.pdf
- [A6] M. Tsai, "Apple SSD Benchmarks and F_FULLSYNC", 2022-02-17. https://mjtsai.com/blog/2022/02/17/apple-ssd-benchmarks-and-f_fullsync
- [F1] This repository's fixtures `plain-ci`, `plain-cs`, `enc-new`, `enc-rolled`, `compressed` and `multi` (`fixtures/out`), read as bytes: the checkpoint fields of each container superblock in the descriptor area, at the offsets given in [A1] pp. 27–31.
- [K1] The Linux Kernel Archives, release list. https://www.kernel.org/
- [K2] `block/fops.c` at v7.4-rc4, v7.3, v6.18 and v6.12. https://github.com/torvalds/linux/blob/v7.4-rc4/block/fops.c
- [K3] `block/bdev.c`, `include/linux/blkdev.h`, `fs/super.c` and `block/Kconfig` at v7.4-rc4. https://github.com/torvalds/linux/blob/v7.4-rc4/block/bdev.c
- [K4] `block/blk-core.c`, `block/blk-flush.c` and `Documentation/block/writeback_cache_control.rst` at v7.4-rc4. https://github.com/torvalds/linux/blob/v7.4-rc4/block/blk-core.c
- [K5] `drivers/usb/storage/scsiglue.c`, `uas.c`, `unusual_devs.h`, `unusual_uas.h` and `drivers/scsi/sd.c` at v7.4-rc4. https://github.com/torvalds/linux/blob/v7.4-rc4/drivers/usb/storage/scsiglue.c
- [K6] `fs/fuse/inode.c` and `fs/fuse/dev.c` at v7.4-rc4; `inode.c` and `file.c` at every release tag from v6.12 to v7.3. https://github.com/torvalds/linux/blob/v7.4-rc4/fs/fuse/inode.c
- [K7] `fs/fuse/file.c` at v7.4-rc4. https://github.com/torvalds/linux/blob/v7.4-rc4/fs/fuse/file.c
- [K8] `fs/fuse/dir.c` at v7.4-rc4. https://github.com/torvalds/linux/blob/v7.4-rc4/fs/fuse/dir.c
- [K9] `include/uapi/linux/fuse.h` at v7.4-rc4 (protocol 7.47). https://github.com/torvalds/linux/blob/v7.4-rc4/include/uapi/linux/fuse.h
- [K10] `Documentation/filesystems/fuse/fuse-io.rst` at v7.4-rc4. https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/filesystems/fuse/fuse-io.rst
- [K11] `Documentation/ABI/testing/sysfs-class-bdi` and `Documentation/admin-guide/sysctl/fs.rst` at v7.4-rc4. https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/admin-guide/sysctl/fs.rst
- [K12] `Documentation/userspace-api/landlock.rst` and `block/ioctl.c` at v7.4-rc4. https://github.com/torvalds/linux/blob/v7.4-rc4/Documentation/userspace-api/landlock.rst
- [C1] Commit `989db66818a4`, "fuse: allow FUSE_SYNCFS for privileged userspace servers". https://github.com/torvalds/linux/commit/989db66818a4
- [C2] Commit `d3906d8f3cee`, "fuse: enable FUSE_SYNCFS for all fuseblk servers". https://github.com/torvalds/linux/commit/d3906d8f3cee
- [C3] Commit `26e5c67deb2e`, "fuse: fix livelock in synchronous file put from fuseblk workers". https://github.com/torvalds/linux/commit/26e5c67deb2e
- [C4] Commit `0c58a97f919c`, "fuse: remove tmp folio for writebacks and internal rb tree". https://github.com/torvalds/linux/commit/0c58a97f919c
- [C5] Commits `a4c9ab1d4975`, "fuse: use iomap for buffered writes", and `ef7e7cbb323f`, "fuse: use iomap for writeback". https://github.com/torvalds/linux/commit/ef7e7cbb323f
- [C6] Commit `b46e09667411`, "fuse: enable large folios". https://github.com/torvalds/linux/commit/b46e0966741143366b5e9aafd3e85e297fd2f365
- [M1] Linux man-pages: `open(2)`, `fsync(2)`, `sync_file_range(2)`. https://man7.org/linux/man-pages/man2/open.2.html
- [L1] D. Wong, "[PATCHSET 4/6] fuse2fs: use fuseblk mode", 2025-05-21. https://lists.openwall.net/linux-ext4/2025/05/21/18
- [L2] D. Wong, "[PATCH 1/5] fuse: flush pending fuse events before aborting the connection", 2025-10-28. https://lists.openwall.net/linux-ext4/2025/10/29/22
- [L3] debian-user, "How to know when a fuse filesystem is properly unmounted", 2025-05-19. https://lists.debian.org/debian-user/2025/05/msg00343.html
- [L4] LWN copy of B. Schubert, "fuse: fuse-over-io-uring", RFC v2, 2024-05-29. https://lwn.net/Articles/976031/
- [L5] J. Corbet, "Toward fast, containerized, user-space filesystems", LWN, 2025-11-06. https://lwn.net/Articles/1044432/
- [U1] libfuse, master branch (3.19.0-rc0): `util/fusermount.c`, `lib/fuse_lowlevel.c`. https://github.com/libfuse/libfuse/blob/master/util/fusermount.c
- [U2] fuser 0.19.0 (2026-11-20): `src/session.rs`, `src/lib.rs`, `src/ll/flags/init_flags.rs`, `CHANGELOG.md`. https://crates.io/crates/fuser/0.19.0
- [U3] ntfs-3g, `edge` branch: `src/ntfs-3g.c`, `libntfs-3g/unix_io.c`, `src/ntfs-3g.8.in`. https://github.com/tuxera/ntfs-3g/blob/edge/src/ntfs-3g.c
- [U4] exfat (FUSE), master branch: `fuse/main.c`, `libexfat/io.c`. https://github.com/relan/exfat/blob/master/fuse/main.c
- [B1] Red Hat Bugzilla 790666, "NTFS partitions don't unmount cleanly on shutdown", 2012. https://bugzilla.redhat.com/show_bug.cgi?id=790666
- [B2] systemd, "systemd and Storage Daemons for the Root File System". https://systemd.io/ROOT_STORAGE_DAEMONS/
- [P1] Vangoor, Tarasov and Zadok, "To FUSE or Not to FUSE", FAST 2017, Table 3. https://www.usenix.org/system/files/conference/fast17/fast17-vangoor.pdf
- [P2] Zheng, Tucek, Qin and Lillibridge, "Understanding the Robustness of SSDs under Power Fault", FAST 2013. https://www.usenix.org/system/files/conference/fast13/fast13-final80.pdf
- [P3] arter97/exfat-linux README, benchmark tables. https://github.com/arter97/exfat-linux
- [P4] linux-apfs-rw issue 137, "fsync and umount never flush the disk's write cache", discussion text, November 2026. https://github.com/linux-apfs/linux-apfs-rw/issues/137
- [D1] btrfs documentation, `btrfs(5)` mount options `commit` and `treelog`. https://btrfs.readthedocs.io/en/latest/btrfs-man5.html
- [D2] OpenZFS documentation, `zpoolconcepts(7)` "Intent Log" and `zfs(4)` `zfs_txg_timeout`. https://openzfs.github.io/openzfs-docs/man/master/7/zpoolconcepts.7.html
- Notes 03 and 04, `README.md` and `DESIGN.md` of this repository, for figures cited as "note 03", "note 04" and "DESIGN.md".
