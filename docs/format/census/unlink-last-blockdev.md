# Census: unlink-last-blockdev

`rm b/hardlink after the original name was removed`. The [census harness](../../../harness/guest/census-op.sh) captures the records before and after this operation.

The remaining entry, inode, sibling link and sibling map go away. `num_other_fsobjects` drops from 1 to 0. The device field (`xf.14`) holds `05 00 00 01` with flags 0x22.

## Against russet’s writer

The catalog and volume object counts match both releases. [Comparison details](README.md#russet-comparison-of-special-node-links).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_other_fsobjects` 1 → 0; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `nchildren_or_nlink` 1 → 0; `write_generation_counter` 2 → 3 |
| catalog | removed | drec 0x13 "hardlink" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 6168585; `xf.1` 1a00000000000000; `xf.1.flags` 2 |
| catalog | removed | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 24996; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 19; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 05000001; `xf.14.flags` 34; `xf.4` "hardlink"; `xf.4.flags` 2 |
| catalog | removed | sibling link 0x18 0x1a | `name` "hardlink"; `parent_id` 19 |
| catalog | removed | sibling map 0x1a | `file_id` 24 |

Also changed, as by every mount and unmount ([noop](noop.md)): container container superblock, container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_other_fsobjects` 1 → 0; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `nchildren_or_nlink` 1 → 0; `write_generation_counter` 2 → 3 |
| catalog | removed | drec 0x13 "hardlink" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 6168585; `xf.1` 1a00000000000000; `xf.1.flags` 2 |
| catalog | removed | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 24996; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 19; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 05000001; `xf.14.flags` 34; `xf.4` "hardlink"; `xf.4.flags` 2 |
| catalog | removed | sibling link 0x18 0x1a | `name` "hardlink"; `parent_id` 19 |
| catalog | removed | sibling map 0x1a | `file_id` 24 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
