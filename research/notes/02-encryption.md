# Encryption

APFS has two encryption schemes that share on-disk structures. Software encryption keeps every key on the disk, wrapped by a password or recovery key, and can be unlocked on Linux. Hardware encryption, used for the internal storage of T2 and Apple silicon Macs and for iOS devices, binds the keys to the Secure Enclave of one machine and cannot be unlocked anywhere else. Apple's *Apple File System Reference* (last revised 2020-06-22, 181 pages) states on p. 135: "This document describes only software encryption." It names the structures and the order of operations. The blob format inside keybag entries, the KDF, the key sizes and the tweak arithmetic come from reverse-engineered code: apfs-fuse, libfsapfs, The Sleuth Kit (TSK) and hashcat's `apfs2hashcat.py`. Each claim below names its source.

Source shorthand: "Ref p. N" is the Apple reference; "APS" is Apple Platform Security (August 2026 edition); code is cited by file and function, with links under Sources.

## Key hierarchy for software encryption

Ref pp. 135–137 ("Accessing Encrypted Objects") gives the chain: a password or recovery key unwraps a key encryption key (KEK), the KEK unwraps the volume encryption key (VEK), and the VEK decrypts the file-system tree and file data. Combined with the code:

1. Read `nx_superblock_t.nx_keylocker` (a `prange_t`) and decrypt the container keybag with the container UUID (`nx_uuid`).
2. In it, find the entry for the volume UUID with tag `KB_TAG_VOLUME_KEY` (wrapped VEK) and the entry with tag `KB_TAG_VOLUME_UNLOCK_RECORDS` (a `prange_t` locating the volume keybag).
3. Decrypt the volume keybag with the volume UUID (`apfs_vol_uuid`). Each `KB_TAG_VOLUME_UNLOCK_RECORDS` entry in it is a wrapped KEK for one crypto user.
4. Derive a key from the password with PBKDF2-HMAC-SHA256 using the salt and iteration count stored in that entry, and unwrap the KEK with RFC 3394 AES key unwrap.
5. Unwrap the VEK with the KEK (RFC 3394). The VEK is the AES-XTS key for the volume.

### Keybag location and wrapping

| Item | Source says |
|---|---|
| Container keybag location | `nx_keylocker`, "The data at this location is an instance of `kb_locker_t`" (Ref p. 34). Code reads a `media_keybag_t`: an `obj_phys_t` header followed by `kb_locker_t` (Ref p. 147), with object type `OBJECT_TYPE_CONTAINER_KEYBAG` `'keys'` (0x6b657973). |
| Volume keybag location | The `prange_t` in the container keybag's `KB_TAG_VOLUME_UNLOCK_RECORDS` entry for that volume (Ref p. 148). Object type `OBJECT_TYPE_VOLUME_KEYBAG` `'recs'` (0x72656373). |
| Wrapping, per Apple | "Unwrap the container's keybag using the container's UUID, according to the algorithm described in RFC 3394" and the same for the volume keybag with the volume UUID (Ref p. 136). |
| Wrapping, per code | AES-XTS with 128-bit keys, the 16-byte UUID used as both key 1 and key 2, 512-byte units, unit number = physical block address × (block size / 512), counting up. apfs-fuse `KeyManager::DecryptBlocks`, libfsapfs `libfsapfs_volume_key_bag_read_file_io_handle`, hashcat `AES_decrypt`. |

We conclude the reference is wrong on this point: three independent implementations use AES-XTS for the keybag blocks, and RFC 3394 applies only to the keys inside. The UUID is not secret; the layer makes erasure cheap (Ref p. 136: destroying the UUID makes the keybag unreadable).

A keybag can also be stored in plaintext. apfs-fuse checks the raw object type before decrypting (`KeyManager::LoadKeybag`, flag `m_is_unencrypted`, added for "Apple M2 VM images"). libfsapfs issue #90 reports plaintext container and volume keybags on a macOS 14.8.7 guest and encrypted ones on 15.7.7. An implementation should test the raw block for the expected object type and a valid Fletcher-64 checksum, and decrypt only if that test fails.

### Keybag layout

`kb_locker_t` (Ref p. 144): `kl_version` (u16, `APFS_KEYBAG_VERSION` = 2), `kl_nkeys` (u16), `kl_nbytes` (u32), `padding[8]`, then `kl_entries[]`.

`keybag_entry_t` (Ref p. 146): `ke_uuid` (16 bytes), `ke_tag` (u16), `ke_keylen` (u16, below `APFS_VOL_KEYBAG_ENTRY_MAX_SIZE` = 512), `padding[4]`, `ke_keydata[]`. The reference does not state the entry alignment. apfs-fuse (`Keybag::GetKey`) and the libfsapfs format document both round each entry up to 16 bytes.

