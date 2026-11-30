<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/logo-russet-dark.svg">
    <img src="assets/logo/logo-russet-outlined.svg" alt="russet" width="320">
  </picture>
</p>

# russet

russet mounts Apple File System (APFS) volumes on Linux, including volumes encrypted with a password. Mounts are read-only unless you ask to write. A writable mount can create files and edit or delete eligible existing entries. [Writing to an image](#writing-to-an-image), [writing to a block device](#writing-to-a-block-device)

It is a FUSE server written in Rust, under the MIT licence. Plug in a Mac-formatted external drive or Time Machine disk, or point it at a raw image, and russet mounts the volume as an ordinary directory. On the benchmarks in this repository it matches or beats the other Linux readers on every workload, and it reads an encrypted volume at least three quarters as fast as a plain one.

## What it can mount

Whether a Mac's volume can be read elsewhere depends on where its keys live. External drives and anything else macOS encrypts in software keep their keys on the disk, wrapped by the password, so russet can unlock them. The internal disks of Macs with a T2 chip or Apple silicon are encrypted by the Mac's Secure Enclave, even with FileVault off.

| Volume | Mounts |
|---|---|
| External drive formatted on any Mac, including T2 and Apple silicon Macs, plain or "APFS (Encrypted)" | Yes, with the password or the personal recovery key |
| Time Machine backup disk formatted as APFS | Yes, the same way |
| Internal disk of an Intel Mac without a T2 chip, FileVault on or off | Yes, with the password of any user enabled for FileVault, or the recovery key |
| Third-party internal drive, such as PCIe storage added to a 2019 Mac Pro | Yes, the same way |
| A raw image (`dd` copy, `.cdr`) of any of the above | Yes |
| Internal disk of a Mac with a T2 chip, FileVault on or off | No: the keys are wrapped by that Mac's Secure Enclave, and no software on another machine can unwrap them |
| Internal disk of an Apple silicon Mac | No, for the same reason |

russet reads any volume of a container, chosen by name or index, and its snapshots; transparently compressed files in all four codecs macOS uses (zlib, LZVN, LZFSE, LZBITMAP), inline or in the resource fork; extended attributes, resource forks, hard links, symlinks, sparse files and clones; and case-sensitive and case-insensitive volumes, with name lookup that ignores Unicode normalisation as macOS does. Sealed system volumes are read without checking their hashes.

It refuses, and says why: institutional and iCloud recovery keys, volumes with per-file keys, Fusion drives, and volumes part-way through encryption or decryption. It does not read disk-image formats; a compressed `.dmg`, an encrypted `.dmg` or a sparse bundle has to become a raw image first (see [Troubleshooting](#troubleshooting)). It does not mount drives automatically when they are plugged in.

## Install

russet needs Linux 6.12 or later and `fusermount3`, which Debian and Ubuntu ship in the `fuse3` package:

```sh
sudo apt install fuse3
```

A release is one binary, linked statically, that depends on nothing but the kernel and `fusermount3`. With `gh` signed in to an account that can read the repository, one line installs the latest release's binary to `/usr/local/bin` after checking its checksum:

```sh
gh release download -R thatjuan/russet -p install.sh -O - | bash
```

Or download the archive for your machine, `russet-0.2.0-rc.7-x86_64-unknown-linux-gnu.tar.gz` or `russet-0.2.0-rc.7-aarch64-unknown-linux-gnu.tar.gz`, with its `.sha256` file, then check and install it:

```sh
sha256sum -c russet-0.2.0-rc.7-x86_64-unknown-linux-gnu.tar.gz.sha256
tar -xzf russet-0.2.0-rc.7-x86_64-unknown-linux-gnu.tar.gz
sudo install -m 0755 russet-0.2.0-rc.7-x86_64-unknown-linux-gnu/russet /usr/local/bin/
russet --version
```

The x86_64 binary is tested on Ubuntu 26.10 with Linux 7.3 and on Debian 13 with Linux 6.12. The aarch64 binary is built and has not been tested. Releases are published only in the private repository so far; [Building from source](#building-from-source) makes the same archives.

## Using it

`russet info` shows what a container holds before you mount it: each volume with its role, case rules, encryption and snapshots, and the reason for any volume it cannot mount. It needs no password.

```console
$ russet info disk.img
container A18D9E77-125E-4E05-92DA-9696C25153D2  block size 4096  25600 blocks (104857600 bytes)  xid 4
volume 0  "PlainCI"  DEC24A23-E668-4095-88F0-3C01438E6989  role none  case-insensitive  unencrypted  5024 files  0 snapshots  modified by "apfs_kext (3288.41.1)"
```

Mount an image file as yourself, onto an empty directory that exists, and unmount it with `fusermount3 -u`:

```sh
mkdir -p ~/mnt
russet mount disk.img ~/mnt
ls ~/mnt
fusermount3 -u ~/mnt
```

`russet mount` returns once the volume is mounted. The server keeps running in the background until the volume is unmounted, or until it gets `SIGTERM`, which unmounts too.

A drive is read through its device node, which belongs to root. Pass the partition, or the whole disk if it has a GPT. Run russet with `sudo`, and add `--allow-other` so that users other than root can see the files, which appear owned by the user who ran `sudo`; root unmounts with `umount`:

```sh
lsblk -o NAME,SIZE,FSTYPE,LABEL
sudo mkdir -p /mnt/mac
sudo russet mount /dev/sdb2 /mnt/mac --allow-other
sudo umount /mnt/mac
```

A user in the group that owns the device (`disk` on Debian and Ubuntu, see `ls -l /dev/sdb2`) can mount it without `sudo`. That group can read every disk on the machine, so membership is close to root.

### Encrypted volumes

With no secret option, `russet mount` asks for the password on the terminal:

```console
$ russet mount backup.img ~/mnt
Passphrase for EncNew:
```

For scripts, read the password from a file or a file descriptor. russet reads up to the first newline and never takes a password as a command-line argument, so it does not show up in `ps` or the shell history:

```sh
russet mount backup.img ~/mnt --passphrase-file ~/.config/backup.pass
russet mount backup.img ~/mnt --passphrase-fd 3 3< ~/.config/backup.pass
```

A personal recovery key, the six groups of four characters macOS shows when you turn on FileVault, goes in the same place as the password, with or without its hyphens.

A wrong password exits with code 4 and leaves nothing mounted. russet tries every password and recovery-key record of the volume in parallel; `--user <UUID>` tries only the record of that UUID, which `russet info` lists.

### Choosing a volume and a snapshot

A container of one volume mounts that volume. With several, name the one you want, by name or by the index `russet info` prints:

```console
$ russet mount multi.img ~/mnt
russet: the container has 3 volumes; choose one with --volume: 0 "MultiCI", 1 "MultiCS", 2 "MultiEnc"
$ russet mount multi.img ~/mnt --volume MultiCS
```

`--snapshot <NAME|XID>` mounts a snapshot of the chosen volume as it was when the snapshot was taken, by its name or its transaction id. `russet info` lists the snapshots of each volume, oldest first.

### Writing to an image

`--read-write` makes the mount writable when the volume passes every test of the [write design](docs/WRITE-DESIGN.md#what-a-read-write-mount-accepts). End the mount with `russet unmount`, which commits what is left and waits for the server to exit; `fusermount3 -u` does not wait for the last commit.

```sh
russet mount --read-write disk.img ~/mnt
cp -r photos ~/mnt/
russet unmount ~/mnt
```

Writable mounts support these operations.

- A mount can create files, directories, symlinks, FIFOs, sockets and character and block device nodes. It can make hard links to regular files, FIFOs, sockets and device nodes. A device number that macOS's `dev_t` cannot hold (a major above 255 or a minor above 2^24 - 1) returns `EINVAL`.
- On eligible entries, including those from before the mount, it can rename (also across directories and over another entry), `chmod`, `touch`, and set and remove user attributes; a value above 3,804 bytes goes to a data stream, as on macOS. A file replacing one with a document identifier takes the identifier, as on macOS, so an editor's save keeps it; renaming a directory with one over another, or a rename over a file that keeps another name when both files have one, returns `EOPNOTSUPP`.
- A mount can write, append to and truncate regular files from before the mount. Changed blocks go to new allocations, and writing to a clone leaves the files it shares data with unchanged. The first write or size-changing truncate of a compressed file rewrites it as an ordinary file with the change applied; a truncate to zero drops the compressed storage without decoding it, and a writable open or a truncate to the same size leaves the file compressed. A file with space allocated past its end, a compressed clone, or a clone in a layout russet has not verified, returns `EOPNOTSUPP`. A compressed file whose ordinary form does not fit returns `ENOSPC` and stays compressed.
- A mount can unlink regular files, symlinks, FIFOs, sockets and device nodes and remove empty directories, including pre-existing entries. Deletion returns `EPERM` for objects under directory statistics and for dataless or purgeable objects. An unlink whose cleanup exceeds one checkpoint returns `ENOSPC`.
- `fallocate` returns `EOPNOTSUPP` and `copy_file_range` falls back to an ordinary copy, as on Linux filesystems without them. A rename with `RENAME_EXCHANGE` or `RENAME_WHITEOUT` returns `EINVAL`.
- New files are stored with owner and group 99, which macOS shows as whoever looks, and a `chown` succeeds and leaves the stored ids alone. With `--owner=disk`, new files store the creator's ids and `chown` stores the ids it is given.
- An encrypted volume is written once it is unlocked with its password, as for a read-only mount, if it is encrypted in software with one key, as "APFS (Encrypted)" volumes are. New data and catalog nodes are encrypted as macOS encrypts them, and the keybags are never changed.
- russet refuses other kinds of encryption, containers of more than one volume, volumes with snapshots, a role or a seal, volumes last written by a macOS release it has not been tested against (macOS 27.2.1 and 26.6.2 so far), and containers with too little free space. Such a volume is mounted read-only and every reason is printed; `--read-write=require` fails with exit code 6 instead. `russet info` gives the same reasons without mounting. `--allow-untested-macos` lifts the refusal of an untested macOS release and no other. It is for testing by hand on a volume you can afford to lose: russet has not checked what that release writes.

Writes are committed at `fsync`, a few seconds after a change, and at unmount. Before its first commit, a mount saves the blocks it will overwrite to `<image>.russet-rollback`. `russet rollback <image>` puts the image back as it was before the mount, and refuses once macOS has written to it since. `russet check <image>` checks every invariant of the container's metadata, which the writer also checks before each commit.

The first changed checkpoint records `russet (<version>)` in the APFS writer history. Russet preserves the existing FSEvents logs. An open file remains readable after its last name is unlinked. If an interrupted session leaves that file awaiting cleanup, mount the volume read-write on macOS to recover it.

The full option reference is [docs/man/russet.1.md](docs/man/russet.1.md); `russet mount --help` gives a summary.

### Writing to a block device

On Linux, run `russet mount` as root with `--read-write --i-have-a-backup` and type the exact volume name at the prompt. In a script, pass `--yes-i-typed-it='Volume Name'`. Write support is new, and a defect could damage the volume. Keep a separate backup.

`russet info <device>` shows whether the volume qualifies and prints the device warnings. At mount, russet warns if Linux reports no write cache or write-through caching, if the device is rotational, and if it uses a USB bridge. Write-through suppresses cache flushes, so a power cut could lose a commit. The USB warning gives the bridge's vendor and product IDs. A mount or device-mapper holder can prevent russet from taking exclusive access.

Before the first write, russet saves the rollback file at `/var/lib/russet/rollback/<container-uuid>.bin` and prints its path. `sudo russet rollback <device>` restores the saved state after unmount. A failed device I/O ends the server with an error and logs the last known durable checkpoint.

Run `umount` and wait for it to return before unplugging. With `umount -l`, the server may still be writing after the command returns. See the [full option reference](docs/man/russet.1.md).

### Recovering a damaged block 0

Use `--recover-block0` to open the newest valid checkpoint for reading when the container's block 0 is unreadable or torn. To repair an image file, preview the replacement with `repair-block0` and add `--write` to copy the checkpoint superblock to block 0. [Recovery options](docs/man/russet.1.md#russet-repair-block0)

```sh
russet mount --recover-block0 disk.img ~/mnt
russet repair-block0 disk.img
russet repair-block0 disk.img --write
```

## Behaviour worth knowing

- Files appear owned by the user who mounted, with the permission bits stored on disk, because user ids from a Mac mean nothing on another machine. Under `sudo` that is the user who ran `sudo`, so with `--allow-other` you can open what the Mac kept private to its owner. `--owner disk` shows the stored ids.
- Extended attributes keep their macOS names, such as `com.apple.quarantine`, without a `user.` prefix. `getfattr -d` alone shows only `user.` names, so list them with `getfattr -d -m - <file>`.
- Compressed files read transparently and show their uncompressed size. A file compressed with a codec russet does not know lists with its size, and reading it fails with `EIO`.
- Sealed system volumes are read without checking their hashes; a mount prints a notice saying so.
- A corrupt block fails only the request that touched it, with `EIO` and one log line naming the block. The rest of the volume stays readable.
- As root, a mount raises its read-ahead window to 4 MiB, which sequential reads need to reach the device's speed. A mount by another user cannot, and prints the command that does it.

## Performance

Measured on 2026-11-23 on a Ryzen 9 9955HX with Linux 7.3, each 24 GB image on a read-only loop device over NVMe, from a cold page cache. The raw device reads 4,022 MiB/s sequentially and 72,872 random 4 KiB reads a second. Each figure is the median of three runs, and russet ran with its defaults.

| Workload | russet, plain | russet, encrypted | Best other reader, plain | apfs-fuse, encrypted |
|---|---:|---:|---:|---:|
| Sequential read of an 8 GiB file, MiB/s | 4,348 | 3,340 | 3,967 | 407 |
| Read 100,000 files of 4 KiB, files/s | 76,045 | 65,359 | 65,795 | 27,689 |
| Cold walk of 500,000 entries, entries/s | 218,122 | 227,604 | 187,908 | 172,976 |
| zlib-compressed files, MiB/s | 4,041 | 3,662 | 2,522 | 301 |
| LZVN-compressed files, MiB/s | 3,700 | 3,472 | 3,704 | 456 |
| LZFSE-compressed files, MiB/s | 3,949 | 3,450 | 3,926 | fails |
| LZBITMAP-compressed files, MiB/s | 3,587 | 3,576 | 2,423 | 340 |
| Random 4 KiB reads, 8 jobs, IOPS | 85,382 | 84,720 | 57,475 | 18,608 |

The best other reader is linux-apfs-rw (the out-of-tree kernel module) everywhere except the cold walk, where apfs-fuse is faster. linux-apfs-rw cannot read encrypted volumes, so apfs-fuse is the only comparison there. On LZVN, russet and linux-apfs-rw are level within the spread of the runs. Random reads beat the raw device because russet reads small blocks through the device's page cache, whose read-ahead fetches their neighbours early; why sequential reads come out 8% above the raw figure is not settled. [The results](bench/results/2026-11-23-russet.md) give the spread of every figure and say how each was made. These figures come from a build of the source before the sandbox; the static release binary, confined, measures within the spread of the same build on every workload ([comparison](bench/results/2026-11-24-release.md)). No external SSD has been measured yet.

### Writing

Measured on 2026-11-25 with `bench/write.sh` on the same machine, through a read-write mount of a blank 8 GiB APFS image that macOS 27 made. Each run starts from a fresh sparse copy of the image on a WD_BLACK SN770 (ext4), with the load average under 1. Each write is timed to the end of `russet unmount`, which commits; each read follows a read-only remount and a dropped page cache. Each figure is the median of three runs.

| Workload | Write | Read |
|---|---:|---:|
| Sequential, one 4 GiB file, MiB/s | 312 | 2,924 |
| `cp -r` of 100,000 files of 1 to 8 KiB, files/s | 677 | 65,607 |
| 4 KiB files, each written and `fsync`'d, files/s | 210 | |

On an encrypted volume, measured on 2026-11-26 the same way beside a plain image at the same commit, a 4 GiB file was written at 266 MiB/s against 310 and read at 2,514 MiB/s against 3,039. Small files and `fsync` were level with the plain image's ([step B gate](docs/gates/step-b.md#write-benchmark)).

The runs were within 1% of each other for sequential writes and within 4% for small files; the `fsync` figure ranged from 183 to 217. On the machine's other NVMe drives, a RAID 1 of QLC SSDs, sustained writing exhausts their SLC cache, and direct sequential writes to them fell from 2,000 to under 250 MiB/s within a quarter of an hour, which is why the benchmark ran on the SN770 ([step A gate](docs/gates/step-a.md#write-benchmark)).

## What is unproven

macOS 27 made the committed fixtures. The round-trip harness also tested volumes written by macOS 26.6.2 (25G83). Both that release and macOS 27.2.1 (26B131) are on the write design's tested list. [Write design](docs/WRITE-DESIGN.md#what-a-read-write-mount-accepts). Writing passed its first gate on both releases: a million fuzzed operation sequences, 1,000 round trips with macOS on each, and every crash state of the one- and two-operation workloads ([step A gate](docs/gates/step-a.md)). The same gate passed on one-key encrypted volumes, where macOS also appended to and rewrote russet's files, and no crash state held plaintext ([step B gate](docs/gates/step-b.md)).

These have not been tried on a real specimen:

- Volumes written by macOS releases earlier than 26.6.2.
- Unlocking with a personal recovery key. The code tries the key as typed and without its hyphens, and which form macOS uses is unconfirmed ([#10](https://github.com/thatjuan/russet/issues/10)).
- Snapshots made by macOS. They are tested against a snapshot tree built by hand, because a stock Mac would not snapshot a test image ([#10](https://github.com/thatjuan/russet/issues/10)), and parts of their format are open questions ([#38](https://github.com/thatjuan/russet/issues/38)).
- Sealed system volumes and volume groups ([#10](https://github.com/thatjuan/russet/issues/10)).
- Volumes converted from CoreStorage, which use 128-bit keys.
- Volumes whose directory entries are not hashed; macOS 27 hashes them on every volume it makes.
- File names whose case folding changed between Unicode versions, which a case-insensitive volume may fail to look up while still listing them ([#23](https://github.com/thatjuan/russet/issues/23)).
- The aarch64 binary, and reading from an external SSD formatted by macOS ([#32](https://github.com/thatjuan/russet/issues/32)).

## Exit codes and reporting a problem

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | An I/O error, a corrupt volume, a failed mount, or a difference found by `verify` |
| 2 | A usage error, including a volume or snapshot that does not exist |
| 3 | A volume russet cannot read; the message says why |
| 4 | A wrong or missing password or recovery key |
| 5 | A volume whose keys are held by a Mac's Secure Enclave |
| 6 | `mount --read-write=require` on a volume that would be mounted read-only |

Errors go to standard error on one line. If a volume fails to mount or reads wrongly, [open an issue](https://github.com/thatjuan/russet/issues) with the command you ran, its error line, `russet --version`, `uname -r`, and the output of `russet info --json` for the device. That output describes the container, its volumes and their unlock records, and holds no secret. Never include the password or recovery key. For a problem while reading, add the log of the same mount with `--foreground` and `RUST_LOG=debug`; it never contains key material.

## Troubleshooting

`Permission denied (os error 13)` when opening a drive: block devices belong to root and the `disk` group. Run the command with `sudo`.

`russet: not an APFS container: no NXSB magic at byte 32 and no APFS partition in a GPT`: the file is not raw APFS. A compressed `.dmg` has to be converted on a Mac first, with `hdiutil convert in.dmg -format UDTO -o out`, which writes the raw `out.cdr`. On a drive, check with `lsblk` that you named the right disk or partition.

`russet: the container has 3 volumes; choose one with --volume: ...`: pass `--volume` with one of the names or indexes listed.

`russet: wrong secret (1 unlock records tried)`: the password is wrong. A password read from a file ends at the first newline, so a file written by `echo` works; check it has no trailing spaces.

`fusermount3: option allow_other only allowed if 'user_allow_other' is set in /etc/fuse.conf`: add the line `user_allow_other` to `/etc/fuse.conf`, or mount as root.

`russet: hint: sequential reads are faster after echo 4096 | sudo tee /sys/class/bdi/<dev>/read_ahead_kb`: the mount works; an unprivileged mount cannot raise its own read-ahead window. Run the printed command, or mount as root, for full sequential speed.

`cannot be mounted: this volume's keys are held by the Secure Enclave of the Mac that created it` in `russet info`: the volume is the internal disk of a T2 or Apple silicon Mac, or a copy of one. No tool on another machine can unlock it.

On macOS, `russet info` fails on block devices such as `/dev/disk4s1`; it reads a `dd` copy of the same partition ([#28](https://github.com/thatjuan/russet/issues/28)).

## Safety

Mounts default to read-only and use `nosuid`, `nodev` and kernel permission checks. Russet verifies the checksum of every metadata block before using it. A writable mount never overwrites a block the committed state uses. It reads back and checks every commit before publishing its superblock. A failed check drops the mount to read-only at the last commit.

Once the mount exists and before it answers the first request, the server confines itself. It sets `no_new_privs`, drops every capability if it runs as root, and applies a Landlock rule set that allows no file-system access and no TCP connections. It can use only the descriptors it already opened. Its unconfined parent stays behind to unmount. On a kernel without Landlock the server logs one warning and runs without it. `--no-sandbox` turns the confinement off for debugging.

Passwords, derived keys and volume keys are held in locked memory and zeroed after use; the server disables core dumps and never logs key material. The mount tests check that the password appears neither in `ps` nor in a debug log, that the server cannot dump core, and that the confined server cannot open `/etc/passwd`.

The parser has been fuzzed; [fuzz/README.md](fuzz/README.md) lists the targets.

## How it works

russet is three crates. `russet-core` reads the format: checkpoints, B-trees, object maps, the catalog, file extents, snapshots, keybags and AES-XTS decryption, and transparent compression. `russet-codecs` holds the four decompressors. `russet` is the command line and the FUSE server on top of them. The two libraries forbid `unsafe` code and deny the Clippy lints that could panic on bad input: every byte from the disk is treated as hostile, and a corrupt volume produces an error.

A read finds the file's extents, reads each run of blocks from the device straight into the worker thread's aligned buffer, decrypts it in place if the volume is encrypted, and replies from that buffer, allocating nothing once the file's state is cached. Large reads bypass the device's page cache with `O_DIRECT`, so decrypted data is cached once, under the mount. Compressed files are read one 64 KiB chunk at a time, never whole, and the chunks of a request decompress in parallel.

A mounted volume never changes, so the server tells the kernel to keep directory entries, attributes, failed lookups and file pages forever. A second listing of a directory or read of a file is answered from the kernel's caches, apart from extended attributes, which FUSE never caches. It also negotiates 1 MiB requests and asynchronous reads, lists directories with `readdirplus`, and raises the mount's read-ahead window to 4 MiB.

[DESIGN.md](DESIGN.md) describes the whole design, and [research/REPORT.md](research/REPORT.md) explains why russet is a FUSE server and not a kernel module.

## Building from source

The repository pins Rust 1.98.1 in `rust-toolchain.toml`, and rustup installs that version on the first build. A C compiler is needed for linking.

```sh
sudo apt install fuse3 gcc libc6-dev git curl ca-certificates
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
. "$HOME/.cargo/env"

git clone https://github.com/thatjuan/russet.git
cd russet
cargo install --path crates/russet --locked
russet --version
```

`cargo install` puts the binary in `~/.cargo/bin`. It is linked against the system's C library; `russet info` and `russet verify` also build and run on macOS, where they read image files.

`cargo xtask release` builds the release archives in a container (it needs Docker on Linux; from a Mac it runs on the project's build machine and copies the result back): binaries for `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, linked statically against glibc and built with thin LTO and `panic = "abort"`, their symbols split into `dist/russet-<version>-<target>.debug`, and `dist/russet-<version>-<target>.tar.gz` with the binary, the licence, the third-party notices and this README, each with a `.sha256` file. The toolchain image is pinned and build paths are fixed, so building the same commit again gives the same archives.

The tests:

```sh
cargo xtask check                 # cargo fmt --check, Clippy with -D warnings, cargo test
cargo test --workspace            # the tests alone
tests/mount/run.sh                # Linux: mounts every fixture and checks it through FUSE
```

The unit and fixture tests run on Linux and macOS. They read the images in [fixtures/out](fixtures/out), small APFS volumes made by macOS 27 with manifests of every file; [fixtures/README.md](fixtures/README.md) lists them and how to regenerate them on a Mac. `tests/mount/run.sh` mounts each fixture, compares the mounted tree with its manifest, and checks unmounting, wrong passwords, kernel caching, the handling of secrets and the sandbox. It needs `fusermount3`, Python 3, and `sudo` for its loop-device tests; `RUSSET=<binary> tests/mount/run.sh` tests a given binary, such as a release build. [bench/](bench/README.md) holds the benchmark harness.

## Contributing

russet is MIT-licensed, and the other Linux readers that unlock APFS volumes are under copyleft licences. To keep their code and structure out, contributors follow clean-room rules: read [AGENTS.md](AGENTS.md) before writing code. In short, code is written from Apple's *Apple File System Reference*, the notes in [docs/format](docs/format) and [research/notes](research/notes), and the bytes of our own fixtures. Some projects must never be opened, and the list is in AGENTS.md. A question the allowed sources cannot answer goes in an issue labelled `format-question`, and every pull request names the sources it used.

Tests run locally through `cargo xtask`; the project has no hosted CI.

## Roadmap

The three milestones of the first version are done apart from the work on test specimens: images with snapshots made by macOS, and a search for recovery-key and sealed-system-volume specimens ([#10](https://github.com/thatjuan/russet/issues/10), [#11](https://github.com/thatjuan/russet/issues/11)). Also open: a benchmark on an external SSD formatted by macOS ([#32](https://github.com/thatjuan/russet/issues/32)), `russet info` on macOS block devices ([#28](https://github.com/thatjuan/russet/issues/28)), and the format questions [#23](https://github.com/thatjuan/russet/issues/23) and [#38](https://github.com/thatjuan/russet/issues/38).

## License

MIT; see [LICENSE](LICENSE). The LZVN decoder is ported from Apple's lzfse (BSD-3-Clause) and the LZBITMAP decoder from libzbitmap (MIT); [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) has their notices.

Apple and APFS are trademarks of Apple Inc. This project is not affiliated with or endorsed by Apple.

## Acknowledgements

The format comes from Apple's [*Apple File System Reference*](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf) and from our own study of volumes made by macOS. The decoders build on Apple's [lzfse](https://github.com/lzfse/lzfse) and Corellium's [libzbitmap](https://github.com/eafer/libzbitmap), and russet uses [fuser](https://github.com/cberner/fuser), [zlib-rs](https://github.com/trifectatechfoundation/zlib-rs), [lzfse_rust](https://github.com/shampoofactory/lzfse_rust) and the [RustCrypto](https://github.com/RustCrypto) crates. linux-apfs-rw and apfs-fuse, run as programs, were the baselines for its benchmarks.
