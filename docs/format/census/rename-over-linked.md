# Census: rename-over-linked

`mv a/empty b/twin, replacing the second link of a/file`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The target is the second link of `a/file`, `b/twin`. Its directory entry is rewritten in place, as in [rename-over](rename-over.md): the moved file's `file_id`, a new `date_added`, and no sibling-id field, since the moved file has one link. The target's sibling link and sibling map go, and its inode's `nchildren_or_nlink` drops from 2 to 1, as in [unlink-linked](unlink-linked.md). The remaining link `a/file` keeps its sibling-id field, sibling link and map. Unlike rename-over, inode 3 does not change.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "empty" | `date_added`; `file_id` 22; `flags` 8; `key.name_len_and_hash` 794631174 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `write_generation_counter` 2 → 3 |
| catalog | changed | drec 0x13 "twin" | `date_added`; `file_id` 21 → 22; `xf.1` 1900000000000000 → None; `xf.1.flags` 2 → None |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 2 → 1 |
| catalog | removed | sibling link 0x15 0x19 | `name` "twin"; `parent_id` 19 |
| catalog | changed | inode 0x16 | `change_time`; `parent_id` 17 → 19; `xf.4` "empty" → "twin" |
| catalog | removed | sibling map 0x19 | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container container superblock, container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "empty" | `date_added`; `file_id` 22; `flags` 8; `key.name_len_and_hash` 794631174 |
| catalog | changed | inode 0x13 | `change_time`; `mod_time`; `write_generation_counter` 2 → 3 |
| catalog | changed | drec 0x13 "twin" | `date_added`; `file_id` 21 → 22; `xf.1` 1900000000000000 → None; `xf.1.flags` 2 → None |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 2 → 1 |
| catalog | removed | sibling link 0x15 0x19 | `name` "twin"; `parent_id` 19 |
| catalog | changed | inode 0x16 | `change_time`; `parent_id` 17 → 19; `xf.4` "empty" → "twin" |
| catalog | removed | sibling map 0x19 | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
