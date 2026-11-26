# Census: enc-docid-rename-dir-within

Repeat [docid-rename-dir-within](docid-rename-dir-within.md) on a volume encrypted when created with one key. Captured with [harness/census.sh](../../../harness/census.sh) on the baseline in [census-op.sh](../../../harness/guest/census-op.sh).

The catalog and document-id index follow the same rules as on the plain volume. A rewritten index node uses the volume key and its block address as the tweak. [Document ids](../document-ids.md#the-index).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 79 → 102; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10046 → 10037; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 36; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "dir" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2937206788 |
| catalog | added | drec 0x11 "renamed" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2950824968 |
| catalog | changed | inode 0x12 | `change_time`; `xf.4` "dir" → "renamed" |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 79 → 102; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10046 → 10037; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 36; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "dir" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2937206788 |
| catalog | added | drec 0x11 "renamed" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2950824968 |
| catalog | changed | inode 0x12 | `change_time`; `xf.4` "dir" → "renamed" |
