# Census: docid-rename-over

`mv a/new a/file, replacing a/file, which has a document id`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The [write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation) does not cover document ids; [document-ids.md](../document-ids.md) describes the index and the field from these captures.

The source, which has no id, takes the target's: its inode gains the `xf.3` field and `UF_TRACKED`, and the index record for id 3 repoints to it. The target goes as in an unlink, id and all.

russet's own rename, made by `harness/census-russet.sh` on this baseline, changes the same records and fields, the document-id index included. Its only other differences are the private directory's times and `write_generation_counter`, which macOS changes on a rename over a file and russet does not, as with the plain [rename-over](rename-over.md), and the commit bookkeeping every census shows.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 67; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10051; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `alloc_count` 8 → 7; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_files` 4 → 3; `omap_oid`; `total_blocks_freed` 0 → 1; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "new" | `date_added`; `file_id` 24; `flags` 8; `key.name_len_and_hash` 2929298436 |
| catalog | changed | drec 0x11 "file" | `date_added`; `file_id` 21 → 24 |
| catalog | removed | inode 0x15 | `access_time`; `bsd_flags` 64; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 33188; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 21; `uncompressed_size` 0; `write_generation_counter` 2; `xf.3` 03000000; `xf.3.flags` 34; `xf.4` "file"; `xf.4.flags` 2; `xf.8.alloced_size` 4096; `xf.8.default_crypto_id` 0; `xf.8.flags` 32; `xf.8.size` 6; `xf.8.total_bytes_read` 0; `xf.8.total_bytes_written` 6 |
| catalog | removed | xattr 0x15 "user.x" | `data` 76; `flags` 2; `xdata_len` 1 |
| catalog | removed | dstream 0x15 | `refcnt` 1 |
| catalog | removed | extent 0x15 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | changed | inode 0x18 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34; `xf.4` "new" → "file" |
| document ids | changed | document id 3 | `inode` 0x15 → 0x18 |
| extent refs | removed | phys of 21 | `kind` 1; `len` 1; `owning_obj_id` 21; `refcnt` 1 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 67; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10051; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `alloc_count` 8 → 7; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_files` 4 → 3; `omap_oid`; `total_blocks_freed` 0 → 1; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "new" | `date_added`; `file_id` 24; `flags` 8; `key.name_len_and_hash` 2929298436 |
| catalog | changed | drec 0x11 "file" | `date_added`; `file_id` 21 → 24 |
| catalog | removed | inode 0x15 | `access_time`; `bsd_flags` 64; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 33188; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 21; `uncompressed_size` 0; `write_generation_counter` 2; `xf.3` 03000000; `xf.3.flags` 34; `xf.4` "file"; `xf.4.flags` 2; `xf.8.alloced_size` 4096; `xf.8.default_crypto_id` 0; `xf.8.flags` 32; `xf.8.size` 6; `xf.8.total_bytes_read` 0; `xf.8.total_bytes_written` 6 |
| catalog | removed | xattr 0x15 "user.x" | `data` 76; `flags` 2; `xdata_len` 1 |
| catalog | removed | dstream 0x15 | `refcnt` 1 |
| catalog | removed | extent 0x15 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | changed | inode 0x18 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34; `xf.4` "new" → "file" |
| document ids | changed | document id 3 | `inode` 0x15 → 0x18 |
| extent refs | removed | phys of 21 | `kind` 1; `len` 1; `owning_obj_id` 21; `refcnt` 1 |
