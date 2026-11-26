# Census: unlink-linked-blockdev

`rm a/blockdev, leaving b/hardlink`. The [census harness](../../../harness/guest/census-op.sh) captures the records before and after this operation.

The primary entry and its sibling link and map go away. The surviving entry retains its sibling id, link and map. The inode goes from 2 links to 1, with `b/hardlink` as its primary name. `num_other_fsobjects` is still 1. The device field (`xf.14`) holds `05 00 00 01` with flags 0x22.

## Against russet’s writer

The catalog and volume object counts match both releases. [Comparison details](README.md#russet-comparison-of-special-node-links).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "blockdev" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 466557961; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x18 | `change_time`; `nchildren_or_nlink` 2 → 1; `parent_id` 17 → 19; `xf.4` "blockdev" → "hardlink" |
| catalog | removed | sibling link 0x18 0x19 | `name` "blockdev"; `parent_id` 17 |
| catalog | removed | sibling map 0x19 | `file_id` 24 |

Also changed, as by every mount and unmount ([noop](noop.md)): container container superblock, container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "blockdev" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 466557961; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x18 | `change_time`; `nchildren_or_nlink` 2 → 1; `parent_id` 17 → 19; `xf.4` "blockdev" → "hardlink" |
| catalog | removed | sibling link 0x18 0x19 | `name` "blockdev"; `parent_id` 17 |
| catalog | removed | sibling map 0x19 | `file_id` 24 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
