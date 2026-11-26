# Census: docid-unlink-linked

Unlink `a/file`, a tracked file with a second name, `b/twin`. Captured with [harness/census.sh](../../../harness/census.sh) on the baseline in [census-op.sh](../../../harness/guest/census-op.sh).

The inode survives under `b/twin` with its document id and `UF_TRACKED`. The removed name's sibling link and map go and the surviving name becomes primary. The index stays unchanged. [Unlink with another link](unlink-linked.md), [document ids](../document-ids.md).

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
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285; `xf.1` 1800000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 2 → 1; `parent_id` 17 → 19; `xf.4` "file" → "twin" |
| catalog | removed | sibling link 0x15 0x18 | `name` "file"; `parent_id` 17 |
| catalog | removed | sibling map 0x18 | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10054; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285; `xf.1` 1800000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `nchildren_or_nlink` 2 → 1; `parent_id` 17 → 19; `xf.4` "file" → "twin" |
| catalog | removed | sibling link 0x15 0x18 | `name` "file"; `parent_id` 17 |
| catalog | removed | sibling map 0x18 | `file_id` 21 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
