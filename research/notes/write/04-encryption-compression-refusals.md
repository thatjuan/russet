# Writing: encrypted volumes, compression, and what to refuse

"Ref p. N" is a page of Apple's *Apple File System Reference* [R1]. A fixture is a raw image in `fixtures/out/`, written by macOS 27.2.1 (26B131). A file-level test ran on ordinary files on this Mac, also macOS 27.2.1. "XNU" is `bsd/kern/decmpfs.c` at xnu-12377.121.6, the newest public tag, from the macOS 26 line (APSL, facts only). "fsck strings" are message texts read out of the `fsck_apfs` binary of macOS 27.2.1 with `strings`; the program was not run, so whether each is a warning or an error is Unconfirmed.

## A. Writing to software-encrypted volumes

### What the fixtures show

A throwaway program built on `russet-core` walked the catalog, the object map and the extent-reference tree of `enc-new`, `enc-rolled` and the encrypted volume of `multi` (MultiEnc), with the plain volume MultiCI as a control. Read with the tweak from their extents, all 23 files of each encrypted volume match the manifest hashes.

| | enc-new | enc-rolled | MultiEnc | MultiCI (plain) |
|---|---|---|---|---|
| Extents with data | 27 | 24 | 24 | 23 |
| `crypto_id` equals the first physical block | 27 of 27 | 24 of 24 | 24 of 24 | all 0 |
| Top byte of `len_and_flags` on those extents | 0x01 | 0x01 | 0x01 | 0 |
| Hole extent of the sparse file | block 0, `crypto_id` 0, flag 0 | same | same | same |
| `default_crypto_id`, file and attribute streams | 4 | 4 | 4 | 0 |
| Crypto-state records | one: id 4, `refcnt` 1, all else zero | same | same | none |
| `default_protection_class` of regular files | 3 | 0 | 3 | 0 |
| Object-map value flags of catalog nodes | 0x4 on 20 of 20 | 0x4 on 19 of 19 | 0x4 on 19 of 19 | 0 |
| Catalog nodes | decrypt with tweak = physical block; type word has 0x10000000 | same | same | plaintext |
| Volume superblock, object map and its tree, extent-reference tree, snapshot-metadata tree | plaintext | plaintext | plaintext | plaintext |

Further observations:

- The reference count of the id-4 record is 1 on volumes with 23 to 26 data streams. It does not count files.
- A clone made with `cp -c` shares the original's `private_id` and so its extent records; the `dstream_id` record has `refcnt` 2. The clone whose middle was rewritten has its own records: the shared pieces carry the block and `crypto_id` of the shared blocks, and the rewritten piece sits in new blocks with `crypto_id` equal to their own address.
- Attribute streams (`user.big`, 8 KiB; the 5,000-byte resource fork) have ordinary extents with `crypto_id` equal to the block, and no `dstream_id` record. Symlink targets and small attributes are embedded in catalog nodes.

`enc-rolled` still holds its older checkpoints, which record how macOS 27 encrypted a filled volume:

| xid | Volume state on disk |
|---|---|
| 3 | `apfs_fs_flags` 0x1; catalog in plaintext; extents with `crypto_id` 0 and no flag |
| 4 | `apfs_fs_flags` 0x8; `APFS_INCOMPAT_ENC_ROLLED` set; `apfs_er_state_oid` names an object of type 0x18, version 2, flags 0x21 (`ERSB_FLAG_ENCRYPTING` and `ERSB_FLAG_CID_IS_TWEAK`, Ref p. 171), 229 blocks to encrypt, which is the volume's `apfs_total_blocks_alloced`; the id-4 crypto-state record appears; extents unchanged |
| 5–7 | state flags 0x1021; progress advances by file; catalog nodes are rewritten to new blocks and encrypted, thirteen of them keeping their object xid of 3 |
| 8 | `apfs_er_state_oid` 0; every extent is at its original block, encrypted in place, with `crypto_id` equal to that block |

The volume object map's `om_flags` is 0 in every one of these checkpoints. `OMAP_ENCRYPTING` (Ref p. 49) was never on disk, so `apfs_er_state_oid` is the dependable sign of a transition. Blocks 399 to 419 still hold valid plaintext catalog nodes from xid 3: a roll leaves earlier metadata readable in free space.

