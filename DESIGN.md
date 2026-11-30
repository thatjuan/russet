# Design

A read-only driver for Apple File System volumes on Linux, written in Rust, licensed MIT. It runs in userspace on FUSE and unlocks software-encrypted volumes with a password or a personal recovery key. The format parser, key handling and compression codecs are libraries; the FUSE server is one front end on top of them.

The findings behind each choice are in [research/REPORT.md](research/REPORT.md) and [research/notes/](research/notes/). This document says what to build.

The project is named **russet**: binary `russet`, crates `russet-*`, repository `thatjuan/russet`. "APFS" appears only in descriptions, as in "reads APFS volumes".

## Scope of the first version

In:

- Read-only mount of a container on a block device, a partition or a raw image file, choosing the volume by name or index and optionally a snapshot.
- Unencrypted volumes, and software-encrypted volumes unlocked with a password or a personal recovery key.
- The four transparent-compression codecs (zlib, LZVN, LZFSE, LZBITMAP), stored inline or in the resource fork.
- Extended attributes, resource forks, hard links, symlinks, sparse files, clones, case-insensitive and normalisation-insensitive names.
- Sealed system volumes, read without hash verification.

Out: Fusion drives, institutional and iCloud recovery keys, encrypted disk-image wrappers (`encrcdsa`, sparsebundles), hash verification of sealed volumes, a kernel module, desktop auto-mount.

