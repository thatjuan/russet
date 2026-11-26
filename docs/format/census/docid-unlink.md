# Census: docid-unlink

`rm a/file, which has a document id`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The [write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation) does not cover document ids; [document-ids.md](../document-ids.md) describes the index and the field from these captures.

Removing the last name of a file with an id removes its index record with the inode; `next_doc_id` stays. The index's root stays mapped as an empty leaf, its free lists holding the freed key and value.

russet's own unlink, made by `harness/census-russet.sh` on this baseline, changes the same records and fields, the document-id index included, apart from the commit bookkeeping every census shows.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 67; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10052; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `alloc_count` 7 → 6; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_files` 3 → 2; `omap_oid`; `total_blocks_freed` 0 → 1; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285 |
| catalog | removed | inode 0x15 | `access_time`; `bsd_flags` 64; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 33188; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 21; `uncompressed_size` 0; `write_generation_counter` 2; `xf.3` 03000000; `xf.3.flags` 34; `xf.4` "file"; `xf.4.flags` 2; `xf.8.alloced_size` 4096; `xf.8.default_crypto_id` 0; `xf.8.flags` 32; `xf.8.size` 6; `xf.8.total_bytes_read` 0; `xf.8.total_bytes_written` 6 |
| catalog | removed | xattr 0x15 "user.x" | `data` 76; `flags` 2; `xdata_len` 1 |
| catalog | removed | dstream 0x15 | `refcnt` 1 |
| catalog | removed | extent 0x15 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| document ids | removed | document id 3 | `inode` 0x15 |
| extent refs | removed | phys of 21 | `kind` 1; `len` 1; `owning_obj_id` 21; `refcnt` 1 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 67; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10052; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `alloc_count` 7 → 6; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_files` 3 → 2; `omap_oid`; `total_blocks_freed` 0 → 1; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285 |
| catalog | removed | inode 0x15 | `access_time`; `bsd_flags` 64; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 33188; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 21; `uncompressed_size` 0; `write_generation_counter` 2; `xf.3` 03000000; `xf.3.flags` 34; `xf.4` "file"; `xf.4.flags` 2; `xf.8.alloced_size` 4096; `xf.8.default_crypto_id` 0; `xf.8.flags` 32; `xf.8.size` 6; `xf.8.total_bytes_read` 0; `xf.8.total_bytes_written` 6 |
| catalog | removed | xattr 0x15 "user.x" | `data` 76; `flags` 2; `xdata_len` 1 |
| catalog | removed | dstream 0x15 | `refcnt` 1 |
| catalog | removed | extent 0x15 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| document ids | removed | document id 3 | `inode` 0x15 |
| extent refs | removed | phys of 21 | `kind` 1; `len` 1; `owning_obj_id` 21; `refcnt` 1 |
