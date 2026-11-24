# Working on russet

russet reads APFS volumes on Linux. Its code is MIT. Every other Linux reader that unlocks a volume is under a copyleft licence, and none of their code or structure may enter this repository. The rules below keep it that way; `DESIGN.md` ("Keeping the code MIT") is their source.

## Clean-room rules

### Sources you may read

Where the licence allows, these may also be ported, keeping their notice.

- Apple's *Apple File System Reference* (2020-06-22), for facts about the format. Do not paste its text or struct listings; write our own definitions from the field tables.
- `research/notes/` and `docs/format/` in this repository.
- Our own fixtures, inspected as bytes. They are the primary source wherever the reference is silent or wrong.
- Apple's lzfse, which includes the LZVN decoder (BSD-3-Clause).
- libzbitmap, under its MIT option.
- go-apfs-v2 (MIT), hashcat's APFS module and `apfs2hashcat.py` (MIT), and libarchive (BSD-2-Clause, for the zlib resource-fork layout).
- go-apfs (Apache-2.0), for facts only. Do not port from it.

### Sources you may read for facts only

Take the fact, describe it in our own prose in `docs/format/`, and write code from that page. Do not port, paste or paraphrase code or struct listings from any of these.

- go-apfs-v2's image writer. The rest of go-apfs-v2 stays portable under MIT, but its README says the writer began as a study of a GPL tool, so nothing is ported from it.
- Apple's XNU source (APSL-2.0), for how the kernel treats a volume: flags, version checks, `fsync` behaviour.
- The message strings in macOS's `fsck_apfs` binary, as a list of what that tool checks.
- J. T. Sylve's "APFS Internals" prose series.

### Projects you must never open, fetch, search or quote

linux-apfs-rw, apfsprogs, apfs-fuse and its forks, libfsapfs, dissect.apfs, The Sleuth Kit, drat, 7-Zip, and Paragon's SDK.

Write code from the format description, and do not reproduce another implementation from memory.

Running these tools as programs is allowed: `fsck_apfs`, apfs-fuse, the kernel module and others serve as test oracles and benchmark baselines. A forbidden project may be cloned in order to build and run it as a benchmark or oracle only on spider, and its files must not be read.

### When the allowed sources run out

Open a GitHub issue labelled `format-question`. State the question and what the fixtures show. A separate research session, which may read anything, answers by adding prose and tables to `docs/format/`, never code. Work from that page once it lands.

### Every pull request names its sources

List the sources you used in the pull request description. Ported files keep their original copyright notice and are listed in `THIRD-PARTY-NOTICES.md`.

## Building and testing

```sh
cargo xtask check                     # cargo fmt --check, Clippy with -D warnings, cargo test
cargo xtask spider -- <command...>    # run a command on spider against this working tree
cargo xtask spider -- cargo xtask check
cargo xtask spider -- ./target/debug/russet --version
```

`cargo xtask spider` copies the working tree to `user@spider:~/build/russet/<branch>/` with `rsync -a --delete`, leaving out `target/` and `.git`, then runs the command there with `~/.cargo/bin` on `PATH`. The remote `target/` survives between runs, so rebuilds there are incremental.

The toolchain is pinned to Rust 1.98.1 in `rust-toolchain.toml`. On the Mac, Homebrew's `cargo` is 1.98.1 and ignores that file; keep the pin equal to it, or put rustup's proxies first on `PATH` before raising it.

`russet-core` and `russet-codecs` forbid `unsafe` and deny the Clippy lints `indexing_slicing`, `unwrap_used`, `expect_used`, `panic` and `arithmetic_side_effects`, because every byte from a disk is hostile. Test builds may use them. Use `get`, checked arithmetic and `?` in library code.

### Setting up spider

Spider runs Ubuntu 26.10. It needed a C compiler for linking, then rustup for the `user` account, which needs no sudo:

```sh
sudo apt-get install -y gcc libc6-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
~/.cargo/bin/rustup toolchain install 1.98.1 --profile minimal -c clippy,rustfmt
```

Fuzzing needs a nightly toolchain and `cargo-fuzz`:

```sh
~/.cargo/bin/rustup toolchain install nightly --profile minimal
~/.cargo/bin/cargo install cargo-fuzz --locked
```

`cargo xtask fuzz <target> <seconds>` runs one target on spider with four workers; `fuzz/run.sh` runs several at once (`cargo xtask spider -- fuzz/run.sh 600 decode_lzvn gpt`). `fuzz/README.md` lists the targets. The rsync of `cargo xtask spider` leaves `fuzz/corpus/`, `fuzz/artifacts/` and the fuzz build in place, but it replaces the sources, so run nothing else against the branch while it fuzzes.

## Commits

- Make small commits and push each one as soon as that piece works.
- No attribution lines for any tool or agent: no `Co-Authored-By`, no "Generated with".
- No GitHub Actions. Tests run on the Mac and on spider through `cargo xtask`.

## Where things run

- Unit and fixture tests run on the Mac or on spider.
- Anything that mounts, benchmarks or fuzzes runs on spider (`ssh user@spider`, Linux x86_64, kernel 7.3).
- The Mac has no Docker.