Volumes the driver cannot read are refused with the reason; see [Errors and refusals](#errors-and-refusals).

Writing is designed separately, in [docs/WRITE-DESIGN.md](docs/WRITE-DESIGN.md): an explicit read-write mount, built in steps from create-only upwards, each proven against macOS before the next. Until it is built, every mount is read-only.

## Keeping the code MIT

Every other Linux reader that unlocks a volume is under a copyleft licence. None of their code or structure may enter this repository. The rule separates the people who read those sources from the people who write ours.

**May be read and, where the licence allows, ported with its notice kept**

- Apple's *Apple File System Reference* (2020-06-22), for facts about the format. Do not paste its text or struct listings; write our own definitions from the field tables.
- `research/notes/` and `docs/format/` in this repository.
- Our own fixtures, inspected as bytes. This is the primary source wherever the reference is silent or wrong.
- Apple's lzfse, which includes the LZVN decoder (BSD-3-Clause).
- libzbitmap, under its MIT option.
- go-apfs-v2 (MIT), hashcat's APFS module and `apfs2hashcat.py` (MIT), libarchive (BSD-2-Clause, for the zlib resource-fork layout).
- go-apfs (Apache-2.0): read for facts, do not port.

**May be read for facts only, never ported or pasted**

- go-apfs-v2's image writer. Its README says the writer began as a study of a GPL tool; the rest of go-apfs-v2 stays portable under MIT.
- Apple's XNU source (APSL-2.0), for how the kernel treats a volume.
- The message strings in macOS's `fsck_apfs` binary, as a list of what that tool checks.
- J. T. Sylve's "APFS Internals" prose series.

A fact from these is written up in our own prose in `docs/format/`, and code is written from that page.

**Must not be opened, fetched, searched or quoted by anyone writing code here**

linux-apfs-rw, apfsprogs, apfs-fuse and its forks, libfsapfs, dissect.apfs, The Sleuth Kit, drat, 7-Zip, Paragon's SDK.

**How a gap gets filled.** An implementer who needs a fact the allowed sources do not give opens an issue labelled `format-question`, stating the question and what the fixtures show. A separate research session, which may read anything, answers by adding prose and tables to `docs/format/`, never code. The implementer works from that page.

**Other rules**

- Running any tool as a program is fine: `fsck_apfs`, apfs-fuse, the kernel module and others serve as test oracles and benchmark baselines.
- Each pull request names the sources it used.
- Ported files keep their original copyright notice, and `THIRD-PARTY-NOTICES.md` lists them.
- Write code from the format description. Do not reproduce another implementation from memory.

`AGENTS.md` at the repository root carries these rules so that every coding agent sees them.

## Crates

One Cargo workspace.

| Crate | Kind | Holds |
|---|---|---|
| `russet-core` | library | Block device access, on-disk types, checksums, checkpoints, object maps, B-trees, the catalog, file data mapping, caches, keybags and unlock, AES-XTS, transparent compression, and the invariant checker the writer runs before a commit ([docs/format/checker.md](docs/format/checker.md)). No FUSE types. Builds on Linux and macOS. |
| `russet-codecs` | library | LZVN, LZFSE and LZBITMAP decoders and a zlib wrapper. Bytes in, bytes out; no knowledge of the file system. |
| `russet-write` | library | The writer, built step by step from [docs/WRITE-DESIGN.md](docs/WRITE-DESIGN.md). So far, the device layers it writes through: the guard, the recording device and the dry-run device. Nothing in the read-only path depends on it. |
| `russet-model` | library, test support | The expected contents of a volume after a sequence of operations, the one-line operation language and its seeded generator, and manifests read and written as `fixtures/manifest.py` writes them. It does not depend on the writer, and keeps only `clippy::all`, as the binaries do. |
| `russet` | binary | The command line and the FUSE server. Linux only. |
| `xtask` | binary, not shipped | Developer commands: fixture checks, running tests on spider, benchmarks. |

`russet-core` and `russet-codecs` carry `#![forbid(unsafe_code)]` and deny the Clippy lints `indexing_slicing`, `unwrap_used`, `expect_used`, `panic` and `arithmetic_side_effects`. Every byte from the disk is hostile: a corrupt image must produce an error, never a panic, an out-of-bounds read or an unbounded allocation.

Main dependencies, all MIT or Apache-2.0 or BSD: `zerocopy` (on-disk structs), `fuser` (FUSE), `aes`, `aes-kw`, `pbkdf2`, `sha2`, `hmac`, `zeroize`, `crc32c`, `unicode-normalization`, `quick_cache`, `rayon`, `zlib-rs`, `lzfse_rust`, `clap`, `thiserror`.

Everything is synchronous. Each FUSE worker thread handles one request to completion with blocking reads; there is no async runtime.

## The reader

### Device

```rust
pub trait BlockDevice: Send + Sync {
    /// Fills `buf` from `offset`. Both are multiples of 4096 and `buf` is 4096-aligned.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn len(&self) -> u64;
}
```

`FileDevice` uses `pread`, which is safe to call from many threads, on two descriptors of the device. Reads of 128 KiB or more use one opened with `O_DIRECT`, so the kernel does not cache a file's bytes twice, once encrypted under the block device and once decrypted under the mount. Smaller reads, which are metadata nodes, small files and random 4 KiB reads, use a buffered one: the device's read-ahead then brings in the neighbouring blocks they usually want next. Measured on spider, all-direct reads left a cold tree walk waiting on one 4 KiB node read at a time and small files at the device's random-read latency; all-buffered reads cost four times the CPU on large files. Where the file system refuses `O_DIRECT`, every read is buffered. `MemDevice` holds an image in memory for tests and fuzzing.

`WritableDevice`, beside `BlockDevice`, adds `write_at` and `flush` under the same alignment contract. Only `FileDevice::open_rw` gives a writable `FileDevice`, so a device opened by `open` cannot be written. It holds the device exclusively (`O_EXCL` on a block device, an exclusive `flock` on an image file), writes through the `O_DIRECT` descriptor where there is one, and flushes with `fdatasync`. A failed write or flush leaves it failed: every later write and flush returns an error. `MemDevice` is writable too.

When the device starts with a GPT, the opener finds the partition whose type is `7C3457EF-0000-11AA-AA11-00306543ECAC` and reads the container from there. A device that starts with a container (`NXSB` at byte 32) is used as is.

### Objects and checkpoints

Every metadata block begins with a 32-byte object header: a Fletcher-64 checksum, an object identifier, a transaction identifier (xid), a type and a subtype. The reader verifies the checksum of every metadata block it loads, once, before the block enters a cache.

Opening a container:

1. Read block 0 for the block size and the location of the checkpoint descriptor area.
2. Scan the descriptor area. Among the container superblocks with a valid checksum, take the one with the highest xid whose checkpoint is complete. If the newest is damaged, fall back to the one before it.
3. From that superblock take the container object map, the volume list (`nx_fs_oid`) and the keybag location.

A descriptor or data area that is not contiguous is refused in the first version. The space manager and reaper are not read, except for the free count of `statfs`: the space manager's free blocks of the main device plus the blocks in its main free queue, which macOS also reports as not allocated. The space manager is an ephemeral object, found through the mapping blocks of the checkpoint in use.

### B-trees

One generic B-tree reader serves the object maps, the catalog, the snapshot metadata tree and the file-extent tree of sealed volumes.

- A node is decoded once into a `Node`: the verified bytes plus a validated table of contents, so that every later key and value access is a bounds-checked slice with no re-parsing.
- Nodes may span several blocks, have fixed-size or variable-size entries, and on sealed volumes carry a hash beside each child pointer, which is skipped.
- Lookups are a binary search per level with a comparator supplied by the tree's user. A cursor iterates a key range across leaves.
- Child pointers are physical addresses in object maps and virtual identifiers elsewhere; a resolver passed to the tree turns an identifier into an address.

### Object maps

An object map translates a virtual object identifier to a physical address: the entry with the given identifier and the greatest xid not above the mount's xid. Each entry also says whether the object is encrypted. The container's map locates volume superblocks; each volume's map locates its catalog nodes.

### Catalog

The catalog (file-system tree) holds every record of a volume, keyed by object identifier and record type. The reader decodes inodes, directory entries, extended attributes, data-stream extents, sibling links and crypto-state records.

- **Names.** Directory entries are keyed by a hash of the name. Lookup normalises the name to NFD, folds case when the volume is case-insensitive, hashes the code points with CRC-32C, seeks to the hash and compares candidates. Volumes without hashed keys compare names directly.
- **Inode numbers.** The inode identifier on disk is the inode number shown to Linux, except that the root directory (2 on disk) is FUSE's node 1. A read-only volume never reuses identifiers, so the mapping needs no table.
- **Hard links** are directory entries that name the same inode. **Symlinks** keep their target in an extended attribute.
- **Extended attributes** are embedded in the record or stored as a data stream. The resource fork is the attribute `com.apple.ResourceFork`.

### File data

A file's data stream is a run of extent records: logical offset, length, physical block and `crypto_id`. A physical block of zero is a hole. Clones share extents and need nothing special when reading. On a sealed volume the extents live in a separate file-extent tree and are plaintext.

`russet-core` exposes two calls. `read` fills a buffer with file bytes. `map` returns the physical layout:

```rust
pub enum Mapping {
    Hole { len: u64 },
    Data { device_offset: u64, len: u64, tweak: Option<u64> },
}
```

`read` is built on `map`. `map` is also the seam for a later front end that lets the kernel do the device reads (fuse-iomap, or a kernel module): such a front end needs the mappings and the volume key and nothing else from this library. That front end is not built now.

### Snapshots and volume choice

A volume is chosen by name or by its index in the container. The command line tries a name first and then an index; with no `--volume`, a container of one volume opens that one, and a container of several is a usage error that lists them. Two volumes of the requested name are refused as ambiguous.

A snapshot is chosen by name or xid. The volume's snapshot metadata tree holds a name record per snapshot, which gives its xid, and a metadata record keyed by that xid, which gives the physical address of the volume superblock saved when the snapshot was taken. The volume opens from that superblock, through the live volume's object map with every lookup at the snapshot's xid, so objects written later are invisible. Listing follows the name records, oldest snapshot first. A snapshot flagged dataless is refused. No fixture has a snapshot yet (`fixtures/README.md`), so this path is tested against a snapshot tree forged into `plain-cs`.

`statfs` reports the container's blocks and free blocks, the volume's used blocks from its superblock, and its files, directories, symlinks and other objects from the superblock's counters, as of the snapshot when one is open.

## Caches

A mounted volume never changes, so cached entries are never invalidated; they are only evicted for space.

| Cache | Key | Value | Default size |
|---|---|---|---|
| Nodes | physical address | decoded, verified `Node` | 256 MiB |
| Translations | object identifier and xid | physical address and flags | 262,144 entries |
| Files | inode identifier | extent list, or compression index and the fork's extents | 64 MiB |

All three are `quick_cache` caches, which are concurrent and sized by weight: a node by its size, a translation as 1, a file by the bytes it holds. Two threads that miss on the same key load it once, and a failed load is not kept. `--cache-mb N` (default 320, at least 16) splits N MiB 4 to 1 between nodes and files and scales the translation count by N / 320. Each volume's object map, catalog and file-extent tree share one node cache.

A file's extent list is loaded with one range scan the first time the file is read. A list of more than 8 MiB, or more than half a shard of the files cache under a small budget, is not kept whole: the file keeps a window of up to 4,096 extents around its last read and loads another when a read falls outside it.

Each cache counts hits, misses and evictions. `russet mount` logs them on `SIGUSR1` and, at debug level, at unmount.

The kernel does the rest. Because nothing changes, the server gives directory entries and attributes an unlimited lifetime, caches failed lookups too, and keeps file pages across opens.

## Encryption

Detail and sources: [research/notes/02-encryption.md](research/notes/02-encryption.md).

### What can be unlocked

Before prompting, the driver classifies each volume.

| On disk | Result |
|---|---|
| Volume flagged unencrypted | Mount |
| Container uses software crypto and the volume has one key for all files | Ask for the secret, unlock, mount |
| Key records carry the hardware flag, or the container does not use software crypto | Refuse: the keys are bound to one Mac's Secure Enclave |
| Encrypted volume without the one-key flag | Refuse: per-file keys |
| Encryption or decryption in progress | Refuse |

### Unlock

1. Read the container keybag at `nx_keylocker`. If the block is not already a valid keybag object, decrypt it with AES-XTS using the container UUID as both keys, then check type and checksum.
2. Find the volume's entries: its wrapped volume key (VEK), and the location of the volume keybag.
3. Read the volume keybag the same way, keyed by the volume UUID. Each unlock record holds a wrapped key-encryption key (KEK), a salt and an iteration count, inside a small DER structure.
4. For each candidate record, run PBKDF2-HMAC-SHA256 over the secret and unwrap the KEK with RFC 3394. The unwrap's integrity value is the only test of the secret.
5. Unwrap the VEK with the KEK.
6. Decrypt the root node of the catalog and verify its checksum. Only then is the volume reported as unlocked.

A password and a personal recovery key go through the same steps; the recovery key's record has a fixed UUID. Records are tried in parallel, since each costs a full PBKDF2 run of up to several hundred thousand iterations. `--user UUID` limits the attempt to one record. Institutional and iCloud records are listed by `info` and skipped.

Three points are unsettled and must be decided against volumes written by macOS 27, then recorded in `docs/format/keybag.md`: the exact layout of keybag entries on current macOS, whether passwords are normalised before the KDF, and whether a recovery key is hashed with its hyphens.

### Data

The cipher is XTS-AES-128: the 32-byte VEK is two 16-byte keys. The unit is 512 bytes whatever the block size. The tweak is the unit number as a little-endian 64-bit value: for a catalog node, its physical block number times eight plus the unit index; for file data, the extent's `crypto_id` plus the block index within the extent, times eight, plus the unit index. The tweak for file data always comes from the extent record, because `crypto_id` can differ from the physical address.

Catalog nodes are decrypted when the object map marks them encrypted. File extents are decrypted unless `crypto_id` is zero. Container metadata, object maps and volume superblocks are plaintext.

`russet-core` implements XTS over the `aes` crate, which uses AES-NI and VAES when the CPU has them, passing eight 512-byte units (4 KiB, 256 cipher blocks) to the cipher per call, because each call has a fixed cost: the VAES backend broadcasts the round keys every time. The requirement is 2 GB/s on one core of spider for 512-byte units; it runs at 7.5 GiB/s there, and several requests decrypt on several cores at once.

### Handling secrets

- The secret is read from the terminal, from a file descriptor (`--passphrase-fd`) or from a file (`--passphrase-file`). It is never accepted as a command-line argument. `--key-file` takes a raw VEK, for tests.
- Secrets, derived keys, the KEK and the VEK live in `zeroize` containers in locked memory, and core dumps are disabled.
- Nothing ever logs key material.

## Transparent compression

A compressed file has no data stream. Its content is described by the `com.apple.decmpfs` attribute: a 16-byte header with the codec type and the uncompressed size, followed either by the whole payload inline or by nothing, in which case the payload is in the resource fork as 64 KiB chunks with an offset table.

| Types | Codec | Decoder |
|---|---|---|
| 3, 4 | zlib | `zlib-rs` |
| 7, 8 | LZVN | our port of Apple's BSD-licensed decoder |
| 9, 10 | stored | copy |
| 11, 12 | LZFSE | `lzfse_rust` |
| 13, 14 | LZBITMAP | our port of libzbitmap (MIT) |

Odd types are inline; even types use the resource fork.

Reading never decompresses a whole file. A request maps to the chunks it covers; the server reads their compressed bytes with one device read, since they are adjacent in the fork, as whole pages into an aligned per-thread buffer, and decompresses them in parallel on a `rayon` pool. The pool has the CPUs the FUSE workers leave, and at least half of them: idle pool threads spin, and a pool as large as the machine beside 16 workers costs a quarter more CPU for the same speed. One core decodes LZFSE at about 0.7 GB/s and zlib at about 0.3, so parallel chunks are what keeps compressed files near device speed. The chunk index of a file is cached with the file.

The file's size is the uncompressed size from the header. `com.apple.decmpfs`, and the resource fork of a compressed file, are hidden from attribute listings, as on macOS.

## The FUSE server

The server uses `fuser` in its pure-Rust mode, with several worker threads on cloned `/dev/fuse` descriptors.

Negotiated at start:

- Requests of up to 1 MiB (`max_pages` 256).
- Parallel directory operations and asynchronous reads, so the kernel sends several read-ahead requests at once and each worker reads and decrypts on its own core.
- `readdirplus` for every listing, so listing a directory also fills the attribute cache. Without the automatic mode, which the kernel offers: in it the kernel drops to plain listings and one lookup per name after the first few hundred entries of a directory, and a cold walk of 500,000 files took 301,804 requests instead of 4,009.
- No `open` and no `opendir` round trips: the server answers them with `ENOSYS` once, and the kernel stops asking and keeps cached pages and directory listings across opens.
- Unlimited lifetimes for entries and attributes, including negative entries. Symlink targets are cached.

After the handshake the server sets the mount's read-ahead window, `/sys/class/bdi/<major:minor>/read_ahead_kb`, to 4096. The kernel starts every FUSE mount at 128 KiB whatever the server negotiates; it still sends 1 MiB requests for 1 MiB reads, but keeps only one in flight. Four in flight reach the device's sequential speed; 1 MiB of read-ahead gets 85% of it. Writing the value needs root, so an unprivileged mount prints the command instead.

A read of a plain file finds the extents under the request, reads each physical run straight into the worker thread's aligned buffer, decrypts in place when the volume is encrypted, and replies from that buffer. A file's partial last block is read whole into the same buffer, and the list of runs is a per-thread vector, so a read whose file state is cached allocates nothing. The kernel then holds the pages; the server keeps no copy.

Ownership: by default every file appears owned by the user who mounted, with the modes from disk, because user identifiers from a Mac mean nothing on another machine. Under `sudo` that is the user who ran it, since files owned by root would shut that user out of whatever the Mac kept private to its owner. `--owner=disk` shows the stored identifiers. The mount always uses `default_permissions`, `ro`, `nosuid` and `nodev`.

Extended attributes are exposed under their own names (`com.apple.quarantine`), without a `user.` prefix.

### Transports and kernel features

| Feature | Kernel | Use |
|---|---|---|
| Multi-threaded `/dev/fuse`, 1 MiB requests | 6.12 baseline | Always |
| FUSE over io_uring | 6.14, with the `fuse` module's `enable_uring` parameter on | Not used: on 7.3 it lost 6–27% on sequential, compressed and random reads even with reads handed to a pool, up to 58% without, and gained only on the directory walk ([results](bench/results/2026-11-23-uring.md)); the prototype is on the branch `thatjuan/issue-16-uring-prototype` |
| Large folios | 7.4 | Automatic in the kernel; the server only has to allow large requests |
| Zero copy over io_uring | 7.3, root only | Not planned: it needs the io_uring transport |
| Passthrough | 6.9 | Not used: it serves only regular backing files and cannot decrypt |

### After start-up

Once the device is open and the mount is made, the server needs nothing else from the system. It then sets `no_new_privs`, drops capabilities and applies a Landlock rule set that denies all file-system access. A bug in the parser is then confined to a process that can read one device.

The rules are per thread on Linux 6.12, so the main thread confines itself before it starts the FUSE workers, which inherit the rules, and each decoding thread confines itself as it starts. The workers share one `/dev/fuse` descriptor, because cloning it opens the device again. A confined server cannot unmount: as root it lacks `CAP_SYS_ADMIN`, and `no_new_privs` and Landlock keep it from running `fusermount3`. So the process forks before the unlock, and the parent, which stays unconfined and holds only the mount point, unmounts lazily when the server asks (on `SIGTERM`, `SIGINT` or `SIGHUP`), when the parent gets one of those signals, and when the server dies. Letting the kernel end the mount when the server closes `/dev/fuse` was not enough: the mount stays behind, and every access to it fails.

## Command line

```
russet info  <device>
russet mount <device> <mountpoint> [--volume NAME|N] [--snapshot NAME|XID]
             [--passphrase-fd N | --passphrase-file PATH | --key-file PATH] [--user UUID]
             [--owner mounter|disk] [--allow-other] [--threads N] [--cache-mb N] [--foreground]
russet verify <device> --manifest FILE [--volume NAME|N] [--snapshot NAME|XID]
             [--passphrase-fd N | --passphrase-file PATH | --key-file PATH] [--user UUID]
```

`info` lists the container's volumes with role, case sensitivity, encryption state, unlock records, snapshots, and for any volume that cannot be mounted, the reason. `mount` detaches once the mount is ready unless `--foreground` is given, and asks for the passphrase on the terminal when no secret option is given. `verify` reads a whole volume through the library, without FUSE, and compares it with a fixture manifest; it never prompts.

## Errors and refusals

`russet-core` returns one error type:

```rust
pub enum Error {
    Io(std::io::Error),
    Corrupt { what: &'static str, block: u64 },
    Unsupported(Unsupported),   // one variant per reason below
    Locked,
    WrongSecret { records_tried: usize },
    NotFound,
}
```

`Unsupported` has one variant per reason, each with a message a person can act on. `Volume::open` raises every one that can be judged before files are read; `russet info` shows the same reason beside a volume it cannot open.

| Variant | Raised when |
|---|---|
| `NotApfs` | no `NXSB` magic at byte 32 and no GPT partition of the APFS type |
| `NoValidCheckpoint` | no container superblock with a complete checkpoint |
| `NonContiguousCheckpoint` | the checkpoint descriptor or data area is flagged non-contiguous |
| `Fusion` | the container has the Fusion feature |
| `UnknownContainerFeature(bits)` | an incompatible container feature this version does not know |
| `UnknownVolumeFeature(bits)` | an incompatible volume feature this version does not know, on the live volume or the chosen snapshot |
| `IncompleteRestore` | the volume has the incomplete-restore feature |
| `HardwareBound` | a key record carries the hardware flag, or the container does not use software crypto |
| `PerFileKeys` | an encrypted volume without the one-key flag |
| `EncryptionInTransition` | an encryption-rolling state object is present, or the object map is flagged encrypting, decrypting or key rolling |
| `DatalessSnapshot` | the chosen snapshot is flagged dataless |
| `AmbiguousName(name)` | two volumes have the requested name |
| `CompressionType(n)` | a decmpfs type this version does not decode; at read time, for that file only |
| `LargeAttribute(bytes)` | an attribute too large for `Volume::xattr`, which `Volume::xattr_read` reads instead; at read time |

The message for `HardwareBound` is: "this volume's keys are held by the Secure Enclave of the Mac that created it and cannot be unlocked on another machine".

At run time, a corrupt object fails only the request that touched it, with `EIO` and one rate-limited log line that gives the block address. A compression type the driver does not know yields `EIO` on read while the file still lists with its size. A sealed volume opens with one notice, from `Volume::notice`, that hashes are not checked; `mount` and `verify` print it once.

Exit codes: 2 for usage, among them a volume or snapshot that is not found, 3 for `Unsupported`, `NotApfs` included, 4 for `Locked` and `WrongSecret`, 5 for `HardwareBound`. Messages go to standard error on one line, without a backtrace.

## Tests

**Fixtures.** `fixtures/make.sh` runs on macOS and builds small raw images with `hdiutil`, `diskutil` and `aa`, following the recipes verified in [research/notes/05-practical-constraints.md](research/notes/05-practical-constraints.md). Each image has a manifest (every path with type, mode, size, SHA-256, link count, symlink target, attributes, compression type) and the output of `fsck_apfs -n`. Images are committed compressed; a 100 MB image compresses to under 2 MB. The first tier needs no root: case-insensitive and case-sensitive volumes, an encrypted volume created with a passphrase, a volume encrypted after creation, every compression type inline and in the fork, sparse files, clones, hard links, symlinks, large and deep directories, Unicode names in NFC and NFD. A second tier needs root or a macOS VM: snapshots, a volume group with a sealed system volume, several volumes in one raw image, and a volume with a personal recovery key.

**Checks.** `russet verify` against each manifest runs in `cargo test` on Linux and macOS. On spider, a script mounts each fixture and compares the mounted tree with the same manifest, which tests the FUSE layer. Unit tests cover each decoder with hand-built bytes.

**Fuzzing.** `cargo fuzz` targets for container open, node decoding, each record type, the catalog walk, the keybag and DER parser, unlock, the compression index, the GPT and each codec ([fuzz/README.md](fuzz/README.md)). A custom mutator recomputes the Fletcher-64 checksum of each block after half of the mutations so that inputs get past the first check. A build with `cfg(fuzzing)` reads an encrypted volume opened with the all-zero key as plaintext and runs one PBKDF2 round, so that mutations reach the encrypted catalog and the unlock path. Tiny images and pieces cut from fixtures seed the corpus. Fuzzing runs on spider; any panic, hang or runaway allocation is a bug, and its minimised input stays in `cargo test` as a regression test.

**Real volumes.** Generated fixtures all come from macOS 27. Larger images from other macOS versions, Time Machine disks and donated drives are kept outside the repository, on spider under `/srv/russet/images`, and run through `verify` by hand.

No hosted CI is configured. Tests run locally and on spider through `cargo xtask`.

## Benchmarks

`bench/` holds a harness that runs the same workloads against any mounted tree, so it measures the existing tools first and this driver later.

| Workload | Measures |
|---|---|
| Sequential read of one 8 GiB incompressible file, 1 MiB requests | MB/s |
| Read every file of a 100,000-file tree of 4 KiB files | files/s |
| Cold walk (`find` with `stat`) of a 500,000-entry tree | entries/s |
| Read a tree of compressed files, one run per codec | uncompressed MB/s |
| Random 4 KiB reads in a large file, 8 jobs | IOPS, latency |

Each run drops the page cache and remounts first, repeats three times, and records throughput, wall time and the CPU time of the driver, with the kernel version and device model. The same data set exists as a plain volume and as an encrypted one, on an external SSD formatted by macOS and as an image file on spider's NVMe. The raw device, read with `O_DIRECT`, is the ceiling for each.

Baselines: linux-apfs-rw and apfs-fuse. Spider has Secure Boot on, so the kernel module is measured in a KVM guest there, with the raw device measured in the same guest.

Targets, measured on spider with images on its NVMe ([bench/results/2026-11-23-baseline.md](bench/results/2026-11-23-baseline.md)): for each workload, the better of the two tools and its ratio to the raw device in the same environment. Sequential and compressed reads are compared with the device's sequential MiB/s, small files and random reads with its random 4 KiB IOPS. Only apfs-fuse reads encrypted volumes, so the encrypted column is a floor.

| Workload | Plain volume | Encrypted volume |
|---|---|---|
| W1 sequential read | 3,967 MiB/s, 0.99 (linux-apfs-rw) | 407 MiB/s, 0.10 (apfs-fuse) |
| W2 small files | 65,795 files/s, 1.24 (linux-apfs-rw) | 27,689 files/s, 0.38 (apfs-fuse) |
| W3 cold walk | 187,908 entries/s (apfs-fuse) | 172,976 entries/s (apfs-fuse) |
| W4 zlib | 2,522 MiB/s, 0.63 (linux-apfs-rw) | 301 MiB/s, 0.07 (apfs-fuse) |
| W4 LZVN | 3,704 MiB/s, 0.92 (linux-apfs-rw) | 456 MiB/s, 0.11 (apfs-fuse) |
| W4 LZFSE | 3,926 MiB/s, 0.98 (linux-apfs-rw) | none: apfs-fuse fails one file |
| W4 LZBITMAP | 2,423 MiB/s, 0.60 (linux-apfs-rw) | 340 MiB/s, 0.08 (apfs-fuse) |
| W5 random 4 KiB | 57,475 IOPS, 1.08, p99 234 µs (linux-apfs-rw) | 18,608 IOPS, 0.26, p99 545 µs (apfs-fuse) |

russet meets each of these on both images ([bench/results/2026-11-23-russet.md](bench/results/2026-11-23-russet.md)).

An external SSD formatted by macOS has not been measured yet.

## Supported systems

Defaults, pending confirmation:

- Linux 6.12 and later on x86_64 is supported and tested: Debian 13, RHEL 10, Ubuntu 26.04, Fedora, Arch. aarch64 is built and not yet tested. Older kernels, including RHEL 9's 5.14, may work and are not tested.
- The driver is started by a person or a script. Desktop auto-mount of removable media is not a goal: no udev rules, no udisks integration.
- A release is one static binary that needs `fusermount3` for unprivileged mounts.

## Build order

1. **Unknowns retired.** Workspace and rules; the fixture generator; baseline benchmarks of the existing tools; the container reader; unlock of a volume written by macOS 27.
2. **Reads every supported volume.** Catalog; file data; codecs; transparent compression; root-only fixtures; snapshots and refusals.
3. **Mounts, and fast.** The FUSE server; sized caches; the large-read path tuned against the targets; fuzzing; the io_uring evaluation; sandbox, release build and user documentation.
