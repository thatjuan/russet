# Census: enc-rename-link-blockdev

`mv a/blockdev a/moved, with b/hardlink also naming the inode` on an encrypted volume. The [census harness](../../../harness/guest/census-op.sh) captures the records before and after this operation.

The encrypted volume uses the same catalog records as the [plain capture](rename-link-blockdev.md). Its object map marks the catalog node encrypted.

## Against russet’s writer

The catalog and volume object counts match both releases. [Comparison details](README.md#russet-comparison-of-special-node-links).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 78 → 101; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10047 → 10038; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 36; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 6 → 7 |
| catalog | added | drec 0x11 "moved" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 2530459654; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | removed | drec 0x11 "blockdev" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 466557961; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x18 | `change_time`; `xf.4` "blockdev" → "moved" |
| catalog | changed | sibling link 0x18 0x19 | `name` "blockdev" → "moved" |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 78 → 101; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10047 → 10038; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 36; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 6 → 7 |
| catalog | added | drec 0x11 "moved" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 2530459654; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | removed | drec 0x11 "blockdev" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 466557961; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x18 | `change_time`; `xf.4` "blockdev" → "moved" |
| catalog | changed | sibling link 0x18 0x19 | `name` "blockdev" → "moved" |