| Tag (Ref pp. 147–149) | Value | Meaning |
|---|---|---|
| `KB_TAG_UNKNOWN` | 0 | Never on disk |
| `KB_TAG_RESERVED_1` | 1 | Preserve |
| `KB_TAG_VOLUME_KEY` | 2 | Container keybag only: wrapped VEK |
| `KB_TAG_VOLUME_UNLOCK_RECORDS` | 3 | Container keybag: `prange_t` of the volume keybag. Volume keybag: wrapped KEK. macOS only |
| `KB_TAG_VOLUME_PASSPHRASE_HINT` | 4 | Volume keybag: hint as plain text. macOS only |
| `KB_TAG_WRAPPING_M_KEY` | 5 | "a key that's used to wrap a media key". iOS only |
| `KB_TAG_VOLUME_M_KEY` | 6 | "a key that's used to wrap media keys on this volume". iOS only |
| `KB_TAG_RESERVED_F8` | 0xF8 | Preserve |

`ke_uuid` is a volume UUID in the container keybag and a crypto-user UUID in the volume keybag (Ref p. 146).

### Crypto users and fixed UUIDs

The local `diskutil(8)` man page (macOS 27.2.1) describes three kinds of crypto user: the "Disk" user "whose UUID value always matches its Volume's UUID" (created when diskutil encrypts a volume with a passphrase), Open Directory users whose UUID is the account's GeneratedUID, and recovery users with "fixed-constant UUID values".

| UUID | Role | Source |
|---|---|---|
| volume UUID | Disk user | diskutil(8) |
| EBC6C064-0000-11AA-AA11-00306543ECAC | Personal recovery key | Ref p. 147, `APFS_FV_PERSONAL_RECOVERY_KEY_UUID` |
| C064EBC6-0000-11AA-AA11-00306543ECAC | Institutional recovery | TSK `apfs.cpp`, `unsupported_recovery_keys` (reverse engineered) |
| 2FA31400-BAFF-4DE7-AE2A-C3AA6E1FD340 | Institutional user | TSK, same list |
| 64C0C6EB-0000-11AA-AA11-00306543ECAC | iCloud recovery | TSK, same list |
| EC1C2AD9-B618-4ED6-BD8D-50F361C27507 | iCloud user | TSK, same list; hashcat `KNOWN_RECOVERY_UUIDS` |

The personal recovery key is used "the same way you use a user's password" (Ref p. 147). apfs-fuse and libfsapfs feed the recovery string through the same PBKDF2 path as a password. Unconfirmed: whether the hyphens of the printed key are part of the PBKDF2 input and how passwords are normalised (the code passes bytes as typed); test both against a real volume.

The institutional and iCloud recovery records are not documented. The reference says the iCloud key "isn't described in this document" (p. 135) and gives no format for the institutional one. `diskutil apfs unlockVolume -recoverykeychain` takes a keychain file holding the institutional identity, so that record is presumably wrapped to a certificate's public key (Unconfirmed). TSK calls all four non-personal UUIDs "unparsable recovery KEKs" and skips them; no source we opened decodes them.

### Wrapped KEK and VEK blobs (reverse engineered)

The reference says only that the key data "is the wrapped VEK" or "the wrapped KEK". The format below comes from apfs-fuse (`KeyManager::DecodeKeyHeader`, `DecodeKEK`, `DecodeVEK`), the libfsapfs format document, TSK (`wrapped_kek`, `init_crypto_info`) and hashcat (`TAG_DICT`). It is DER with context-specific tags:

```
30 len                       SEQUENCE
   80  integer               unknown (0 observed)
   81  32 bytes              HMAC-SHA256
   82  8 bytes               HMAC salt
   A3 len                    key blob
      80  integer            unknown
      81  16 bytes           UUID
      82  8 or 22 bytes      metadata: flags (u32 LE), 2 unknown bytes,
                             then 2 bytes or a 16-byte UUID
      83  40 bytes           wrapped key (RFC 3394)
      84  integer            PBKDF2 iteration count, big-endian (KEK records)
      85  16 bytes           PBKDF2 salt (KEK records)
```

The HMAC key is SHA-256 of the six bytes `01 16 20 17 15 05` followed by the 8-byte salt, and the HMAC covers the `A3` element (apfs-fuse `DecodeKeyHeader`; it logs a mismatch and continues).

| Flags | Meaning | Source |
|---|---|---|
| 0, or 0x10 | 256-bit path: PBKDF2 output 32 bytes, AES-256 key wrap, 32-byte KEK and VEK, all 40 bytes of field 83 used. 0x10 "seen in combination with recovery password" | apfs-fuse `GetVolumeKey`; libfsapfs doc; hashcat |
| bit 0x2 | 128-bit path for volumes converted from CoreStorage FileVault: PBKDF2 output 16 bytes, AES-128 key wrap, 16-byte KEK and VEK, first 24 bytes of field 83 used | apfs-fuse; libfsapfs; TSK `cs()` |
| bit 0x1 | Hardware crypto: the key cannot be unwrapped in software | apfs-fuse comment "1 = hw_crypt"; TSK `hw_crypt()` |