Limits of this evidence: four small volumes from one macOS build, 4 KiB blocks, no snapshots, no file created after the roll, no decryption or re-keying roll, no volume converted from CoreStorage, and so no extent whose `crypto_id` differs from its block.

### What the sources say

- Ref p. 104: on a one-key volume `crypto_id` "contains the AES-XTS tweak value", and its default is the stream's `default_crypto_id`. Ref p. 107: `default_crypto_id` is always `CRYPTO_SW_ID` under software encryption. Ref p. 37 says that under `NX_CRYPTO_SW` every extent's `crypto_id` is `CRYPTO_SW_ID`; all 75 extents above contradict it.
- Ref p. 104: "There are currently no flags defined" for file extents. macOS 27 sets 0x01, and fsck strings name it: "extent crypto flag missing on encrypted volume", "extent crypto flag set on sparse extent", "extent crypto flag set on unencrypted volume".
- Ref p. 144: the id-4 state has no key and zero fields. Ref p. 48: `OMAP_VAL_ENCRYPTED` 0x4, and `OMAP_VAL_CRYPTO_GENERATION` 0x10 for objects not yet re-encrypted in a transition.
- Other fsck strings for encrypted volumes: "invalid zero crypto_id on encrypted volume", "invalid sparse extent with nonzero crypto_id", "invalid crypto_id (%llu)" with the prompt "Fix crypto_id (%llu)?", "invalid dstream.default_crypto_id (%llu) on encrypted volume", "refcnt (%u) of crypto state object (id %llu) is less than expected (%u)", "(oid 0x%llx) %s: should be encrypted (ov_flags 0x%x)", "should not be encrypted", and "invalid tweak type (%u) given ov_flags". The last shows that object-map value flags have crypto sub-fields the reference does not list.
- `fsck_apfs(8)`: `-F` forces "checking of encrypted volumes, requiring the volumes to be unlocked"; `-M` skips "checks requiring decryption of volume data. Unencrypted volume metadata is still checked." The binary's usage text adds `-r <num>`, "read password for encrypted external volume from file descriptor", which the man page omits. The fixture logs, from `fsck_apfs -n -l` on an unlocked volume, include "Checking the encryption key structures", the fsroot tree and the extent ref tree.
- Public reports of such checks firing (search-engine excerpts; the pages would not load): "warning: invalid dstream.default_crypto_id (0x0) for encrypted volume, given apfs_fs_flags (0x8)" on an external volume under macOS 10.13 [D1], and "warning: crypto_val: object (oid 0x4): invalid state.key_revision (0)" [D2].
- Ref p. 35: other implementations "must not modify" `nx_newest_mounted_version`. Ref p. 57: a writer records itself in `apfs_modified_by`.

### What we conclude

| Item | What a writer stores |
|---|---|
| New file extent | Each 512-byte unit encrypted with XTS-AES-128 under the volume key, unit number (first block + block index) × 8 + unit index for 4 KiB blocks; `crypto_id` = first physical block; flag 0x01 in the top byte of `len_and_flags` |
| Hole | Block 0, `crypto_id` 0, no flag |
| Data stream, including attribute streams | `default_crypto_id` 4 |
| Crypto-state record | Leave the id-4 record as found; never add another |
| Clone | Copy the extent's block and `crypto_id` unchanged |
| Relocated data | Decrypt, re-encrypt for the new address, store the new `crypto_id`. Ciphertext is never moved as is. The reader keeps honouring a `crypto_id` that differs from the block on volumes that have one |
| Catalog node, new or copied | Checksum over the plaintext node, type word with 0x10000000, whole node encrypted with tweak = its physical block, object-map value flags 0x4 |
| Object map, extent-reference tree, snapshot-metadata tree, volume superblock, container objects | Plaintext |
| Symlink targets, small attributes | Nothing special: they lie inside encrypted nodes |
| `default_protection_class` | 3 on new regular files, as macOS writes on a volume created encrypted. `enc-rolled` passes `fsck_apfs` with 0, so the field is probably unused on one-key volumes (Unconfirmed) |

Issue 38, question 2: on macOS 27 the extent-reference and snapshot-metadata trees of an encrypted volume without snapshots are physical, plaintext trees. Whether a snapshot's saved extent-reference tree is encrypted stays open until a fixture has a snapshot.

