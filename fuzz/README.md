# Fuzzing

The reader takes disks from strangers, so every input must end in an error: never a panic, a hang or runaway memory. These `cargo fuzz` targets cover each piece of code that parses bytes from a disk. The bodies of the parser targets are in `crates/russet-core/src/fuzz.rs`, so that `cargo test` can replay the inputs that once failed (`crates/russet-core/tests/regress/`).

| Target | Input | Exercises |
|---|---|---|
| `container_open` | an image of up to 4 MiB | superblock, checkpoint scan, object map, volume list, encryption state, snapshot lists, space manager |
| `btree_node` | one node, 4 to 64 KiB | `Node::decode` with variable-size entries and with the fixed sizes of the object map and the free queue, every key and value accessor, a seek and a scan through it as a one-node tree |
| `catalog_walk` | an image of up to 4 MiB | the first volume that is not refused, walked to depth 8 (2048 entries at most): 64 KiB of every file and every attribute, symlinks, lookups, `statfs`, snapshots |
| `catalog_record` | a selector byte, a 16-bit key length, the key, the value | inode, directory entry, attribute, file extent and file-extent-tree records on their own, and key comparison; the selector's high nibble picks the name rule |
| `keybag` | one or two blocks, then a 16-byte UUID | keybag decryption, entry parsing, key blobs and the DER reader, record kinds |
| `unlock` | an image of up to 4 MiB, then the passphrase | classification and unlock, up to the check that the key decrypts the catalog root |
| `decmpfs` | a 16-bit length, the `com.apple.decmpfs` value, the resource fork | the inline payload, the chunk index and a read through it |
| `gpt` | a disk of up to 64 KiB | partition discovery |
| `decode_zlib`, `decode_lzvn`, `decode_lzfse`, `decode_lzbitmap` | compressed bytes | each codec into a 64 KiB buffer |
| `operation_sequence` | seed, fixture, length, damage selector and operation edits | [writer operations against the model](../harness/opfuzz/README.md) on clean and damaged images |

Inputs with a second part put it after the image's last whole 4096-byte block.

## The checksum mutator

A random flip in a metadata block breaks its Fletcher-64 checksum, and the reader rejects the block before any interesting code runs. `container_open`, `btree_node`, `catalog_walk`, `keybag` and `unlock` therefore use a custom mutator: libFuzzer's own mutation, then, with probability one half, a fresh checksum on every 4096-byte block whose first eight bytes are not zero. The other half stays unrepaired, so the checksum path is fuzzed too.

`cargo fuzz` builds with `--cfg fuzzing`, under which russet-core takes two shortcuts:

- An encrypted volume opened with the all-zero key is read without decrypting. `catalog_walk` opens encrypted volumes that way, and its encrypted seed holds the metadata in plaintext, so that mutations reach the catalog decoders.
- PBKDF2 runs one round whatever the record asks, so that `unlock` gets past the key derivation in microseconds. Its seed's key-encryption key is wrapped again to match.

## Seeds

`seeds/images/` holds three 2 MiB containers that `fixtures/make.sh tiny` builds on a Mac: `tiny-ci` (case-insensitive), `tiny-cs` (case-sensitive) and `tiny-enc` (encrypted, passphrase `tiny-passphrase`). Each has a plain file, a file with extents, a compressed file inline and one in its resource fork, small and stream attributes, a symlink and a directory of 50 entries. macOS mounts a 1 MiB container but refuses to write to it.

`cargo run -p russet-core --example fuzz-seeds` cuts the other seeds from those images and from the `compressed` and `gpt` fixtures into `seeds/<target>/`: B-tree nodes, catalog records, decmpfs attributes with their forks, keybags, the first 34 sectors of a GPT, the plaintext copy of `tiny-enc` for `catalog_walk` and the rewrapped copy for `unlock`. The codec targets are seeded from `fixtures/codecs/`.

## Running

On spider, which has a nightly toolchain and `cargo-fuzz` (see `AGENTS.md`):

```sh
cargo xtask fuzz catalog_walk 3600                       # one target, one hour, 4 workers
cargo xtask spider -- fuzz/run.sh 3600                   # every target at once
cargo xtask spider -- env JOBS=8 fuzz/run.sh 600 unlock gpt  # 8 workers each
cargo xtask spider -- fuzz/coverage.sh                   # coverage of each corpus
```

Each input may use 2 GiB and 10 seconds. The builds have no sanitizer: russet-core and russet-codecs forbid unsafe code, and AddressSanitizer's allocator made the whole-image targets ten times slower (`SANITIZER=address` brings it back). Every worker runs one rayon thread. `run.sh` keeps going after a crash, timeout or out-of-memory report, saves the input in `artifacts/<target>/` and fails at the end if any target left one. What a run finds stays in `corpus/<target>/` on spider for the next run. Logs are in `logs/`.

For a failure: `cargo +nightly fuzz tmin <target> <artifact>` minimises it, then fix the bug and commit the minimised input as `crates/russet-core/tests/regress/<target>/<bug>`.

## Last run

The clean hour of #15, on spider (Ryzen 9 9955HX, 32 threads) on 2026-11-24 from 04:53 to 05:54 UTC: all eight parser targets at once, four workers each, after an hour on the same targets and corpora that found nothing either. No target left a crash, timeout or out-of-memory input. Coverage is the `TOTAL` line of `llvm-cov report` over russet-core and russet-codecs for each target's corpus and seeds afterwards (`fuzz/coverage.sh`).

| Target | Inputs run | exec/s at the end | Regions | Functions | Lines |
|---|---:|---:|---:|---:|---:|
| `container_open` | 3,481,661 | 294 | 25.72% (1,184 of 4,603) | 31.12% (145 of 466) | 28.88% (991 of 3,432) |
| `btree_node` | 1,354,406,606 | 136,145 | 12.25% (564 of 4,603) | 14.16% (66 of 466) | 13.11% (450 of 3,432) |
| `catalog_walk` | 4,277,261 | 849 | 59.22% (2,726 of 4,603) | 65.24% (304 of 466) | 63.78% (2,189 of 3,432) |
| `catalog_record` | 15,356,378 | 1,112 | 20.29% (934 of 4,603) | 19.31% (90 of 466) | 20.54% (705 of 3,432) |
| `keybag` | 1,136,517,975 | 88,276 | 8.04% (370 of 4,603) | 10.30% (48 of 466) | 8.30% (285 of 3,432) |
| `unlock` | 1,771,274 | 156 | 25.24% (1,162 of 4,603) | 31.12% (145 of 466) | 27.97% (960 of 3,432) |
| `decmpfs` | 87,583,513 | 4,516 | 17.03% (784 of 4,603) | 12.66% (59 of 466) | 16.93% (581 of 3,432) |
| `gpt` | 2,934,040,203 | 166,141 | 2.80% (129 of 4,603) | 3.43% (16 of 466) | 3.09% (106 of 3,432) |
