# Census: rename-link-other

`mv b/twin b/moved, the second link of a/file`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The renamed entry is the second link, `b/twin`. Its directory entry moves to the new name's hash with its sibling-id field, and its sibling link changes its name. The inode keeps its name field and `parent_id`, which follow the primary entry `a/file`, and only its `change_time` moves. The sibling maps stay as they were.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `write_generation_counter` 2 → 3 |
| catalog | removed | drec 0x13 "twin" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 3547205637; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | added | drec 0x13 "moved" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 2530459654; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time` |
| catalog | changed | sibling link 0x15 0x19 | `name` "twin" → "moved" |

Also changed, as by every mount and unmount ([noop](noop.md)): container container superblock, container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `write_generation_counter` 2 → 3 |
| catalog | removed | drec 0x13 "twin" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 3547205637; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | added | drec 0x13 "moved" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 2530459654; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time` |
| catalog | changed | sibling link 0x15 0x19 | `name` "twin" → "moved" |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