A writer leaves these exactly as found: the container keybag block at `nx_keylocker` and the volume keybag block, with their unlock records and hint, both kept allocated and never relocated; `nx_mkb_locker`; `apfs_meta_crypto`; `NX_CRYPTO_SW`; the crypto bits of `apfs_fs_flags`; `APFS_INCOMPAT_ENC_ROLLED`; the id-4 record; and `nx_newest_mounted_version`. The fixtures' keybags keep the xid of the transaction that made them, so macOS does not rewrite them on ordinary changes either. Crypto users and FileVault state then stay as macOS last wrote them.

A write is refused when: `apfs_er_state_oid` is non-zero; `om_flags` has any of 0x2, 0x4, 0x8; any catalog-node mapping has value flags other than exactly 0x4; the volume has a crypto-state record other than id 4; the volume lacks `APFS_FS_ONEKEY`; or the container lacks `NX_CRYPTO_SW` or a key blob carries the hardware flag. An existing extent with data, `crypto_id` 0 or no flag on an encrypted volume means prior damage: mount read-only.

Nothing in a correctly encrypted block names its author; `apfs_modified_by` identifies the writer, as intended. What macOS can notice are the metadata rules above. A wrong tweak on a catalog node fails the node's checksum, so macOS sees corruption. A wrong tweak on file data has no checksum to fail and yields silent garbage, so tests must read files back on macOS and compare hashes. Whether `fsck_apfs` requires `crypto_id` to equal the block, as its "Fix crypto_id (%llu)?" prompt suggests, was Unconfirmed here; [docs/format/encrypted-extents.md](../../../docs/format/encrypted-extents.md) settles it for macOS 27 and 26: it does not, and flag 0x01 is required.

The same 32-byte key now encrypts; nothing new is derived or stored. The added exposure is that the process holds a writable descriptor, so a parser bug can destroy data it could previously only read. Two rules follow. On an encrypted volume the write path never emits a data extent with `crypto_id` 0. Data goes to newly allocated blocks, because XTS is deterministic per address: rewriting a block in place shows an observer of two disk images which 16-byte blocks changed.

Throughput: XTS encryption runs the same number of AES operations as decryption. OpenSSL 3.6.5 on this Mac (M4 Max, one core, 512-byte units) measured 12.98 GB/s encrypting and 13.14 GB/s decrypting. russet's 7.5 GiB/s decryption figure on spider should carry over to encryption through the same `aes` crate; that is Unconfirmed until benchmarked there.

## B. Transparent compression under writes

### What macOS does when a compressed file changes

File-level test, macOS 27.2.1, APFS: two LZFSE files made with `aa extract -afsc lzfse -afsc-all`, one of 3,000 bytes (type 11, inline) and one of 204,800 bytes (type 12, resource fork), a fresh pair for each row.

| Operation | Result |
|---|---|
| Read | Stays compressed |
| Open with `O_WRONLY` or `O_RDWR`, close, nothing written | Decompressed: flag cleared, `com.apple.decmpfs` and the fork gone; the large file goes from 128 to 512 allocated 512-byte blocks, 256 KiB for 200 KiB of data |
| Append one byte, overwrite one byte, write through `mmap` | Decompressed, then changed |
| Truncate to a shorter non-zero size, the same size, or a larger size | Decompressed |
| Truncate to 0, open with `O_TRUNC` | Flag and both attributes removed, no blocks |
| Rename, move to another directory, `chmod`, `chown`, set times, hide, add or remove another attribute, hard link | Stays compressed |
| `cp`, `cp -p` | Copy is an ordinary file |
| `cp -c` (clone), `ditto` | Copy is compressed, same type |
| Set `com.apple.ResourceFork` with a plain call | File is decompressed first |
| Clear `UF_COMPRESSED` with `chflags` | Accepted. The file reads as 0 bytes, and `com.apple.decmpfs` and the fork show as ordinary attributes. Setting the flag again brings the content back |
| Remove `com.apple.decmpfs` with `XATTR_SHOWCOMPRESSION` | Accepted. The flag is no longer reported and the size is 0 |
| Remove the fork of the type-12 file with `XATTR_SHOWCOMPRESSION` | Accepted. `stat` still reports 204,800 bytes; reading fails with `ENOATTR` |
| Set `UF_COMPRESSED` on an ordinary file | The call succeeds and the flag is not set |

