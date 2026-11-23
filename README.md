# apfs-linux

russet (working name) reads APFS volumes on Linux, read-only, including software-encrypted volumes unlocked with a password or a personal recovery key. It is a FUSE server on top of a Rust library, licensed MIT, and still in development: nothing mounts yet.

```sh
cargo xtask check                        # format check, Clippy with warnings as errors, tests
cargo xtask spider -- <command...>       # run a command on the Linux build box against this tree
cargo xtask spider -- cargo xtask check
```

[DESIGN.md](DESIGN.md) says what is being built, and [research/REPORT.md](research/REPORT.md) says why. Contributors read [AGENTS.md](AGENTS.md) first: it holds the clean-room rules that keep the code MIT.
