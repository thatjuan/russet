# Census: enc-docid-set

`chflags UF_TRACKED a/file, on an encrypted volume`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The volume is encrypted when created, with one key (`census-op.sh enc-<op>`). macOS changed the same records and fields as for the plain [docid-set](docid-set.md), the document-id index included, with the same values. The index's node is ciphertext on disk like the catalog's: it decrypts with the volume key and a tweak from its block address, and its object-map value has `OMAP_VAL_ENCRYPTED` (0x4). [document-ids.md](../document-ids.md) describes the index. russet never assigns a document id.

## What macOS wrote

The two releases differ:

- only macOS 27: container changed container superblock: counters[0]=98, header.checksum, header.xid, next_oid=1034, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 27: space manager changed space manager: devices[0].free_count=10040, free_queues[0].oldest_xid, free_queues[1].count=33, header.checksum, header.xid
- only macOS 26: container changed container superblock: counters[0]=102, header.checksum, header.xid, next_oid=1034, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 26: space manager changed space manager: devices[0].free_count=10037, free_queues[0].oldest_xid, free_queues[1].count=36, header.checksum, header.xid

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 74 → 98; `header.checksum`; `header.xid`; `next_oid` 1033 → 1034; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10050 → 10040; `free_queues[0].oldest_xid`; `free_queues[1].count` 24 → 33; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `alloc_count` 6 → 7; `cloneinfo_xid`; `doc_id_tree_oid` 0 → 1033; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_doc_id` 3 → 4; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x409 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x15 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34 |
| document ids | added | document id 3 | `inode` 0x15 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 78 → 102; `header.checksum`; `header.xid`; `next_oid` 1033 → 1034; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10047 → 10037; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 36; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `alloc_count` 6 → 7; `cloneinfo_xid`; `doc_id_tree_oid` 0 → 1033; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_doc_id` 3 → 4; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x409 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x15 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34 |
| document ids | added | document id 3 | `inode` 0x15 |