XNU agrees (APSL, facts only). A file counts as compressed only when `UF_COMPRESSED` is set and the attribute is 16 to 3,802 bytes long, has the right magic and a type below 255 or one of the two dataless types (0x80000001, 0x80000002). Only regular files qualify, plus directories for the dataless types. The data fork plays no part in that decision. Decompression writes the decoded bytes into the data fork in 64 KiB pieces, checks the total against the target size, syncs, clears the flag, has the codec free its payload, and removes the attribute, in that order; a target of 0 skips the decoding. If a step fails the file stays compressed. Setting the flag is honoured only when the attribute already exists, and the same operation truncates the data fork. The attribute and fork are hidden only while the file counts as compressed. What triggers decompression is decided in the file-system driver, which is closed for APFS; the table shows that APFS does it at open.

### Inconsistent compressed files

| State on disk | What macOS does | fsck string |
|---|---|---|
| Flag set, no attribute | Not compressed; the data fork is the content (XNU). What `stat` reports for the flag is Unconfirmed | "inode (id %llu): has the compression bsdflag, but doesn't have the compression xattr" |
| Attribute present, flag clear | An ordinary file with a visible `com.apple.decmpfs` attribute; content is the data fork (file-level test). Reported on macOS 26: six files with a 36-byte attribute and "perfectly normal data", and First Aid elsewhere "sometimes reported" such an attribute as "an orphan or invalid xattr" [E1, secondary] | None found |
| Flag, attribute and a data stream | Treated as compressed and the data stream ignored (XNU). An interrupted macOS decompression leaves this state. What happens to a longer leftover stream on a later decompression is Unconfirmed | None found |
| Fork-type attribute, no fork | Size from the header; reads fail with `ENOATTR` (file-level test) | "inode (id %llu): Resource Fork xattr is missing or empty for compressed file" |
| Wrong uncompressed size in the header | The size shown is the header's value, as in the row above, and reads are clipped to it (XNU). Whether a value larger than the payload gives an error or short data is Unconfirmed | "uncompressed size is set (%llu) but has-uncompressed-size flag is not set", prompt "Clear uncompressed size?" |
| Attribute too short, bad magic, type 255 or above | Not compressed (XNU) | "compression xattr (id %llu): size is too small", "compression magic is unknown", "unknown compression type: %u" |

A header with a wrong size was not built on this Mac, since it would feed malformed input to a workstation's kernel; that test belongs in a VM.

### What a rewrite as an ordinary file must change

Observed in fixture `compressed`: each of the 24 compressed inodes has `bsd_flags` 0x20, `INODE_HAS_UNCOMPRESSED_SIZE` (0x40000, Ref p. 92) with the size in the inode's `uncompressed_size` field, and either `INODE_NO_RSRC_FORK` (inline types) or `INODE_HAS_RSRC_FORK` (fork types). None has a data-stream field, a `dstream_id` record or file extents. The fourteen fork-type attributes are embedded 16-byte values; the ten inline-type attributes are stored as attribute streams with their own extents.

| Step | Change on disk |
|---|---|
| 1 | Decode every chunk and check the total against the header. Any failure aborts with nothing written |
| 2 | Allocate blocks and write the data, encrypted on an encrypted volume; add file-extent records under the inode's `private_id`, physical-extent records with `refcnt` 1, and a `dstream_id` record with `refcnt` 1 |
| 3 | Inode: add the data-stream field (`size`, `alloced_size`, `default_crypto_id` 0 or 4, `total_bytes_written`); clear `UF_COMPRESSED`; clear `INODE_HAS_UNCOMPRESSED_SIZE` and zero `uncompressed_size`; for fork types swap `INODE_HAS_RSRC_FORK` for `INODE_NO_RSRC_FORK`; update the change time |
| 4 | Delete the `com.apple.decmpfs` record and, when it is a stream, its extents and their references |
| 5 | For even types delete the `com.apple.ResourceFork` record and its extents. macOS removes it too: it was the payload, and no user fork can exist beside it |
| 6 | Adjust the volume's allocation counters, then apply the user's write |

All six steps belong in one transaction, which keeps the inconsistent states above off the disk. fsck strings mention a "compressed clonegroup record" and clone mappings with a "compressed physical size", which the reference does not describe, so a compressed file whose inode has `INODE_WAS_CLONED` or `INODE_WAS_EVER_CLONED` should not be rewritten until a fixture explains them.

