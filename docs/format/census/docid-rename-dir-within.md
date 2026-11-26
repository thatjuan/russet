# Census: docid-rename-dir-within

`rename(a/dir, a/renamed)` with a tracked directory and an unused name. Captured with [harness/census.sh](../../../harness/census.sh) on the baseline in [census-op.sh](../../../harness/guest/census-op.sh).

Moving a tracked directory to an unused name keeps its document id and `UF_TRACKED` on the same inode. The catalog records change as in an ordinary same-directory rename. The index stays unchanged. [Rename within](rename-within.md), [document ids](../document-ids.md).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10054; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "dir" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2937206788 |
| catalog | added | drec 0x11 "renamed" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2950824968 |
| catalog | changed | inode 0x12 | `change_time`; `xf.4` "dir" → "renamed" |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10054; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "dir" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2937206788 |
| catalog | added | drec 0x11 "renamed" | `date_added`; `file_id` 18; `flags` 4; `key.name_len_and_hash` 2950824968 |
| catalog | changed | inode 0x12 | `change_time`; `xf.4` "dir" → "renamed" |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
