# Census: docid-rename-dir

`rename(a/dir, a/newdir)` with a tracked source directory and an untracked target. Captured with [harness/census.sh](../../../harness/census.sh) on the baseline in [census-op.sh](../../../harness/guest/census-op.sh).

The tracked source directory keeps its document id and `UF_TRACKED`. The untracked target's inode goes, and its directory entry points to the source. The index stays unchanged. The replacement also updates the private directory's times and advances its generation by two. [Document ids](../document-ids.md).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10054; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_directories` 5 → 4; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "dir" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2937206788 |
| catalog | changed | drec 0x11 "newdir" | `date_added`; `file_id` 24 → 18 |
| catalog | changed | inode 0x12 | `change_time`; `xf.4` "dir" → "newdir" |
| catalog | removed | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 16877; `nchildren_or_nlink` 0; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.4` "newdir"; `xf.4.flags` 2 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10054; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_directories` 5 → 4; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "dir" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2937206788 |
| catalog | changed | drec 0x11 "newdir" | `date_added`; `file_id` 24 → 18 |
| catalog | changed | inode 0x12 | `change_time`; `xf.4` "dir" → "newdir" |
| catalog | removed | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 16877; `nchildren_or_nlink` 0; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.4` "newdir"; `xf.4.flags` 2 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