### Recommended policy

1. New files are always written uncompressed. macOS does the same for ordinary writes: `cp` produces an ordinary file, and compression is applied only by tools asked for it (`ditto`, `aa`, `tar`).
2. Existing compressed files stay as they are for reads and for every operation in the "stays compressed" rows.
3. `unlink`, rename-over, truncate to 0 and `O_TRUNC` are allowed from the first write-capable release. They need no decoding: delete the attribute and fork records and fix the inode's flags as in step 3, with no data stream.
4. Any other content change is refused with `EPERM` in the first release and later implemented as the rewrite above, triggered at the first write or truncate and not at open, since nothing on disk changes until then.
5. Always refused: a compressed file of an unknown type or with the dataless types; `setxattr` and `removexattr` on `com.apple.decmpfs`, and on `com.apple.ResourceFork` of a compressed file; and any `chflags` that would change bit 0x20.

The writer should never compress. It would need four encoders where russet has decoders, and byte-exact container layouts whose errors surface on macOS as unreadable files. The first write on a Mac discards the compression anyway.

## C. What to refuse, and macOS features a foreign write affects

### Refusals

"Read-only" means the volume mounts as it does today and every write returns `EROFS`.

| Condition | On-disk test | Action | Reason |
|---|---|---|---|
| Snapshots, or a pending revert | `apfs_num_snapshots` > 0, `om_snap_count` > 0, a non-empty snapshot-metadata tree, or `apfs_revert_to_xid` ≠ 0 | Read-only | See below |
| Sealed volume | `APFS_INCOMPAT_SEALED_VOLUME`, or non-zero `apfs_integrity_meta_oid` or `apfs_fext_tree_oid` | Read-only, always | "This volume can't be modified" (Ref p. 69) |
| Volume group | Non-zero `apfs_volume_group_id`, or `APFS_FEATURE_VOLGRP_SYSTEM_INO_SPACE` (Ref pp. 59, 68) | Read-only | System and Data share one inode-number space and belong to a bootable macOS |
| Any role | `apfs_role` other than 0: system 0x1, user 0x2, recovery 0x4, VM 0x8, Preboot 0x10, installer 0x20, data 0x40, baseband 0x80, update 0xC0, xART 0x100, hardware 0x140, backup 0x180 and above (Ref pp. 63–66). Volumes made by Disk Utility on external drives have role 0, as every fixture does | Read-only | Each role marks state that macOS or the firmware owns |
| Time Machine backup volume | Role 0x180 (Ref p. 66) | Read-only | "The entire APFS volume is reserved for Time Machine backups" [A4]. Each backup is a snapshot of that volume [E3, secondary]; a write changes the live file system the next backup starts from |
| Fusion | `NX_INCOMPAT_FUSION` | Mount refused, as today | Tiering and write-back cache undocumented (Ref pp. 172–173) |
| Encryption transition | `apfs_er_state_oid` ≠ 0, or `om_flags` & 0xE | Mount refused, as today | Part A |
| Per-file keys, hardware crypto | No `APFS_FS_ONEKEY` on an encrypted volume; no `NX_CRYPTO_SW`; hardware flag in a key blob | Mount refused, as today | Keys unavailable |
| Unknown feature bits | Unknown incompatible bits: mount refused (Ref pp. 29, 53). Read-only for unknown read-only-compatible bits (Ref p. 53) and for any `apfs_features`, `apfs_fs_flags` or `nx_features` bit the writer does not implement, `APFS_INCOMPAT_DATALESS_SNAPS` and bit 0x40 | As stated | fsck strings name doc-id trees, clone mappings, purgeable records and attribution tags that the 2020 reference lacks, and a compatible feature can still carry records a writer must maintain. The fixtures have `apfs_features` 0x2 and nothing else |
| Reaper not idle | Idle in every fixture means `nr_completed_id` + 1 = `nr_next_reap_id` (1 and 2) and a reap list with `nrl_count` 0. Anything else is busy | Read-only | The reaper is part-way through freeing a large object, and its state is undocumented (Ref pp. 164–168) |
| Unclean unmount | Block 0's superblock has a lower xid than the newest valid checkpoint (Ref pp. 8, 26; equal in the fixtures); or an inode has `INODE_BEING_TRUNCATED` (Ref p. 90) or a previous-size field (Ref p. 111) | Read-only, with advice to mount once on a Mac | macOS resumes from the newest checkpoint and finishes interrupted truncations when the inode is next used (Ref p. 90). Whether `apfs_unmount_time` lags after a crash is Unconfirmed |
| Names that cannot be folded exactly | Case- or normalisation-insensitive volume, and a name with a code point whose folding or decomposition changed after Unicode 14, the oldest table version consistent with our tests of macOS; or an existing entry whose stored hash differs from ours | Refuse create and rename for that name with `EINVAL`; treat a directory with a mismatching entry as read-only | A wrong hash stores a name macOS cannot look up (`docs/format/names.md`, issue 23) |
| Written by a newer macOS than tested | `nx_newest_mounted_version` above the newest tested build (3288.41.1 in the fixtures, Ref p. 35), or an unrecognised newest `apfs_modified_by` | Read-only unless overridden | Apple does not document format changes |
| More than one volume | More than one non-zero `nx_fs_oid` | Read-only in the first release; later an explicit opt-in | Space manager, container object map and reaper are shared, so one bug can damage siblings, including ones that cannot be unlocked or inspected |
| Dataless and purgeable files | `SF_DATALESS` (0x40000000) with decmpfs type 0x80000001 (XNU header); `INODE_IS_PURGEABLE` or `INODE_WANTS_TO_BE_PURGEABLE`; `INODE_IS_SYNC_ROOT` (Ref p. 93) | Per file: no content change, truncate or delete. A sync root's whole subtree is read-only | A file provider or the purge system keeps separate records for these; fsck strings cross-check purgeable records against inodes |
| Device in use | Opening the block device with `O_EXCL` fails with `EBUSY` [L1]; for an image file, an advisory lock is held | Mount refused | A second writer destroys the volume. Before each commit, confirm that the newest checkpoint on disk is still the one this mount wrote, and stop if it is not. No on-disk "mounted" marker is known (Unconfirmed) |

