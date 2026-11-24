<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/logo-russet-dark.svg">
    <img src="assets/logo/logo-russet-outlined.svg" alt="russet" width="320">
  </picture>
</p>

# russet

russet mounts Apple File System (APFS) volumes on Linux, read-only, including volumes encrypted with a password.

It is a FUSE server written in Rust, under the MIT licence. Plug in a Mac-formatted external drive or Time Machine disk, or point it at a raw image, and russet mounts the volume as an ordinary directory. On the benchmarks in this repository it matches or beats the other Linux readers on every workload, and it reads an encrypted volume at least three quarters as fast as a plain one.

russet is at version 0.1.0 and has not had a release. You build it from source; there are no packages yet.

## What it reads

- APFS containers on a block device, a partition, a whole disk with a GPT, or a raw image file.
- Any volume of a container, chosen by name or index, and its snapshots, chosen by name or transaction id.
- Software-encrypted volumes, unlocked with the volume's password. This is how macOS encrypts external drives and Time Machine disks, and the internal disks of Intel Macs without a T2 chip.
- Transparently compressed files in all four codecs macOS uses (zlib, LZVN, LZFSE, LZBITMAP), stored inline or in the resource fork.
- Extended attributes, resource forks, hard links, symlinks, sparse files, clones, case-sensitive and case-insensitive volumes, and name lookup that ignores Unicode normalisation, as macOS does.
- Sealed volumes, read without checking their hashes.

## What it does not do

