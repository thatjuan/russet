# Census: rename-over

`mv a/file a/empty (replacing it)`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It differs from section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation), "rename over a name", in how the entry is handled:

- The target's entry is not removed and re-inserted. Its existing record under the same name is rewritten in place, with the moved file's `file_id` (22 → 21) and a new `date_added`. The moved file's old entry is removed, and its inode's name field changes to the target's name.
- The replaced inode goes as in an unlink (it had no data, so no stream or extents), and `num_files` drops by one.
- Not in the note: inode 3, the private directory, changes (`mod_time`, `change_time`, `write_generation_counter` 1 → 3), as it does for [setxattr-large](setxattr-large.md).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_files` 3 → 2; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285 |
| catalog | changed | drec 0x11 "empty" | `date_added`; `file_id` 22 → 21 |
| catalog | changed | inode 0x15 | `change_time`; `xf.4` "file" → "empty" |
| catalog | removed | inode 0x16 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 33188; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 22; `uncompressed_size` 0; `write_generation_counter` 1; `xf.4` "empty"; `xf.4.flags` 2 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_files` 3 → 2; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285 |
| catalog | changed | drec 0x11 "empty" | `date_added`; `file_id` 22 → 21 |
| catalog | changed | inode 0x15 | `change_time`; `xf.4` "file" → "empty" |
| catalog | removed | inode 0x16 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 33188; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 22; `uncompressed_size` 0; `write_generation_counter` 1; `xf.4` "empty"; `xf.4.flags` 2 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
