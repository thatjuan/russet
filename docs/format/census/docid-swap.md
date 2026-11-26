# Census: docid-swap

`renamex_np(a/new, a/file, RENAME_SWAP), a/file having a document id`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The [write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation) does not cover document ids; [document-ids.md](../document-ids.md) describes the index and the field from these captures.

`renamex_np` with `RENAME_SWAP` exchanges the two entries, and the id stays with the name: the inode now at `a/file` takes the field and `UF_TRACKED`, the one now at `a/new` loses both, and the index record repoints. russet does not support `RENAME_EXCHANGE`.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 66; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10052; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 6 → 7 |
| catalog | changed | drec 0x11 "new" | `file_id` 24 → 21 |
| catalog | changed | drec 0x11 "file" | `file_id` 21 → 24 |
| catalog | changed | inode 0x15 | `bsd_flags` 64 → 0; `change_time`; `xf.3` 03000000 → None; `xf.3.flags` 34 → None; `xf.4` "file" → "new" |
| catalog | changed | inode 0x18 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34; `xf.4` "new" → "file" |
| document ids | changed | document id 3 | `inode` 0x15 → 0x18 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 66; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10052; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 6 → 7 |
| catalog | changed | drec 0x11 "new" | `file_id` 24 → 21 |
| catalog | changed | drec 0x11 "file" | `file_id` 21 → 24 |
| catalog | changed | inode 0x15 | `bsd_flags` 64 → 0; `change_time`; `xf.3` 03000000 → None; `xf.3.flags` 34 → None; `xf.4` "file" → "new" |
| catalog | changed | inode 0x18 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34; `xf.4` "new" → "file" |
| document ids | changed | document id 3 | `inode` 0x15 → 0x18 |
