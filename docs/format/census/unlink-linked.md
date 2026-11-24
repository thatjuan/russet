# Census: unlink-linked

`rm a/file, which has a second link, b/twin`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It agrees with section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation), "unlink, other links remain". The removed name's entry (with its sibling-id field), its sibling link and its sibling map go. The inode's `nchildren_or_nlink` drops from 2 to 1, and since the primary name went, its `parent_id` and name field move to the remaining link, `b/twin`. The remaining link keeps its sibling-id field, sibling link and sibling map, though it is now the only one.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285; `xf.1` 1800000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 2 → 1; `parent_id` 17 → 19; `xf.4` "file" → "twin" |
| catalog | removed | sibling link 0x15 0x18 | `name` "file"; `parent_id` 17 |
| catalog | removed | sibling map 0x18 | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285; `xf.1` 1800000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 2 → 1; `parent_id` 17 → 19; `xf.4` "file" → "twin" |
| catalog | removed | sibling link 0x15 0x18 | `name` "file"; `parent_id` 17 |
| catalog | removed | sibling map 0x18 | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
