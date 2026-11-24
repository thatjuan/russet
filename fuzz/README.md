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

## Coverage

The `TOTAL` line of `llvm-cov report` over russet-core and russet-codecs for each target's corpus and seeds after its last clean hour, from `fuzz/coverage.sh`: regions, then functions, then lines, each as missed of total and the percentage covered.

COVERAGE-TABLE
