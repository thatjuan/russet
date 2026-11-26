# Census: docid-set

`chflags UF_TRACKED a/file, which gives it a document id`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The [write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation) does not cover document ids; [document-ids.md](../document-ids.md) describes the index and the field from these captures.

`chflags UF_TRACKED` sets `UF_TRACKED` (0x40) in `bsd_flags`, adds an `INO_EXT_TYPE_DOCUMENT_ID` field (`xf.3`, flags 0x22) holding the volume's `next_doc_id`, 3 on a fresh volume, and advances `next_doc_id` to 4. It creates the document-id index: `doc_id_tree_oid` goes from 0 to 0x406, a new virtual object in the volume's object map, with one record mapping id 3 to the inode, and `alloc_count` grows by its block. russet never assigns a document id.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_oid` 1030 → 1031; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10054; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `alloc_count` 6 → 7; `cloneinfo_xid`; `doc_id_tree_oid` 0 → 1030; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_doc_id` 3 → 4; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x15 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34 |
| document ids | added | document id 3 | `inode` 0x15 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_oid` 1030 → 1031; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10054; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `alloc_count` 6 → 7; `cloneinfo_xid`; `doc_id_tree_oid` 0 → 1030; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_doc_id` 3 → 4; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x15 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34 |
| document ids | added | document id 3 | `inode` 0x15 |