- Write. Every mount is read-only, and russet never writes to the device.
- Unlock the internal disk of a Mac with a T2 chip or Apple silicon. Those keys live in that Mac's Secure Enclave, even with FileVault off, and no software elsewhere can unwrap them. russet says so and exits with code 5.
- Unlock with an institutional or iCloud recovery key, or read volumes with per-file keys, Fusion drives, or volumes part-way through encryption or decryption. Each is refused with its reason.
- Read disk-image formats. A compressed `.dmg`, an encrypted `.dmg` or a sparse bundle has to become a raw image first (see [Troubleshooting](#troubleshooting)).
- Mount automatically when a drive is plugged in. You run `russet mount` yourself or from a script.

## Install

russet needs Linux on x86_64 and `fusermount3`, which Debian and Ubuntu ship in the `fuse3` package. It has been tested on kernel 7.3, on Ubuntu 26.10 and in a Debian 13 container. The design targets Linux 6.12 and later; aarch64 is untested.

Build it with Rust's `cargo`. The repository pins Rust 1.98.1 in `rust-toolchain.toml`, and rustup installs that version on the first build. A C compiler is needed for linking.

```sh
sudo apt install fuse3 gcc libc6-dev git curl ca-certificates
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
. "$HOME/.cargo/env"

git clone https://github.com/thatjuan/russet.git
cd russet
cargo install --path crates/russet --locked
russet --version
```

`cargo install` puts the binary in `~/.cargo/bin`. A release build takes about a minute on a 16-core machine.

## Quick start

See what a container holds before mounting it. `russet info` lists each volume with its role, case rules, encryption and snapshots, and gives the reason for any volume it cannot mount:

```console
$ russet info disk.img
container 5703A9B8-FCCC-4798-A1A5-BFD9FB49E44E  block size 4096  10240 blocks (41943040 bytes)  xid 8
volume 0  "EncNew"  E3D9DD3E-C50F-4B4E-8A57-7B7DC2150BDC  role none  case-insensitive  software-encrypted  225 files  0 snapshots  modified by "apfs_kext (3288.41.1)"
  unlock record E3D9DD3E-C50F-4B4E-8A57-7B7DC2150BDC  disk user  100000 iterations
```

Mount an image file as yourself, onto an empty directory that exists:

```sh
mkdir -p ~/mnt
russet mount disk.img ~/mnt
ls ~/mnt
fusermount3 -u ~/mnt
```

`russet mount` returns once the volume is mounted, and the server keeps running in the background until the volume is unmounted. Files show as owned by you, with the permission bits stored on disk.

A drive needs root to open. Pass the partition, or the whole disk if it has a GPT; `--allow-other` lets other users see the files:

```sh
sudo mkdir -p /mnt/mac
sudo russet mount /dev/sdb2 /mnt/mac --allow-other
sudo umount /mnt/mac
```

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

A personal recovery key, the six groups of four characters macOS shows when you turn on FileVault, goes in the same place as the password, with or without its hyphens. This path is unit-tested but has not yet been tried against a recovery key on a volume made by macOS.

A wrong password exits with code 4 and leaves nothing mounted. russet tries every password and recovery-key record of the volume in parallel; `--user <UUID>` tries only the record of that UUID, which `russet info` lists.

### Containers with several volumes

A container of one volume mounts that volume. With several, name the one you want, by name or by the index `russet info` prints:

```console
$ russet mount multi.img ~/mnt
russet: the container has 3 volumes; choose one with --volume: 0 "MultiCI", 1 "MultiCS", 2 "MultiEnc"
$ russet mount multi.img ~/mnt --volume MultiCS
```

`--snapshot <NAME|XID>` mounts a snapshot of the chosen volume as it was when the snapshot was taken. `russet info` lists the snapshots of each volume, oldest first.

## Commands

| Command | Does |
|---|---|
| `russet info <DEVICE> [--json]` | Lists the container's volumes, their unlock records and snapshots, and why any volume cannot be mounted. It needs no password. |
| `russet mount <DEVICE> <MOUNTPOINT> [OPTIONS]` | Mounts a volume read-only. Linux only. |
| `russet verify <DEVICE> --manifest <FILE> [OPTIONS]` | Reads a whole volume without FUSE and compares it with a fixture manifest. Used by the tests; it never prompts. |

`russet mount` takes these options; `verify` takes the first six.

| Option | Meaning |
|---|---|
| `--volume <NAME\|N>` | The volume, by name or by index in the container. Required when there are several. |
| `--snapshot <NAME\|XID>` | Open this snapshot of the volume. |
| `--passphrase-fd <N>` | Read the password or recovery key from this file descriptor. |
| `--passphrase-file <PATH>` | Read the password or recovery key from this file. |
| `--key-file <PATH>` | Read the raw 32-byte volume key from this file. Meant for tests. |
| `--user <UUID>` | Unlock with this unlock record only. |
| `--owner <mounter\|disk>` | Show every file as owned by the user who mounted (the default), or show the owner ids stored on disk. |
| `--allow-other` | Let other users see the mount. Unprivileged users need `user_allow_other` in `/etc/fuse.conf`. |
| `--threads <N>` | FUSE worker threads. Default: one per CPU, at most 16. |
| `--cache-mb <N>` | MiB of cache for decoded metadata and per-file state. Default 320, minimum 16. |
| `--foreground` | Stay attached to the terminal and log to standard error. |

A mounted server also unmounts and exits on `SIGTERM`, `SIGINT` or `SIGHUP`, and logs its request and cache counters on `SIGUSR1`. `RUST_LOG` sets the log level of a `--foreground` server, for example `RUST_LOG=debug`.

Exit codes: 0 success; 1 an I/O error, a corrupt volume, a failed mount, or a difference found by `verify`; 2 a usage error, including a volume or snapshot that does not exist; 3 a volume russet cannot read; 4 a wrong or missing secret; 5 a volume whose keys are bound to a Mac's Secure Enclave. Errors go to standard error on one line.

`russet info` and `russet verify` also build and run on macOS, where they read image files.

## How it works

russet is three crates. `russet-core` reads the format: checkpoints, B-trees, object maps, the catalog, file extents, snapshots, keybags and AES-XTS decryption, and transparent compression. `russet-codecs` holds the four decompressors. `russet` is the command line and the FUSE server on top of them. The two libraries forbid `unsafe` code and deny the Clippy lints that could panic on bad input: every byte from the disk is treated as hostile, and a corrupt volume produces an error.

A read finds the file's extents, reads each run of blocks from the device straight into the worker thread's aligned buffer, decrypts it in place if the volume is encrypted, and replies from that buffer, allocating nothing once the file's state is cached. Large reads bypass the device's page cache with `O_DIRECT`, so decrypted data is cached once, under the mount. Compressed files are read one 64 KiB chunk at a time, never whole, and the chunks of a request decompress in parallel.

A mounted volume never changes, so the server tells the kernel to keep directory entries, attributes, failed lookups and file pages forever. A second listing of a directory or read of a file is answered from the kernel's caches, apart from extended attributes, which FUSE never caches. It also negotiates 1 MiB requests and asynchronous reads, lists directories with `readdirplus`, and raises the mount's read-ahead window to 4 MiB, which is what lets sequential reads reach the device's speed. Raising it needs root; an unprivileged mount prints the command to do it.

[DESIGN.md](DESIGN.md) describes the whole design, and [research/REPORT.md](research/REPORT.md) explains why russet is a FUSE server and not a kernel module.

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

The best other reader is linux-apfs-rw (the out-of-tree kernel module) everywhere except the cold walk, where apfs-fuse is faster. linux-apfs-rw cannot read encrypted volumes, so apfs-fuse is the only comparison there. On LZVN, russet and linux-apfs-rw are level within the spread of the runs. Random reads beat the raw device because russet reads small blocks through the device's page cache, whose read-ahead fetches their neighbours early; why sequential reads come out 8% above the raw figure is not settled. [The results](bench/results/2026-11-23-russet.md) give the spread of every figure and say how each was made. No external SSD has been measured yet.

## Safety and limitations

russet opens the device read-only and mounts with `ro`, `nosuid` and `nodev`, with the kernel checking permissions. It verifies the checksum of every metadata block before using it. A corrupt block fails only the request that touched it, with `EIO` and one log line naming the block, and the rest of the volume stays readable.

Passwords, derived keys and volume keys are held in locked memory and zeroed after use; the server disables core dumps and never logs key material. The mount tests check that the password appears neither in `ps` nor in a debug log, and that the server cannot dump core.

Known gaps in this version:

- Snapshots are tested against a snapshot tree built by hand, because a stock Mac would not take snapshots of a test image ([#10](https://github.com/thatjuan/russet/issues/10)).
- Recovery keys and sealed macOS system volumes have not been tried on real specimens ([#10](https://github.com/thatjuan/russet/issues/10)).
- Sealed volumes are read without checking their hashes; a mount prints a notice saying so.
- The server is not yet sandboxed after start-up ([#17](https://github.com/thatjuan/russet/issues/17)), and the parser's fuzzing is in progress ([#15](https://github.com/thatjuan/russet/issues/15)).
- A file compressed with a codec russet does not know lists with its size, and reading it fails with `EIO`.
- On macOS, `russet info` fails on block devices such as `/dev/disk4s1`; it reads a `dd` copy of the same partition ([#28](https://github.com/thatjuan/russet/issues/28)).

## Troubleshooting

`russet: Permission denied (os error 13)` when opening a drive: block devices belong to root. Run the command with `sudo`.

`russet: not an APFS container: no NXSB magic at byte 32 and no APFS partition in a GPT`: the file is not raw APFS. A compressed `.dmg` has to be converted on a Mac first, with `hdiutil convert in.dmg -format UDTO -o out`, which writes the raw `out.cdr`. On a drive, check with `lsblk` that you named the right disk or partition.

`russet: the container has 3 volumes; choose one with --volume: ...`: pass `--volume` with one of the names or indexes listed.

`russet: wrong secret (1 unlock records tried)`: the password is wrong. A password read from a file ends at the first newline, so a file written by `echo` works; check it has no trailing spaces.

`fusermount3: option allow_other only allowed if 'user_allow_other' is set in /etc/fuse.conf`: add the line `user_allow_other` to `/etc/fuse.conf`, or mount as root.

`russet: hint: sequential reads are faster after echo 4096 | sudo tee /sys/class/bdi/<dev>/read_ahead_kb`: the mount works; an unprivileged mount cannot raise its own read-ahead window. Run the printed command, or mount as root, for full sequential speed.

`cannot be mounted: this volume's keys are held by the Secure Enclave of the Mac that created it` in `russet info`: the volume is the internal disk of a T2 or Apple silicon Mac, or a copy of one. No tool on another machine can unlock it.

## Building and testing

```sh
cargo xtask check                 # cargo fmt --check, Clippy with -D warnings, cargo test
cargo test --workspace            # the tests alone
tests/mount/run.sh                # Linux: mounts every fixture and checks it through FUSE
```

The unit and fixture tests run on Linux and macOS. They read the images in [fixtures/out](fixtures/out), small APFS volumes made by macOS 27 with manifests of every file; [fixtures/README.md](fixtures/README.md) lists them and how to regenerate them on a Mac. `tests/mount/run.sh` mounts each fixture, compares the mounted tree with its manifest, and checks unmounting, wrong passwords, kernel caching and the handling of secrets. It needs `fusermount3`, Python 3, and `sudo` for its loop-device test. [bench/](bench/README.md) holds the benchmark harness.

## Contributing

russet is MIT-licensed, and the other Linux readers that unlock APFS volumes are under copyleft licences. To keep their code and structure out, contributors follow clean-room rules: read [AGENTS.md](AGENTS.md) before writing code. In short, code is written from Apple's *Apple File System Reference*, the notes in [docs/format](docs/format) and [research/notes](research/notes), and the bytes of our own fixtures. Some projects must never be opened, and the list is in AGENTS.md. A question the allowed sources cannot answer goes in an issue labelled `format-question`, and every pull request names the sources it used.

Tests run locally through `cargo xtask`; the project has no hosted CI.

## Roadmap

Work is tracked in three milestones. Every issue of the first is closed; the open items of the other two are:

- [2: Reads every supported volume](https://github.com/thatjuan/russet/milestone/2): test images with real snapshots and the search for recovery-key and sealed-system-volume specimens ([#10](https://github.com/thatjuan/russet/issues/10), [#11](https://github.com/thatjuan/russet/issues/11)).
- [3: Mounts, and fast](https://github.com/thatjuan/russet/milestone/3): fuzzing the parser ([#15](https://github.com/thatjuan/russet/issues/15)), then a sandbox for the server, a static release binary, and user documentation ([#17](https://github.com/thatjuan/russet/issues/17)).

Also open: a benchmark on an external SSD formatted by macOS ([#32](https://github.com/thatjuan/russet/issues/32)).

## License

MIT; see [LICENSE](LICENSE). The LZVN decoder is ported from Apple's lzfse (BSD-3-Clause) and the LZBITMAP decoder from libzbitmap (MIT); [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) has their notices.

## Acknowledgements

The format comes from Apple's [*Apple File System Reference*](https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf) and from our own study of volumes made by macOS. The decoders build on Apple's [lzfse](https://github.com/lzfse/lzfse) and Corellium's [libzbitmap](https://github.com/eafer/libzbitmap), and russet uses [fuser](https://github.com/cberner/fuser), [zlib-rs](https://github.com/trifectatechfoundation/zlib-rs), [lzfse_rust](https://github.com/shampoofactory/lzfse_rust) and the [RustCrypto](https://github.com/RustCrypto) crates. linux-apfs-rw and apfs-fuse, run as programs, were the baselines for its benchmarks.
