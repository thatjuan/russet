# Keybags and key blobs on macOS 27.2.1

This page records what macOS 27.2.1 (26B131) writes in the container and volume keybags of a software-encrypted volume, read byte by byte from the fixtures `enc-new` (encrypted when created) and `enc-rolled` (encrypted after it was filled). Both unlock with the procedure in `research/notes/02-encryption.md`, unchanged. Where the bytes differ from that note or from Apple's reference, the section says so.

`russet-core` implements this page in `src/crypto/`.

## Where the keybags are and how they are wrapped

`nx_flags` is `0x4` (`NX_CRYPTO_SW`) in both containers. `nx_keylocker` names one block: block 180 in `enc-new`, block 398 in `enc-rolled`. `nx_mkb_locker` is zero.

Neither keybag is stored in plaintext. Both are XTS-AES-128 with the 16-byte UUID as key 1 and key 2, in 512-byte units numbered from the block address × 8 (block size 4096). The container keybag uses `nx_uuid`; the volume keybag uses the volume's `apfs_vol_uuid`. After decryption the object checksum verifies. Apple's reference says the keybags are wrapped with RFC 3394; on these volumes they are not.

A reader should still test the raw block first: when the type word and checksum are already valid, the keybag is plaintext (the note cites macOS 14 guests that do this).

## Object header

The 32-byte object header is ordinary, except for the type. `type_and_flags` holds the four bytes `73 79 65 6b` (`'keys'` as a little-endian word, 0x6b657973) in the container keybag and `73 63 65 72` (`'recs'`) in the volume keybag. The value fills all 32 bits, so the usual split into a 16-bit type and 16 bits of flags does not apply; compare the whole word. `subtype` and `oid` are zero, and `xid` is the transaction that last wrote the keybag: 6 for both of `enc-new`'s keybags, 3 for both of `enc-rolled`'s.

## Locker header

At byte 32, 16 bytes:

| Offset | Size | Field | Observed |
|---|---|---|---|
| 32 | 2 | `kl_version` | 2 |
| 34 | 2 | `kl_nkeys` | 1 or 2 |
| 36 | 4 | `kl_nbytes` | 224, or 192 for one entry |
| 40 | 8 | padding | zero |

`kl_nbytes` counts from the start of the locker header (byte 32) to the end of the last entry, including that entry's padding to 16 bytes. In `enc-new`'s container keybag the second entry ends at byte 244, is padded to 256, and `kl_nbytes` is 256 − 32 = 224.

## Entries

Entries begin at byte 48. Each has a 24-byte header followed by `ke_keylen` bytes of data:

| Offset | Size | Field |
|---|---|---|
| 0 | 16 | `ke_uuid` |
| 16 | 2 | `ke_tag` |
| 18 | 2 | `ke_keylen` |
| 20 | 4 | padding, zero |
| 24 | `ke_keylen` | `ke_keydata` |

The next entry starts at the next multiple of 16 bytes, counted from the start of the object. This matches the note.

The padding between entries is not always zero. In both container keybags, the 12 bytes after the volume-key entry are left over from the volume keybag's record: in `enc-new` they are `47 84 03 01 86 a0 85 10 50 b4 71 e9`, which is the last byte of that record's wrapped key, its iteration-count field, and the tag, length and first four bytes of its PBKDF2 salt. A parser that requires zero padding rejects these keybags; ours ignores padding.

Entries in the container keybag, under the volume UUID:

| Tag | `ke_keylen` | Contents |
|---|---|---|
| 3 (`KB_TAG_VOLUME_UNLOCK_RECORDS`) | 16 | `prange_t` of the volume keybag: block 179 or 396, one block |
| 2 (`KB_TAG_VOLUME_KEY`) | 124 | key blob of the wrapped volume key |

Entries in the volume keybag:

| Tag | `ke_keylen` | `ke_uuid` | Contents |
|---|---|---|---|
| 3 | 148 | the volume UUID (the "disk" user) | key blob of the wrapped key-encryption key |
| 4 (`KB_TAG_VOLUME_PASSPHRASE_HINT`) | 4 | the volume UUID | `hint` as plain UTF-8; `enc-new` only, since only it was given a hint |

## Key blobs

Both blobs are the DER structure in the note, with the same fields and no others. Every element uses a one-byte tag. Every length is short-form except the outer `SEQUENCE` of the key-encryption-key blob, which is `30 81 91` (145 bytes).

| Field | Volume key (tag 2) | Key-encryption key (tag 3) |
|---|---|---|
| `30` SEQUENCE | 122 bytes | 145 bytes, long-form length |
| `80` | 1 byte, 0 | 1 byte, 0 |
| `81` HMAC-SHA256 | 32 bytes | 32 bytes |
| `82` HMAC salt | 8 bytes | 8 bytes |
| `A3` key blob | 73 bytes | 96 bytes |
| `A3`/`80` | 1 byte, 0 | 1 byte, 0 |
| `A3`/`81` UUID | 16 bytes, the volume UUID | 16 bytes, the volume UUID |
| `A3`/`82` metadata | 8 bytes | 8 bytes |
| `A3`/`83` wrapped key | 40 bytes | 40 bytes |
| `A3`/`84` PBKDF2 iterations | absent | 3 bytes, `01 86 a0` = 100,000 |
| `A3`/`85` PBKDF2 salt | absent | 16 bytes |

Field `82` of the inner blob is 8 bytes, never 22. Its bytes are:

| Bytes | Volume key | Key-encryption key |
|---|---|---|
| 0–3, flags, little-endian | 0 | 0 |
| 4–5 | `01 00` | `02 00` |
| 6–7 | `dc d5` in `enc-new`, `1e 48` in `enc-rolled` | the same as the volume key's |

