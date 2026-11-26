# Census: mknod-chardev

`mknod a/newchar c 3 2, a character device node`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It agrees with section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation), which lists mknod with an inode and a directory entry. Creating a character device node adds the entry, whose flags are `DT_CHR` (2), and an inode of mode 8612 (0o20644) with its name field and `internal_flags` 0x8000, and nothing else: no data stream, stream-id record or attribute. A device node also gets an `INO_EXT_TYPE_RDEV` field (type 14) after its name, with flags 0x22 (`XF_SYSTEM_FIELD` and `XF_DO_NOT_COPY`) and four bytes, `02000003` here: the device 3, 2 in macOS's encoding of `dev_t`, major << 24 | minor, 0x03000002. Unlike a regular file, whose `default_protection_class` is 0 on a plain volume, the inode's is 4, as in [the unlink census](unlink-chardev.md)'s baseline. `num_other_fsobjects` rises by one, and the parent's `nchildren`, times and write generation change as for any create. Both releases wrote the same records and fields.

macOS 27 and 26 also make a device with number 0, 0, storing a zero `INO_EXT_TYPE_RDEV` field, and `fsck_apfs -n -W` then warns of it ("INO_EXT_TYPE_RDEV: found zero rdev on char/block device") on both releases, for character and block devices alike (2026-11-26). russet makes the same device, so the round trip's generator, which runs `fsck_apfs` with warnings fatal, draws no device 0, 0.

## Against russet's writer

`harness/census-russet.sh` performed the same operation with `russet_write::ops::mknod` on a copy of each release's baseline, and `russet census --compare` set its census against macOS's (2026-11-26). Every record and field matched, apart from addresses, xids, checksums and times, except the four of [create](create.md#against-russets-writer), the same on both releases: the new inode's `owner` and `group` are 99 where the census, run as root, made them 0; `modified_by[0]` names russet; the container superblock's `counters[0]` differs; and the space manager's free count and main queue differ by the second commit macOS's unmount makes.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 25; `num_other_fsobjects` 0 → 1; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 5; `write_generation_counter` 5 → 6 |
| catalog | added | drec 0x11 "newchar" | `date_added`; `file_id` 24; `flags` 2; `key.name_len_and_hash` 3368210440 |
| catalog | added | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 8612; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 02000003; `xf.14.flags` 34; `xf.4` "newchar"; `xf.4.flags` 2 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 25; `num_other_fsobjects` 0 → 1; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 5; `write_generation_counter` 5 → 6 |
| catalog | added | drec 0x11 "newchar" | `date_added`; `file_id` 24; `flags` 2; `key.name_len_and_hash` 3368210440 |
| catalog | added | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 8612; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 02000003; `xf.14.flags` 34; `xf.4` "newchar"; `xf.4.flags` 2 |
