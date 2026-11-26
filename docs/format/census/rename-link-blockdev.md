# Census: rename-link-blockdev

`mv a/blockdev a/moved, with b/hardlink also naming the inode`. The [census harness](../../../harness/guest/census-op.sh) captures the records before and after this operation.

The primary entry keeps the same sibling id and date when it moves. Its sibling link and the inode's primary name become `a/moved`. The sibling maps and the second entry still point to the same inode. The link count is 2 and `num_other_fsobjects` is 1 before and after. The device field (`xf.14`) holds `05 00 00 01` with flags 0x22.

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
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 6 → 7 |
| catalog | added | drec 0x11 "moved" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 2530459654; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | removed | drec 0x11 "blockdev" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 466557961; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x18 | `change_time`; `xf.4` "blockdev" → "moved" |
| catalog | changed | sibling link 0x18 0x19 | `name` "blockdev" → "moved" |

Also changed, as by every mount and unmount ([noop](noop.md)): container container superblock, container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 6 → 7 |
| catalog | added | drec 0x11 "moved" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 2530459654; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | removed | drec 0x11 "blockdev" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 466557961; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x18 | `change_time`; `xf.4` "blockdev" → "moved" |
| catalog | changed | sibling link 0x18 0x19 | `name` "blockdev" → "moved" |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
