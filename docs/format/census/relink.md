# Census: relink

`ln a/file b/again, after b/twin was linked and removed`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The file has one link, `a/file`, and kept the sibling records of a second link that was removed. The new link takes one fresh identifier, `next_obj_id` +1, for its sibling-id field, sibling link and sibling map. The existing entry and its records are unchanged. The inode's `nchildren_or_nlink` goes from 1 to 2 and its `change_time` moves; the new parent changes as in [link](link.md).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 26 → 27; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `nchildren_or_nlink` 0 → 1; `write_generation_counter` 3 → 4 |
| catalog | added | drec 0x13 "again" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 384934918; `xf.1` 1a00000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 1 → 2 |
| catalog | added | sibling link 0x15 0x1a | `name` "again"; `parent_id` 19 |
| catalog | added | sibling map 0x1a | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container container superblock, container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 26 → 27; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `nchildren_or_nlink` 0 → 1; `write_generation_counter` 3 → 4 |
| catalog | added | drec 0x13 "again" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 384934918; `xf.1` 1a00000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 1 → 2 |
| catalog | added | sibling link 0x15 0x1a | `name` "again"; `parent_id` 19 |
| catalog | added | sibling map 0x1a | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
