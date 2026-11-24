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

`russet mount` returns once the mount is ready and the server keeps running in the background; `--foreground` keeps it attached and logging. Unmount with `fusermount3 -u ~/mnt`, or `sudo umount /mnt/mac`, and the server exits. `--volume` picks a volume by name or index, `--passphrase-fd` and `--passphrase-file` read the passphrase without a prompt, and `--owner disk` shows the stored owners instead of the user who mounted. `tests/mount/run.sh` checks every fixture through a mount on spider.

[DESIGN.md](DESIGN.md) says what is being built, and [research/REPORT.md](research/REPORT.md) says why. Contributors read [AGENTS.md](AGENTS.md) first: it holds the clean-room rules that keep the code MIT.
