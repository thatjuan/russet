# Names

How `russet-core` compares and hashes file names (`crates/russet-core/src/names.rs`), and what the fixtures confirm. Sources: Apple's *Apple File System Reference* (2020-06-22), pages 78–79 (`j_drec_hashed_key_t`) and 69 (`APFS_INCOMPAT_NORMALIZATION_INSENSITIVE`), the fixtures in `fixtures/out/`, and one scratch image described below.

## Which volumes hash their names

A volume with `APFS_INCOMPAT_CASE_INSENSITIVE` (0x1) or `APFS_INCOMPAT_NORMALIZATION_INSENSITIVE` (0x8) keys its directory entries with `j_drec_hashed_key_t`: the 64-bit header, a 32-bit word with the name's length (including its NUL) in the low 10 bits and a 22-bit hash above them, then the NUL-terminated name. Any other volume uses `j_drec_key_t`, with a 16-bit length instead of the word.

Every fixture has hashed keys: `plain-ci`, `gpt`, `compressed`, `enc-new` and `enc-rolled` are case-insensitive, and `plain-cs` is case-sensitive and normalisation-insensitive (macOS 27 sets 0x8 on case-sensitive volumes). No fixture has unhashed keys; for those only the key decoding and ordering are tested, on hand-built keys.

| Volume flags | Rule | Two names are the same when |
|---|---|---|
| case-insensitive | `CaseInsensitive` | NFD(fold(NFD(name))) are equal |
| normalisation-insensitive only | `NormalizationInsensitive` | NFD(name) are equal |
| neither | `Exact` | the bytes are equal |

## The hash

For a name that is valid UTF-8:

1. Take its canonical form under the volume's rule (the table above).
2. Write each code point as a little-endian 32-bit value. No terminating NUL is hashed, although the reference describes a null-terminated UTF-32 string.
3. Compute standard CRC-32C (initial value and final XOR `0xffffffff`; the `crc32c` crate), complement it, and keep the low 22 bits.

The stored hash of every directory entry in the four unencrypted fixtures (5,111 in `plain-ci`) matches this; `stored_name_hashes_match_ours` in `crates/russet-core/tests/catalog.rs` checks it on each run. Including the NUL gives different hashes.

## Case folding

The reference says only that case-insensitive names are hashed after NFD. We apply full Unicode case folding (`CaseFolding.txt` statuses C and F, without the Turkic T mappings) through the `caseless` crate, between two NFD passes, as Unicode's canonical caseless match does.

The fixtures hold only ASCII names and lower-case `é`, so they cannot tell full from simple folding. A scratch case-insensitive image made with `hdiutil create -fs APFS` on macOS 27.2.1 and then deleted settled most of it:

- macOS's own lookup treats `ß` as `ss`, `ẞ` as `ss` and `ß`, `ﬁ` as `fi`, Kelvin sign `K` as `k`, final `ς` as `σ`, `İ` (U+0130) as `i̇` (i + U+0307) and not as `i`, Georgian Mtavruli U+1C90 as U+10D0, Cherokee U+AB70 as U+13A0, and Vithkuqi U+10597 as U+10570. That is full folding, no Turkic mappings, and tables at Unicode 14 or later.
- The stored hashes of all 23 names created there, including those above and ǅ, Å (U+212B), Ω (U+2126), U+0345, և, ı and Adlam U+1E900, match ours.

## Unicode versions

`unicode-normalization` 0.1.26 carries Unicode 18.0 tables and `caseless` 0.2.2 Unicode 16.0. Apple fixes its tables at a version it does not publish; from the Vithkuqi result it is at least 14. A name containing a character whose decomposition or folding was added or changed after Apple's version would hash differently here and not be found by `lookup`, though it still lists through `read_dir`. No name in the fixtures fails to resolve. The open question is #23.

## Lookup

`Volume::lookup` decodes the name as UTF-8 (a name that is not valid UTF-8 is not found on a hashed volume), computes its canonical form and hash, seeks to the directory's entries with that hash, and compares each candidate's canonical form with the wanted one. On an `Exact` volume it seeks to the exact name.
