# Census: docid-rename-dir-over

`rename(a/newdir, a/dir)` with an untracked source directory and a tracked target. Captured with [harness/census.sh](../../../harness/census.sh) on the baseline in [census-op.sh](../../../harness/guest/census-op.sh).

The untracked source directory takes the target's document id and `UF_TRACKED`. The same index entry now points to the source inode. The private directory's generation advances by two. [Document ids](../document-ids.md).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 66; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10053; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_directories` 5 → 4; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | changed | drec 0x11 "dir" | `date_added`; `file_id` 18 → 24 |
| catalog | removed | drec 0x11 "newdir" | `date_added`; `file_id` 24; `flags` 4; `key.name_len_and_hash` 2128692231 |
| catalog | removed | inode 0x12 | `access_time`; `bsd_flags` 64; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 16877; `nchildren_or_nlink` 0; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 18; `uncompressed_size` 0; `write_generation_counter` 1; `xf.3` 03000000; `xf.3.flags` 34; `xf.4` "dir"; `xf.4.flags` 2 |
| catalog | changed | inode 0x18 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34; `xf.4` "newdir" → "dir" |
| document ids | changed | document id 3 | `inode` 0x12 → 0x18 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 66; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10053; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_directories` 5 → 4; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | changed | drec 0x11 "dir" | `date_added`; `file_id` 18 → 24 |
| catalog | removed | drec 0x11 "newdir" | `date_added`; `file_id` 24; `flags` 4; `key.name_len_and_hash` 2128692231 |
| catalog | removed | inode 0x12 | `access_time`; `bsd_flags` 64; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 16877; `nchildren_or_nlink` 0; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 18; `uncompressed_size` 0; `write_generation_counter` 1; `xf.3` 03000000; `xf.3.flags` 34; `xf.4` "dir"; `xf.4.flags` 2 |
| catalog | changed | inode 0x18 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34; `xf.4` "newdir" → "dir" |
| document ids | changed | document id 3 | `inode` 0x12 → 0x18 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