The iteration count is per record and must be read from field 84. Values in the sources opened: 20000 (hashcat's example hash for mode 18300), 111759 and 209067 (sample output in the apfs2hashcat README), 559440 (a macOS 26.5.2 guest, libfsapfs PR #89). Unconfirmed: how macOS chooses the count.

A successful RFC 3394 unwrap is recognised by the integrity value A6A6A6A6A6A6A6A6, which is the only password check available. With a CoreStorage-flagged VEK the second XTS key is derived: key 1 is the unwrapped 16 bytes and key 2 is the first 16 bytes of SHA-256(key 1 ‖ UUID from field 81 of the VEK blob) (apfs-fuse `GetVolumeKey`; TSK `APFSFileSystem::unlock`; libfsapfs `libfsapfs_key_encrypted_key_unlock_with_key`). The implementations differ on a 128-bit VEK under a 256-bit KEK: TSK uses the first 16 bytes of the KEK, apfs-fuse uses the KEK's own mode. Unconfirmed which is right; try both.

## Data encryption

### Cipher and tweak

The reference says to decrypt "using the VEK as an AES-XTS key and the value of `crypto_id` as the tweak" (p. 137) and nothing about key size or unit size. From code:

- The cipher is XTS-AES-128. The 32-byte VEK splits into key 1 (bytes 0–15) and key 2 (bytes 16–31): apfs-fuse `ApfsVolume::Init` calls `m_aes.SetKey(vek, vek + 0x10)` and `AesXts::SetKey` uses `AES::AES_128` for both; libfsapfs uses `LIBFSAPFS_ENCRYPTION_METHOD_AES_128_XTS`; TSK uses `aes_xts_decryptor::AES_128`. The "AES-256" in comments and flags refers to the key-wrap size, not the data cipher.
- The data unit is 512 bytes whatever the block size (apfs-fuse `encryption_block_size = 0x200`; libfsapfs `bytes_per_sector = 512`; TSK `APFS_CRYPTO_SW_BLKSIZE 512`). A 4096-byte block is eight units.
- The tweak is the 64-bit unit number, little-endian, in the low 8 bytes of a 16-byte block with the high 8 bytes zero (apfs-fuse `AesXts::Decrypt`: `tweak[0] = htole64(unit_no); tweak[1] = 0`). Unit number = base block number × (block size / 512), plus the unit index.
- For file-system tree nodes the base block number is the node's physical address from the volume object map (apfs-fuse `BTree::GetNode`).
- For file data it is `j_file_extent_val_t.crypto_id` plus the block index within the extent (apfs-fuse `ApfsDir::ReadFile`: `extent_crypto_id + blk_idx`). Ref p. 104: "If the APFS_FS_ONEKEY flag is set on the volume, this field contains the AES-XTS tweak value."

`crypto_id` normally equals `phys_block_num`. It differs when blocks were moved without re-encryption; the apfs-fuse comment in `BTree::GetNode` names CoreStorage conversion as the case. An implementation must therefore take the tweak from the extent record and never from the physical address. The reference contradicts itself here: p. 37 says that under `NX_CRYPTO_SW` every extent's `crypto_id` is `CRYPTO_SW_ID` (4), while p. 104 and the code treat it as the tweak. `j_dstream_t.default_crypto_id` is `CRYPTO_SW_ID` on software-encrypted volumes (Ref p. 107).

### What is encrypted

| Object | Encrypted | Basis |
|---|---|---|
| Container superblock, checkpoint areas, space manager, container object map, reaper | No | Read without a key by every implementation |
| Container and volume keybags | UUID-keyed AES-XTS, sometimes plaintext | Above |
| Volume superblock (`apfs_superblock_t`) | No | apfs-fuse reads it with tweak 0 before unlocking |
| Volume object map and its B-tree nodes | No | Physical objects read before the key is known |
| File-system tree nodes | Yes, when the object-map entry has `OMAP_VAL_ENCRYPTED` (0x4, Ref p. 48) | Ref p. 135; apfs-fuse `BTree::GetNode` |
| Extent-reference tree, snapshot metadata tree | No in apfs-fuse, which reads them by physical address without decryption | Unconfirmed in the reference |
| File data extents | Yes, when `crypto_id` is non-zero | apfs-fuse `ApfsVolume::ReadBlocks` skips decryption for tweak 0 |
| Extended-attribute data streams | Expected yes: they are data streams with the same extent records | Unconfirmed; not traced in code |
| Embedded extended attributes, inodes, directory records | Inside encrypted tree nodes | Follows from the above |

### Flags and records

- `apfs_fs_flags`: `APFS_FS_UNENCRYPTED` 0x1, `APFS_FS_ONEKEY` 0x8 ("Files on the volume are all encrypted using the volume encryption key", macOS only), and the mask `APFS_FS_CRYPTOFLAGS`, which on p. 63 also includes 0x2 (Ref pp. 61–63). Bit 0x2 is `APFS_FS_RESERVED_2` in the reference and `APFS_FS_EFFACEABLE` in apfs-fuse and linux-apfs-rw. `APFS_FS_PFK` (0x100) and `APFS_INCOMPAT_PFK` (0x40) are names invented in linux-apfs-rw ("Made-up name") for bits Apple lists as reserved. Do not treat them as Apple's.
- `nx_flags`: `NX_CRYPTO_SW` 0x4, "The container uses software cryptography" (Ref p. 37). TSK treats a container without this flag that holds an encrypted volume as hardware-encrypted (`APFSPool` constructor).
- `apfs_superblock_t.apfs_meta_crypto` is a `wrapped_meta_crypto_state_t` (Ref p. 54, p. 140): version 5, `persistent_class`, `key_os_version`, `key_revision`, no key.
- `j_crypto_val_t` records (`APFS_TYPE_CRYPTO_STATE`) hold a `wrapped_crypto_state_t` with `persistent_class`, `key_len` and `persistent_key[]` of at most `CP_MAX_WRAPPEDKEYSIZE` = 128 bytes (Ref pp. 137–139). On software-encrypted volumes the only such record is the placeholder `CRYPTO_SW_ID` = 4, whose fields are zero (Ref p. 144). `APFS_UNASSIGNED_CRYPTO_ID` (~0) marks clones that still share the original's state.
- `OBJ_ENCRYPTED` 0x10000000 is an object-type flag described only as "An encrypted object" (Ref p. 21).

### Encryption rolling

The reference lists `er_state_phys_t`, `er_phase_t`, `er_recovery_block_phys_t`, `gbitmap_phys_t` and the `ERSB_FLAG_*` constants (pp. 169–171) with "No overview available" for each. What it does document: `apfs_er_state_oid` is non-zero while a volume is being encrypted or decrypted (p. 58); the object-map flags `OMAP_ENCRYPTING`, `OMAP_DECRYPTING` and `OMAP_KEYROLLING` mark a transition (p. 49); and `OMAP_CRYPTO_GENERATION` on the map compared with `OMAP_VAL_CRYPTO_GENERATION` on each entry tells whether an object has been re-encrypted yet: "If this flag doesn't match the flag on the object map … Use the previous encryption configuration" (p. 48). `APFS_INCOMPAT_ENC_ROLLED` means the keys have changed at least once (p. 69).

No implementation we read handles a volume in mid-transition. apfs-fuse only dumps the state object and linux-apfs-rw refuses any volume with `APFS_INCOMPAT_ENC_ROLLED`. How file extents are tracked during a roll (`ersb_progress`, `ersb_tidemark_obj_id`, `ERSB_FLAG_CID_IS_TWEAK`) is undocumented. We conclude: refuse to mount, or mount read-only with a warning, when `apfs_er_state_oid` is non-zero or any of the three object-map transition flags is set.

## Per-file keys and hardware-encrypted volumes

Ref p. 135: hardware encryption "is used for internal storage on devices that support it, including macOS (with T2 security chip) and iOS devices", and "When hardware encryption is in use, only the kernel can interact with internal storage." Ref p. 136: "Volumes that use per-file encryption require hardware encryption." A volume without `APFS_FS_ONEKEY` stores a wrapped key per file or extent in `j_crypto_val_t` records, found through the extent's `crypto_id`, with a protection class in `persistent_class`: `PROTECTION_CLASS_A` 1 (complete), `B` 2 (unless open), `C` 3 (until first user authentication), `D` 4 (none), `F` 6 (non-persistent key), `M` 14 ("No overview available"), masked with `CP_EFFECTIVE_CLASSMASK` 0x1f (Ref pp. 142–143). The reference does not say how these keys are wrapped.

APS ("Data Protection in Apple devices") supplies the rest. The per-file key is wrapped with a class key and stored in the file's metadata. Metadata is encrypted with a file-system key that is wrapped by an effaceable or media key. Class keys are protected by the hardware UID and, for some classes, the passcode. "All wrapped file key handling occurs in the Secure Enclave". Unwrapping needs that device's Secure Enclave, so no off-device implementation can do it.

On Macs the model is closer to the software one. T2 (Apple T2 Security Chip Overview, 2018): "All APFS volumes are created with a volume key by default. Volume and metadata contents are encrypted with this volume key, which is wrapped with the class key. The class key is protected by a combination of the user's password and the hardware UID when FileVault is enabled." Apple silicon (APS): Data Protection "defaults to Class C … but uses a volume key rather than a per-extent or per-file key", and developers can opt in to per-file keys. On disk, such a volume's key blobs carry the hardware flag. libfsapfs PR #89 examined a macOS 26.5.2 Virtualization.framework guest with a known password: metadata flags 0x49 and 0x29, and PBKDF2 plus RFC 3394 unwrap "fails the A6A6A6A6A6A6A6A6 integrity check with the correct password". This is one third-party specimen; it agrees with Apple's description. APS adds that "all volume encryption keys are wrapped with a media key", which exists for fast erasure; the reference has `nx_mkb_locker` ("Wrapped media key", p. 35) and `OBJECT_TYPE_MEDIA_KEYBAG` with no further detail.

## Volume groups, sealed system volumes, Preboot and Recovery

- A startup container has Preboot, VM and Recovery volumes, each "unencrypted" per APS ("Role of Apple File System"), plus a System and a Data volume joined by `apfs_volume_group_id` (Ref p. 59; `APFS_VOL_ROLE_SYSTEM`, `APFS_VOL_ROLE_DATA`, `APFS_VOL_ROLE_PREBOOT`, `APFS_VOL_ROLE_RECOVERY`, `APFS_VOL_ROLE_VM`, pp. 63–65).
- macOS 10.15 with FileVault encrypts both System and Data. From macOS 11 the System volume is a sealed, signed snapshot and "no longer needs to be encrypted"; the Data volume stays encrypted (APS, "Signed system volume security"). A sealed volume has `APFS_INCOMPAT_SEALED_VOLUME`, a file-extent tree (`apfs_fext_tree_oid`) and integrity metadata (Ref p. 150). `fext_tree_val_t` has no `crypto_id`, and apfs-fuse reads sealed extents as plaintext.
- The keys for an encrypted Data volume are in the container keybag (entries under the Data volume's UUID) and in that volume's own keybag. Nothing on Preboot is needed for a software unlock. `APFS_VOL_ROLE_PREBOOT` "contains files needed to boot from an encrypted volume" (Ref p. 65). Unconfirmed: whether a 10.15 System and Data pair share one VEK.
- `APFS_VOL_ROLE_XART` and `APFS_VOL_ROLE_HARDWARE` volumes (Ref p. 65, "only on devices running iOS") also exist on Apple silicon Macs; diskutil(8) lists "X - XART (hardware security)".

## Changes across macOS versions

| Version | Change relevant to an implementer | Source |
|---|---|---|
| 10.13 | APFS and software encryption. Converted CoreStorage volumes keep 128-bit keys and extents whose `crypto_id` differs from the block address | apfs-fuse, TSK |
| T2 Macs | Internal storage hardware-encrypted, FileVault on or off | T2 overview (October 2018) |
| 10.15 | Volume groups, Data role, new role encoding; System and Data both encrypted | Ref pp. 59, 64; APS |
| 11 | Sealed System volume, no longer encrypted | APS |
| Apple silicon Macs | Hardware encryption with Sealed Key Protection; no Target Disk Mode | APS |
| 12.0.1 | Personal recovery key accepted at the login window on Apple silicon | Apple Platform Deployment |
| 14–15 | Plaintext keybags seen on a 14.8.7 guest, encrypted on 15.7.7 | libfsapfs #90 (third party) |
| 26 | Key-blob metadata (field 82) grows from 8 to 22 bytes; DER long-form lengths; the container VEK entry gains fields 86–88 and non-PBKDF2 contents in 84 and 85 (seen on a hardware-bound guest). FileVault unlock over SSH. FileVault on by default from 26.4 | libfsapfs PR #89 (third party); APS |
| 27 | No format change found in any source opened | Unconfirmed |

Apple's reference was last revised in June 2020 and covers nothing after the first macOS 11 structures. Unconfirmed: whether the 22-byte metadata also appears on software-encrypted external volumes written by macOS 26. apfs-fuse's `key_info_t` already allows 22 bytes, which suggests it predates macOS 26 on some volumes.

## Which volumes can be decrypted off the Mac

APS, "Volume encryption with FileVault": "Encryption of removable storage devices doesn't utilize the security capabilities of the Secure Enclave and instead is performed in the same manner as an Intel-based Mac without the T2 chip." APS, "The Secure Enclave": "On a Mac, only fully internal storage linked to the AES Engine receives this level of encryption", which excludes USB devices and "PCIe-based storage added to the 2019 Mac Pro". For internal storage, "The KEK is protected by a combination of the user's password and hardware UID when FileVault is turned on", which is why a password alone cannot decrypt a raw image, and with FileVault off "the volume is still encrypted but the volume encryption key is protected only by the hardware UID in the Secure Enclave."

| Volume | Key source | Password | Personal recovery key | Institutional key / keychain | Realistic Linux support | Source |
|---|---|---|---|---|---|---|
| External "APFS (Encrypted)", created on any Mac including T2 and Apple silicon | On-disk keybags | Yes | Yes if a record exists | Format undocumented | Full for reading. Writing is the same transform reversed; no implementation we read does it | APS; T2 overview "External media"; apfs-fuse |
| Encrypted Time Machine disk (APFS) | On-disk keybags | Yes | Same | Same | Same as external. Unconfirmed that Time Machine adds nothing to the format | Apple Time Machine guide; APS |
| Internal storage of an Intel Mac without T2, FileVault on | On-disk keybags | Yes, any enabled user | Yes | Needs the FileVaultMaster private key; record format undocumented | Password and recovery key: full. Institutional and iCloud: none | APS; Passware (vendor) |
| Third-party internal storage (2019 Mac Pro PCIe, non-original drives) | On-disk keybags | Yes | Yes | Same | Same as external | APS |
| Encrypted disk image holding APFS | Image header (`encrcdsa`): PBKDF2-HMAC-SHA1, 3DES-wrapped AES key, AES-CBC per chunk with IV = HMAC-SHA1(chunk index). The APFS inside may be encrypted again | Yes | n/a | n/a | Needs a separate image layer in userspace. Sparsebundle band encryption Unconfirmed | apfs-fuse `DiskImageFile::SetupEncryptionV2` |
| Internal SSD, T2 Mac, FileVault on | Secure Enclave: UID and password | No, from a raw image | No | No | None for a raw image | APS; T2 overview |
| Internal SSD, T2 Mac, FileVault off | Secure Enclave: UID only | No | No | No | None for a raw image | APS; T2 overview |
| Internal SSD, Apple silicon Mac, FileVault on or off | Secure Enclave: UID, password, Sealed Key Protection | No | No | No ("IRKs provide no functional value") | None | APS |
| Extra "APFS (Encrypted)" volume in the internal container of a T2 or Apple silicon Mac | Unconfirmed; the internal device is still behind the AES Engine | No | No | No | None | Eclectic Light (secondary) |
| macOS guest in Virtualization.framework | Virtual Secure Enclave outside the image | No | No | No | None | libfsapfs PR #89 (third party) |

Target Disk Mode on a T2 Mac "exposes the internal storage device as a raw, block-based storage device" (APS boot-mode table), and the T2 overview says password delays apply "at the Login Window or via Target Disk Mode" and "are enforced by the Secure Enclave coprocessor on the T2 chip". We infer that the target's T2 checks the password, not the host. Unconfirmed: the protocol a host uses to unlock a T2 Mac in Target Disk Mode, and whether a Linux host could speak it. Passware's documentation (vendor) says "A T2 chip decrypts data from the drive on the fly" and that an image cannot be acquired "by simply removing the storage". TSK carries a matching comment: T2 data cannot be decrypted, "if the data wasn't decrypted at acquisition time, then processing will likely fail". Images taken through the T2 may therefore hold plaintext while the flags still say encrypted, so a mount option that ignores the encryption flags is worth having.

Apple silicon has no Target Disk Mode ("target disk mode is no longer supported", APS "Managing FileVault"). Share Disk in recoveryOS makes the Mac appear under Network in the other Mac's Finder (Mac User Guide), which is file sharing and gives no block access. An external enclosure does not help either: the storage is unreadable without the Mac's own Secure Enclave. When FileVault is turned on later, "an anti-replay mechanism helps prevent the old key (based on hardware UID only) from being used" (APS); the glossary defines xART as "encrypted, authenticated persistent storage for the Secure Enclave with anti-replay capabilities".

iPhone and iPad volumes are out of scope: they use per-file keys wrapped by class keys held in the Secure Enclave (APS), the reference flags the relevant keybag tags as iOS-only, and nothing on the storage can be unwrapped off the device.

## Consequences for a Linux implementation

### Detecting what can be unlocked

Classify each volume before prompting: `APFS_FS_UNENCRYPTED` set means plaintext; `NX_CRYPTO_SW` set with `APFS_FS_ONEKEY` means software encryption; an encrypted volume in a container without `NX_CRYPTO_SW`, or key blobs with flag bit 0x1, means hardware encryption, which should be reported as "encrypted by this Mac's Secure Enclave; cannot be unlocked elsewhere". Volumes without `APFS_FS_ONEKEY` need per-file keys and are unsupported.

### Splitting unlock between userspace and kernel

| System | Who parses metadata and runs the KDF | How the key reaches the kernel | Source |
|---|---|---|---|
| dm-crypt | Userspace | Key in the table line, or `:<size>:logon:<description>` naming a kernel keyring key | Kernel dm-crypt.rst |
| cryptsetup BITLK | cryptsetup: "a password, a recovery passphrase, or a startup key must be provided", or a raw volume key file | dm table | cryptsetup(8) |
| dislocker | FUSE process, exposes a `dislocker-file` | Never | dislocker README |
| fscrypt | Userspace; users "must not directly use a password as a master key" | `FS_IOC_ADD_ENCRYPTION_KEY` ioctl | Kernel fscrypt.rst |
| ZFS | `zfs load-key`, then mount. "ZFS will not encrypt metadata related to the pool structure" | Own interface | zfs-load-key(8) |
| bcachefs | `bcachefs unlock`, scrypt | "added to your in-kernel keyring" | bcachefs docs |

ZFS is the closest analogue: one pool, plaintext pool metadata, a key per dataset. We conclude the unlock path should be a userspace tool that reads the two keybags from the block device, prompts, runs PBKDF2 and the unwraps, and places the 32-byte VEK in the kernel keyring as a `logon` key named by volume UUID. The kernel driver takes a mount option naming that key and never sees the password. The same library serves a FUSE build in-process. A raw-VEK key file is useful for tests and mirrors cryptsetup's `--volume-key-file`.

### Kernel crypto API fit

`crypto/xts.c` implements IEEE 1619 XTS; the 16-byte IV is encrypted with the second key to form the tweak. dm-crypt's `plain64` IV is "the 64-bit little-endian version of the sector number, padded with zeros" (`crypt_iv_plain64_gen`). That is exactly apfs-fuse's convention, so `xts(aes)` with a 32-byte key and an IV holding the little-endian unit number matches APFS. Two cautions:

- The data unit is 512 bytes, so each 4096-byte block is eight separate requests with consecutive IVs. One 4096-byte request gives wrong output after the first 512 bytes.
- `xts_verify_key` rejects a key whose halves are identical in FIPS mode or when `CRYPTO_TFM_REQ_FORBID_WEAK_KEYS` is set (`include/crypto/xts.h`). The keybag layer uses the UUID for both halves, which is another reason to decrypt keybags in userspace with a library that permits it.

### Device-mapper

A dm-crypt mapping with `aes-xts-plain64`, 512-byte sectors and no `iv_large_sectors`, starting at the container's first sector, computes the right transform for any block whose tweak base equals its physical address. It cannot be the design. Container metadata and object maps are plaintext, each volume has its own VEK, unencrypted volumes share the same block range, and extents whose `crypto_id` differs from their address need a tweak dm-crypt cannot know. Only the file system knows which key and tweak apply to a block, so decryption belongs in the driver's read path, after the object-map or extent lookup. A dm-crypt table is useful as a debugging cross-check for one volume.

### Unlock latency

Each candidate record costs one PBKDF2-HMAC-SHA256 run at that record's iteration count (20000 to 559440 in the samples above). A FileVault volume keybag holds one record per enabled user plus recovery records, and apfs-fuse and libfsapfs try the password against each in turn. Let the user name a crypto-user UUID, as `diskutil apfs unlockVolume -user` does, and otherwise try records in parallel. We have not measured timings. Password-recovery tools for this format exist (hashcat mode 18300, fed by `apfs2hashcat.py`), and the per-record iteration count is the whole cost of a guess.

### Key handling

- Read passwords from a TTY or a file descriptor. apfs-fuse accepts `-r passphrase` on the command line, which exposes it in the process list.
- Zero derived keys, KEK and VEK after use, as libfsapfs does with `memory_set` in `libfsapfs_internal_volume_unlock`; lock the pages in userspace; use `memzero_explicit` and `kfree_sensitive` in the kernel.
- Use `logon` keyring keys, whose "payload is only readable from kernel space" (kernel keys documentation), and revoke them on unmount.
- Never log key material. apfs-fuse prints the KEK and VEK under its crypto debug flag.

## Undocumented or unconfirmed

- Key-blob format, flag meanings, HMAC cookie, KDF and iteration counts: reverse engineered, absent from Apple's reference.
- Keybag wrapping: the reference says RFC 3394, code says AES-XTS.
- Institutional and iCloud recovery record formats; recovery-key string canonicalisation; password normalisation.
- Encryption rolling semantics for file extents; behaviour of `ERSB_FLAG_CID_IS_TWEAK`.
- Whether extent-reference and snapshot-metadata trees are ever encrypted.
- macOS 26 key-blob changes on software-encrypted external volumes; any macOS 27 change.
- Target Disk Mode unlock protocol on T2 Macs; encryption of extra internal volumes on T2 and Apple silicon Macs.
- Sparsebundle encryption details; whether Time Machine volumes differ from ordinary encrypted volumes.

## Sources

All accessed 2026-11-23.

Apple

- Apple File System Reference, revision 2020-06-22: https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
- Apple Platform Security, August 2026 (PDF): https://help.apple.com/pdf/security/en_US/apple-platform-security-guide.pdf
- APS, Volume encryption with FileVault in macOS (published 2026-01-28): https://support.apple.com/guide/security/volume-encryption-with-filevault-sec4c6dc1b6e/web
- APS, Managing FileVault in macOS (2026-01-28): https://support.apple.com/guide/security/managing-filevault-sec8447f5049/web
- APS, The Secure Enclave: https://support.apple.com/guide/security/the-secure-enclave-sec59b0b31ff/web
- APS, Sealed Key Protection (2021-05-17): https://support.apple.com/guide/security/sealed-key-protection-skp-secdc7c6c88e/web
- APS, Role of Apple File System (2024-12-19): https://support.apple.com/guide/security/role-of-apple-file-system-seca6147599e/web
- APS, Data Protection overview (2026-08-03): https://support.apple.com/guide/security/data-protection-overview-secf6276da8a/web
- APS, Data Protection classes (2024-12-19): https://support.apple.com/guide/security/data-protection-classes-secb010e978a/web
- APS, Signed system volume security (2022-05-13): https://support.apple.com/guide/security/signed-system-volume-security-secd698747c9/web
- Apple T2 Security Chip Security Overview, October 2018: https://www.apple.com/kr/mac/docs/Apple_T2_Security_Chip_Overview.pdf
- Apple Platform Deployment, Intro to FileVault (2026-09-17): https://support.apple.com/guide/deployment/intro-to-filevault-dep82064ec40/web
- Apple Platform Deployment, Manage FileVault with device management (2026-09-17): https://support.apple.com/guide/deployment/manage-filevault-with-device-management-dep0a2cb7686/web
- Mac User Guide, Transfer files between a Mac with Apple silicon and another Mac: https://support.apple.com/guide/mac-help/transfer-files-a-mac-apple-silicon-mchlb37e8ca7/15.0/mac/15.0
- Mac User Guide, Keep your Time Machine backup disk secure: https://support.apple.com/guide/mac-help/keep-your-time-machine-backup-disk-secure-mh21241/mac
- Disk Utility User Guide, Encrypt and protect a storage device with a password: https://support.apple.com/guide/disk-utility/encrypt-protect-a-storage-device-password-dskutl35612/mac
- diskutil(8) man page as installed on macOS 27.2.1 (build 26B131), sections `apfs unlockVolume` and `apfs listCryptoUsers`; read locally, no URL

Code and format documentation (reverse engineered)

- apfs-fuse at commit 66b86bd: https://github.com/sgan81/apfs-fuse/blob/66b86bd525e8cb90f9012543be89b1f092b75cf3/ApfsLib/KeyMgmt.cpp (`KeyManager::LoadKeybag`, `DecryptBlocks`, `GetVolumeKey`, `DecodeKeyHeader`, `DecodeKEK`, `DecodeVEK`, `Keybag::GetKey`); `Crypto/AesXts.cpp` (`AesXts::SetKey`, `Decrypt`): https://github.com/sgan81/apfs-fuse/blob/66b86bd525e8cb90f9012543be89b1f092b75cf3/Crypto/AesXts.cpp; `ApfsLib/ApfsVolume.cpp` (`Init`, `ReadBlocks`), `ApfsLib/BTree.cpp` (`GetNode`), `ApfsLib/ApfsDir.cpp` (`ReadFile`), `ApfsLib/DiskImageFile.cpp` (`SetupEncryptionV1`, `SetupEncryptionV2`), `ApfsLib/DiskStruct.h`, README: https://github.com/sgan81/apfs-fuse/tree/66b86bd525e8cb90f9012543be89b1f092b75cf3
- libfsapfs at commit 4456366: format document https://github.com/libyal/libfsapfs/blob/4456366ccaf586a7ff54c8cbf6a42f38a9ac8f4b/documentation/Apple%20File%20System%20(APFS).asciidoc; `libfsapfs_key_encrypted_key.c` (`_read_data`, `_unlock_with_password`, `_unlock_with_key`), `libfsapfs_volume_key_bag.c` (`_read_file_io_handle`, `_get_volume_key`), `libfsapfs_volume.c` (`libfsapfs_internal_volume_unlock`), `libfsapfs_data_block.c`: https://github.com/libyal/libfsapfs/tree/4456366ccaf586a7ff54c8cbf6a42f38a9ac8f4b/libfsapfs
- libfsapfs PR #89, macOS 26 keybags: https://github.com/libyal/libfsapfs/pull/89; issue #90 and PR #91, plaintext keybags: https://github.com/libyal/libfsapfs/issues/90, https://github.com/libyal/libfsapfs/pull/91
- The Sleuth Kit, develop branch at 424ee3c: `tsk/fs/apfs.cpp` (`APFSFileSystem::init_crypto_info`, `unlock`, `APFSBlock::decrypt`, `unsupported_recovery_keys`): https://github.com/sleuthkit/sleuthkit/blob/develop/tsk/fs/apfs.cpp; `tsk/fs/tsk_apfs.hpp`, `tsk/pool/apfs_pool.cpp`, `tsk/util/crypto.cpp`: https://github.com/sleuthkit/sleuthkit/tree/develop/tsk
- hashcat, master at f4a6331: `tools/apfs2hashcat.py` https://github.com/hashcat/hashcat/blob/master/tools/apfs2hashcat.py; `src/modules/module_18300.c` https://github.com/hashcat/hashcat/blob/master/src/modules/module_18300.c
- apfs2hashcat (apfs-fuse fork) README: https://github.com/Banaanhangwagen/apfs2hashcat
- linux-apfs-rw at commit 6cf6de8: `apfs_raw.h`, `super.c`, README ("Encryption is not yet implemented even in read-only mode"): https://github.com/linux-apfs/linux-apfs-rw/tree/6cf6de8ad6fa4cb634a700b5d0436d73ee01942c

Linux

- `include/crypto/xts.h` (`__xts_verify_key`): https://github.com/torvalds/linux/blob/master/include/crypto/xts.h
- `crypto/xts.c`: https://github.com/torvalds/linux/blob/master/crypto/xts.c
- `drivers/md/dm-crypt.c` (`crypt_iv_plain64_gen`, `crypt_set_keyring_key`): https://github.com/torvalds/linux/blob/master/drivers/md/dm-crypt.c
- dm-crypt documentation: https://github.com/torvalds/linux/blob/master/Documentation/admin-guide/device-mapper/dm-crypt.rst
- fscrypt documentation: https://github.com/torvalds/linux/blob/master/Documentation/filesystems/fscrypt.rst
- Kernel key retention service, "logon" key type: https://github.com/torvalds/linux/blob/master/Documentation/security/keys/core.rst
- cryptsetup(8), BITLK extension: https://man7.org/linux/man-pages/man8/cryptsetup.8.html
- dislocker README: https://github.com/Aorimn/dislocker
- zfs-load-key(8): https://openzfs.github.io/openzfs-docs/man/master/8/zfs-load-key.8.html
- bcachefs encryption: https://bcachefs-docs.readthedocs.io/en/latest/feat-encryption.html

Vendor and secondary (corroboration only)

- Passware, "From FileVault to T2: How to Deal with Native Apple Encryption" (forensic-tool vendor): https://support.passware.com/hc/en-us/articles/21317262862231
- The Eclectic Light Company, "How keys are used in FileVault and encryption", 2025-06-25 (secondary): https://eclecticlight.co/2025/06/25/how-keys-are-used-in-filevault-and-encryption/

Not opened: Hansen and Toolan, "Decoding the APFS file system", Digital Investigation 22 (2017), and the Forensic Focus copy of the Passware article (HTTP 403). Nothing in these notes relies on them.
