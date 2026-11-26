# Census: enc-link-socket

`ln a/socket b/hardlink` on an encrypted volume. The [census harness](../../../harness/guest/census-op.sh) captures the records before and after this operation.

The encrypted volume uses the same catalog records as the [plain capture](link-socket.md). Its object map marks the catalog node encrypted.

## Against russet’s writer

The catalog and volume object counts match both releases. [Comparison details](README.md#russet-comparison-of-special-node-links).

## What macOS wrote

The two releases differ:

- only macOS 27: container changed container superblock: counters[0]=97, header.checksum, header.xid, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 27: space manager changed space manager: devices[0].free_count=10041, free_queues[0].oldest_xid, free_queues[1].count=33, header.checksum, header.xid
- only macOS 26: container changed container superblock: counters[0]=101, header.checksum, header.xid, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 26: space manager changed space manager: devices[0].free_count=10038, free_queues[0].oldest_xid, free_queues[1].count=36, header.checksum, header.xid

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 74 → 97; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10050 → 10041; `free_queues[0].oldest_xid`; `free_queues[1].count` 24 → 33; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 25 → 27; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | drec 0x11 "socket" | `xf.1` None → 1900000000000000; `xf.1.flags` None → 2 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `nchildren_or_nlink` 0 → 1; `write_generation_counter` 1 → 2 |
| catalog | added | drec 0x13 "hardlink" | `date_added`; `file_id` 24; `flags` 12; `key.name_len_and_hash` 6168585; `xf.1` 1a00000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x18 | `change_time`; `nchildren_or_nlink` 1 → 2 |
| catalog | added | sibling link 0x18 0x19 | `name` "socket"; `parent_id` 17 |
| catalog | added | sibling link 0x18 0x1a | `name` "hardlink"; `parent_id` 19 |
| catalog | added | sibling map 0x19 | `file_id` 24 |
| catalog | added | sibling map 0x1a | `file_id` 24 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 78 → 101; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10047 → 10038; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 36; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 25 → 27; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | drec 0x11 "socket" | `xf.1` None → 1900000000000000; `xf.1.flags` None → 2 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `nchildren_or_nlink` 0 → 1; `write_generation_counter` 1 → 2 |
| catalog | added | drec 0x13 "hardlink" | `date_added`; `file_id` 24; `flags` 12; `key.name_len_and_hash` 6168585; `xf.1` 1a00000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x18 | `change_time`; `nchildren_or_nlink` 1 → 2 |
| catalog | added | sibling link 0x18 0x19 | `name` "socket"; `parent_id` 17 |
| catalog | added | sibling link 0x18 0x1a | `name` "hardlink"; `parent_id` 19 |
| catalog | added | sibling map 0x19 | `file_id` 24 |
| catalog | added | sibling map 0x1a | `file_id` 24 |
