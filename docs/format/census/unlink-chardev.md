# Census: unlink-chardev

`rm a/chardev, a character device node 3, 2`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It agrees with section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation), which lists mknod but no unlink of a special file. The unlink removes the entry, whose flags are `DT_CHR` (2), and the inode, mode 8612 (0o20644), and nothing else: a character device has no data stream, extents or attributes here. The inode carries a device field, extended field 14 (`INO_EXT_TYPE_RDEV`) with flags 0x22, do-not-copy and system field. Its four bytes are 02 00 00 03, which read as a little-endian 32-bit number is 0x03000002: major 3 in the top byte and minor 2 in the low 24 bits, as Darwin packs a `dev_t`. `num_other_fsobjects` drops by one and the parent's `nchildren`, times and write generation change as for any unlink. `alloc_count` and `total_blocks_freed` stay, since no data block goes. As for the fixture's FIFO, the inode's `default_protection_class` is 4.

## Against russet's writer

`harness/census-russet.sh` performed the same unlink with `russet_write::ops::unlink` on a copy of each release's baseline, and `russet census --compare` set its census against macOS's (2026-11-25). The catalog and both object maps matched, apart from addresses, xids, checksums and times, on both releases. The differences are in the superblocks and the space manager, the same on both releases:

- `modified_by[0]` names `russet (0.1.0)`, with the macOS entry moved to `modified_by[1]`, as in [create](create.md).
- The container superblock's `counters[0]`, the count of checksums computed, differs, as in [create](create.md).
- The space manager's `devices[0].free_count` rose by 3 and the main free queue's count fell by 3, where macOS's fell and rose by 9. russet's one commit, at xid 5, released the queue's entries from xids 2 and 3, which the Step C rule allows from F+2, and queued what it retired; `free_queues[1].oldest_xid` went from 2 to 4. macOS released nothing from the main queue and made a second commit at unmount ([commit.md](../commit.md)).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_other_fsobjects` 1 → 0; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "chardev" | `date_added`; `file_id` 24; `flags` 2; `key.name_len_and_hash` 2202555400 |
| catalog | removed | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 8612; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 02000003; `xf.14.flags` 34; `xf.4` "chardev"; `xf.4.flags` 2 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_other_fsobjects` 1 → 0; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "chardev" | `date_added`; `file_id` 24; `flags` 2; `key.name_len_and_hash` 2202555400 |
| catalog | removed | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 8612; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 02000003; `xf.14.flags` 34; `xf.4` "chardev"; `xf.4.flags` 2 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
