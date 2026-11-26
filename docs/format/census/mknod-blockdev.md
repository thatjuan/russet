# Census: mknod-blockdev

`mknod a/newblock b 1 5, a block device node`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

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
| catalog | added | drec 0x11 "newblock" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 412067849 |
| catalog | added | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 24996; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 05000001; `xf.14.flags` 34; `xf.4` "newblock"; `xf.4.flags` 2 |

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
| catalog | added | drec 0x11 "newblock" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 412067849 |
| catalog | added | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 24996; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 05000001; `xf.14.flags` 34; `xf.4` "newblock"; `xf.4.flags` 2 |
