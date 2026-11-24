<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/logo-russet-dark.svg">
    <img src="assets/logo/logo-russet-outlined.svg" alt="russet" width="320">
  </picture>
</p>

# apfs-linux

russet (working name) reads APFS volumes on Linux, read-only, including software-encrypted volumes unlocked with a password or a personal recovery key. It is a FUSE server on top of a Rust library, licensed MIT, and still in development.

```sh
cargo xtask check                        # format check, Clippy with warnings as errors, tests
cargo xtask spider -- <command...>       # run a command on the Linux build box against this tree
cargo xtask spider -- cargo xtask check
```

## Mounting

Linux only, and `fusermount3` must be installed. An image file mounts as an ordinary user; a block device needs root, and `--allow-other` lets other users see the files:

```sh
russet mount disk.img ~/mnt                          # asks for the passphrase if the volume is encrypted
sudo russet mount /dev/sdb2 /mnt/mac --allow-other
```

`russet mount` returns once the mount is ready and the server keeps running in the background; `--foreground` keeps it attached and logging. Unmount with `fusermount3 -u ~/mnt`, or `sudo umount /mnt/mac`, and the server exits. `--volume` picks a volume by name or index and is required when the container has several, `--snapshot` opens a snapshot by name or xid (`russet info` lists them), `--passphrase-fd` and `--passphrase-file` read the passphrase without a prompt, and `--owner disk` shows the stored owners instead of the user who mounted. `tests/mount/run.sh` checks every fixture through a mount on spider.

## Performance

On spider (Ryzen 9 9955HX, Linux 7.3.0, Ubuntu 26.10), with each 24 GB image on a read-only loop device over NVMe that reads 4,022 MiB/s and 72,872 random 4 KiB reads a second raw, russet read an 8 GiB file at 4,348 MiB/s from a plain volume and 3,340 from an encrypted one, 76,045 small files a second, 218,122 entries a second in a cold walk, compressed files at 3,587 to 4,041 MiB/s depending on the codec, and 85,382 random 4 KiB reads a second. That is faster than apfs-fuse on every workload, and than linux-apfs-rw on all but LZVN, where they are level. linux-apfs-rw cannot read an encrypted volume, and apfs-fuse reads one at 407 MiB/s. Sequential reads need the mount's read-ahead raised, which `russet mount` does when run as root and otherwise prints the command for. [bench/results/2026-11-23-russet.md](bench/results/2026-11-23-russet.md) has the tables and how they were made.

[DESIGN.md](DESIGN.md) says what is being built, and [research/REPORT.md](research/REPORT.md) says why. Contributors read [AGENTS.md](AGENTS.md) first: it holds the clean-room rules that keep the code MIT.