Writing while snapshots exist would require the following. A block allocated before the newest snapshot may be neither freed nor overwritten. Because "When a snapshot is created, the current extent-reference tree is moved to the snapshot" (Ref p. 55), the live tree knows only extents allocated since then, and deciding whether an older extent can be freed means consulting the snapshots' trees. Copying a catalog node adds an object-map entry at the new xid and keeps the old entry and block when the old xid is at or below `om_most_recent_snap`. For encrypted volumes issue 38 is still open, and no fixture has a snapshot made by macOS. Time Machine keeps local snapshots on the volumes it backs up, so this refusal covers most disks a Mac backs up.

### macOS features

| Feature | What a foreign write does | What the writer should do |
|---|---|---|
| FSEvents (`.fseventsd`) | Linux logs no events. Apple: "Because disks can be modified by computers running earlier versions of OS X (or potentially other operating systems), you should treat the events list as advisory" and "If a disk is modified by a computer running a previous version of OS X, the historical log is discarded" [A1]. The SDK header: when the database is discarded "its replacement will have a different UUID" [A2]. A 2015 reply on Apple's filesystem-dev list: if a volume "is modified by someone other than an fseventsd capable system … we don't know what changed and thus have to toss the history and generate a new volume uuid" [M1, search-engine excerpt]. How macOS detects such a change on APFS is Unconfirmed | Before the first change of a mount, delete the files in `.fseventsd` except `no_log`, so that macOS starts a new database. That this yields a new UUID is Unconfirmed and needs a test |
| Spotlight (`.Spotlight-V100`) | The index goes stale. Spotlight "watches for FSEvents" [E4, secondary]; how it catches up on changes made while the volume was away, and whether a new FSEvents UUID makes it rescan, are Unconfirmed | Leave the index alone. Document `mdutil -E`, which erases and rebuilds it [A5] |
| Time Machine as source | Later backups normally come from FSEvents; with no usable database Time Machine makes "a deep scan of all items modified since the last backup" [E2, secondary], and logs "Event store UUIDs don't match" before one [C1, forum excerpt]. It keeps a reference snapshot on the source [E2] | A backed-up volume usually has a snapshot and so is read-only here. Otherwise invalidate FSEvents as above and update modification times of files and directories on every change, since the scan relies on them |
| Document ids and versions (`.DocumentRevisions-V100`) | A tracked file has `UF_TRACKED` (0x40) and a document-id field (Ref pp. 58, 110). fsck strings check that the two agree and mention a doc-id tree. Versions appear to be tied to the file's inode number and volume [E5, secondary] | Keep the flag and field through in-place writes and renames. Never assign an id. Saving by replace-and-rename gives a new inode with no id, and the old file's versions are orphaned; say so in the manual |
| `.DS_Store`, Finder info | Ordinary files and attributes | Create none; pass existing ones through |
| Trash (`.Trashes/<uid>`) | Each volume holds a Trash folder per user id [C2, forum excerpt] | `unlink` deletes for good. Linux desktops add their own `.Trash-<uid>` folder, which macOS shows as an ordinary hidden directory |
| Quarantine and provenance | Files from Linux have neither attribute. In the fixtures every object macOS created carries `com.apple.provenance`. Apple: all software is "checked for known malicious content the first time it's opened, regardless of how it arrived" [A6] | Synthesise neither. Keep both on existing files |
| Ownership | With ownership ignored, macOS shows every object as uid and gid 99, and uid 99 "is interpreted as the current effective user ID" (`mount(8)`). The setting lives in the Mac's `/var/db/volinfo.database`, not on the volume (`diskutil(8)`) | Store real ids. Default new objects to the parent directory's owner and group, with an option naming a uid and gid, because a Linux uid of 1000 means nothing to a Mac that honours ownership |
| Timestamps | Linux has no call that sets a creation time | Set `create_time` once, at creation. Set a directory entry's `date_added` at creation and on a move into another directory, not on a rename in place (Ref p. 80) |
| Resource forks, AppleDouble | Forks are the `com.apple.ResourceFork` attribute, and Linux tools that copy without attributes drop them. A `._name` file copied onto the volume stays a plain file until `dot_clean(1)` merges it | Expose forks as attributes, as now. No AppleDouble translation |
| `apfs_modified_by` | `fsck_apfs` prints "formatted by … and last modified by …" (fixture logs) | Push the history and write `russet (<version>)` with timestamp and last xid (Ref pp. 57, 61). Update `apfs_last_mod_time` and `apfs_unmount_time`. Leave `nx_newest_mounted_version` alone |
| File providers | From macOS 15 a File Provider domain can live on an external volume [A3]. iCloud Drive itself on an external volume: Unconfirmed | The dataless and sync-root rules above |
| FileVault state | None, when the items in part A are left untouched | Never change keybags, crypto flags or `apfs_meta_crypto` |

