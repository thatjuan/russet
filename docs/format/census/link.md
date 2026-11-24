# Census: link

`ln a/file b/hardlink`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It agrees with section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation), in the first extra link. The original entry gains a sibling-id field (type 1), the new entry has one too, and each name gets a sibling link (with its parent and name) and a sibling map. `next_obj_id` grows by two, the inode's `nchildren_or_nlink` goes from 1 to 2, and the new parent's `nchildren` by one. The inode keeps its `parent_id` and name field, and its `write_generation_counter` does not move.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 26; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | drec 0x11 "file" | `xf.1` None → 1800000000000000; `xf.1.flags` None → 2 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `nchildren_or_nlink` 0 → 1; `write_generation_counter` 1 → 2 |
| catalog | added | drec 0x13 "hardlink" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 6168585; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 1 → 2 |
| catalog | added | sibling link 0x15 0x18 | `name` "file"; `parent_id` 17 |
| catalog | added | sibling link 0x15 0x19 | `name` "hardlink"; `parent_id` 19 |
| catalog | added | sibling map 0x18 | `file_id` 21 |
| catalog | added | sibling map 0x19 | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 26; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | drec 0x11 "file" | `xf.1` None → 1800000000000000; `xf.1.flags` None → 2 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `nchildren_or_nlink` 0 → 1; `write_generation_counter` 1 → 2 |
| catalog | added | drec 0x13 "hardlink" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 6168585; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 1 → 2 |
| catalog | added | sibling link 0x15 0x18 | `name` "file"; `parent_id` 17 |
| catalog | added | sibling link 0x15 0x19 | `name` "hardlink"; `parent_id` 19 |
| catalog | added | sibling map 0x18 | `file_id` 21 |
| catalog | added | sibling map 0x19 | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