Flags of 0 select the 256-bit path. Bytes 4–5 look like a key-kind marker (1 for a volume key, 2 for a key-encryption key); bytes 6–7 are equal within a volume and differ between volumes. Neither pair is needed to unlock. The macOS 26 changes the note lists for a hardware-bound guest (22-byte metadata, long-form lengths inside the blob, fields 86 to 88 in the volume-key blob) do not appear on these software-encrypted volumes.

The HMAC verifies on all four blobs. Its key is SHA-256 of `01 16 20 17 15 05` followed by the 8-byte salt in field `82`, and it covers the whole `A3` element, including its tag and length bytes. Computed over the contents alone, it does not match.

The `enc-new` key-encryption-key record, annotated:

```
30 81 91                      SEQUENCE, 145 bytes
  80 01 00
  81 20 f5c1a050…12d172ad     HMAC-SHA256
  82 08 b2c5c8f0530b4a2e      HMAC salt
  a3 60                       96 bytes
    80 01 00
    81 10 e3d9dd3e…c2150bdc   volume UUID
    82 08 00000000 0200 dcd5  flags, kind, per-volume bytes
    83 28 fa0e1247…e20db447   wrapped KEK, 40 bytes
    84 03 0186a0              100,000 iterations
    85 10 50b471e9…e0d47f7b   PBKDF2 salt
```

## Unlock

On both fixtures:

1. PBKDF2-HMAC-SHA256 over the passphrase, with the record's salt and 100,000 iterations, gives 32 bytes.
2. RFC 3394 unwrap of the 40-byte field `83` with AES-256 and that key passes the A6A6A6A6A6A6A6A6 check and gives a 32-byte key-encryption key.
3. RFC 3394 unwrap of the volume-key blob's field `83` with the key-encryption key gives the 32-byte volume key.
4. Bytes 0–15 and 16–31 of the volume key are XTS keys 1 and 2. The catalog root, found through the volume's object map, decrypts with tweak base = its physical block × 8 and its checksum verifies.

A wrong passphrase fails step 2.

The passphrase is used as the bytes given. Both fixture passphrases are ASCII, so their NFC and NFD forms are the same bytes, and the fixtures cannot tell whether macOS normalises a password. `unlock` tries the bytes as given, then NFC, then NFD; a fixture with a non-ASCII passphrase would settle the order.

## Encrypted metadata

The volume superblock and the volume object map are plaintext. Every entry of the volume object map carries `OMAP_VAL_ENCRYPTED` (0x4): 20 entries in `enc-new`, 19 in `enc-rolled`. `om_flags` is zero in both, so no transition is in progress.

After decryption, the catalog root's `type_and_flags` is 0x10000002: `OBJECT_TYPE_BTREE` with `OBJ_ENCRYPTED` (0x10000000) set. Readers that mask the type to 16 bits see an ordinary root node.

`apfs_meta_crypto` is the same in both volumes: major version 5, minor version 0, flags 0, `persistent_class` 6, `key_os_version` 0x1a420083, `key_revision` 1.

## The rolled volume

`enc-rolled` has `APFS_INCOMPAT_ENC_ROLLED` (0x4) set in its incompatible features (0x5 with case insensitivity), `apfs_er_state_oid` zero and `om_flags` zero. Its keybags have the same layout as `enc-new`'s, and it unlocks the same way. The flag alone is therefore no reason to refuse a volume; `russet` refuses as "in transition" only when `apfs_er_state_oid` is non-zero or the object map has `OMAP_ENCRYPTING`, `OMAP_DECRYPTING` or `OMAP_KEYROLLING`.

## Paths implemented without real media

The fixtures exercise only the disk user and the 256-bit path. Three further paths follow the note and are covered by unit tests built with our own wrap code, never by a volume macOS made:

- **Personal recovery key.** A record under `EBC6C064-0000-11AA-AA11-00306543ECAC` is unlocked like a password. The string is tried as given and, when it has the shape of six hyphen-separated groups of four characters, also without hyphens. No recovery-key volume exists yet (#10), so which form macOS feeds to PBKDF2 is unproven.
- **The fixed UUIDs.** They are compared in the byte order in which they are written. The volume UUID, the one UUID seen on disk, is stored that way; the recovery UUIDs are unconfirmed.
- **The 128-bit path** for volumes converted from CoreStorage (flag 0x2): PBKDF2 gives 16 bytes, AES-128 unwraps the first 24 bytes of field `83`, and XTS key 2 is the first 16 bytes of SHA-256 of key 1 followed by the volume-key blob's UUID. With a 256-bit key-encryption key, both the whole key and its first 16 bytes are tried, and the one whose result decrypts the catalog root wins. Untested: no fixture.

## Classification

`russet info` reports each volume as:

| State | Rule |
|---|---|
| in transition | `apfs_er_state_oid` non-zero, or `om_flags` has `OMAP_ENCRYPTING`, `OMAP_DECRYPTING` or `OMAP_KEYROLLING` |
| unencrypted | `APFS_FS_UNENCRYPTED` set |
| hardware-bound | the container lacks `NX_CRYPTO_SW`, or a key blob has flag 0x1 |
| per-file keys | encrypted without `APFS_FS_ONEKEY` |
| software-encrypted | everything else, with its unlock records |

Records are named by UUID: the volume UUID is the disk user, the five fixed UUIDs in the note are the personal recovery key, institutional and iCloud records, any other UUID is an Open Directory user, and a record whose blob does not decode is unknown. Only disk users, users and the personal recovery key are tried.