## Unconfirmed, and the tests that would settle each

- Whether `fsck_apfs` or the kernel requires `crypto_id` to equal the block: hand-edit an image copy and check it in a macOS VM.
- Encryption of snapshot trees, and writing with snapshots present (issue 38): needs a fixture with a snapshot.
- `default_protection_class` and the `apfs_meta_crypto` fields on one-key volumes: write other values and mount on macOS.
- On-disk markers of an unclean unmount: cut power to a VM during a write and inspect the image.
- macOS on a header with a wrong uncompressed size, and on a data stream beside the attribute: build the images and read them in a VM.
- FSEvents UUID and Spotlight behaviour after `.fseventsd` is emptied; Time Machine's handling of a modified backup volume.
- XTS encryption throughput of russet's own code on spider.
- Everything on volumes written by macOS releases before 27, and on volumes converted from CoreStorage.

## Sources

All accessed 2026-11-24.

Apple

- [R1] *Apple File System Reference*, revision 2020-06-22. https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
- [A1] File System Events Programming Guide, "Using the File System Events API" (archive). https://developer.apple.com/library/archive/documentation/Darwin/Conceptual/FSEvents_ProgGuide/UsingtheFSEventsFramework/UsingtheFSEventsFramework.html ; "File System Event Security", for `no_log`. https://developer.apple.com/library/archive/documentation/Darwin/Conceptual/FSEvents_ProgGuide/FileSystemEventSecurity/FileSystemEventSecurity.html
- [A2] `FSEvents.h` in the macOS SDK installed on this Mac (CoreServices, FSEvents framework), comments on `FSEventsCopyUUIDForDevice`. Read locally.
- [A3] `NSFileProviderExternalVolumeHandling`, "A protocol that defines the interface for handling external volumes", macOS 15.0 and later. https://developer.apple.com/documentation/fileprovider/nsfileproviderexternalvolumehandling
- [A4] Mac User Guide, "Types of disks you can use with Time Machine on Mac". https://support.apple.com/guide/mac-help/types-of-disks-you-can-use-with-time-machine-mh15139/mac
- [A5] Man pages on macOS 27.2.1, read locally: `fsck_apfs(8)` (dated May 6, 2023), `mount(8)`, `diskutil(8)`, `mdutil(1)`, `dot_clean(1)`, `tmutil(8)`, `ditto(1)`; and `sys/stat.h` in the SDK for `UF_COMPRESSED`, `UF_TRACKED` and `SF_DATALESS`.
- [A6] Apple Platform Security, "Gatekeeper and runtime protection in macOS" (2024-12-19). https://support.apple.com/guide/security/gatekeeper-and-runtime-protection-sec5599b66df/web
- XNU, tag xnu-12377.121.6, `bsd/kern/decmpfs.c` and `bsd/sys/decmpfs.h` (APSL-2.0, facts only). https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/bsd/kern/decmpfs.c
- [M1] filesystem-dev mailing list, a reply in the thread "FSEventsCopyUUIDForDevice() occasionally changes value", November 2015. https://lists.apple.com/archives/filesystem-dev/2015/Nov/msg00009.html . The archive returned HTTP 502; the quotation is from a search-engine excerpt, and the author's affiliation was not verified.

Local observations

- Fixtures `enc-new`, `enc-rolled`, `multi` and `compressed` with their manifests and `fsck_apfs` logs, read through `russet-core` by a throwaway program kept outside the repository and since deleted.
- File-level tests on macOS 27.2.1 (26B131), APFS, in a scratch directory since deleted.
- Message strings of `/sbin/fsck_apfs`, macOS 27.2.1, read with `strings`.
- `openssl speed -evp aes-128-xts`, with and without `-decrypt`, OpenSSL 3.6.5, Apple M4 Max.
- Issue 38 of the repository; `docs/format/`; `research/notes/02-encryption.md` and `04-write-support.md`.

Linux

- [L1] `open(2)`, `O_EXCL` on block devices. https://man7.org/linux/man-pages/man2/open.2.html

Secondary

- [E1] H. Oakley, "Last Week on My Mac: Uncompressed compressed files", The Eclectic Light Company, 2026-06-21. https://eclecticlight.co/2026/06/21/last-week-on-my-mac-uncompressed-compressed-files/
- [E2] H. Oakley, "How does Time Machine make a backup?", 2023-03-01. https://eclecticlight.co/2023/03/01/how-does-time-machine-make-a-backup/
- [E3] H. Oakley, "Time Machine to APFS: Backup structure and access", 2021-03-22. https://eclecticlight.co/2021/03/22/time-machine-to-apfs-backup-structure-and-access/ ; "How do APFS volume roles work?", 2024-11-21. https://eclecticlight.co/2024/11/21/how-do-apfs-volume-roles-work/
- [E4] H. Oakley, "Watching macOS file systems: FSEvents and volume journals", 2017-09-12. https://eclecticlight.co/2017/09/12/watching-macos-file-systems-fsevents-and-volume-journals
- [E5] H. Oakley, "Managing macOS versioning and the .DocumentRevisions-V100 folder", 2025-09-08. https://eclecticlight.co/2025/09/08/managing-macos-versioning-and-the-documentrevisions-v100-folder/
- [D1] Apple Support Communities, "corrupted external (encrypted) apfs drive on High Sierra (17A365)". https://discussions.apple.com/thread/8092564 . Search-engine excerpt only.
- [D2] Apple Support Communities, "warning: crypto_val: object (oid 0x4): invalid state.key_revision (0)". https://discussions.apple.com/thread/8225237 . Search-engine excerpt only.
- [C1] Apple Support Communities, "Time Machine always requires deep traversal?". https://discussions.apple.com/thread/3992838 . Search-engine excerpt only.
- [C2] Apple Support Communities, "Trash/Recycle Bin structure for remote volumes". https://discussions.apple.com/thread/254630226 . Search-engine excerpt only.
