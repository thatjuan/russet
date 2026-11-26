# Census: docid-unlink-open

Open and unlink `a/file`, a tracked file. Copy the committed checkpoint while the descriptor is open, then close it and copy the cleanly unmounted state. Captured with [harness/census.sh](../../../harness/census.sh) on the baseline in [census-op.sh](../../../harness/guest/census-op.sh).

The image copied after `F_FULLFSYNC` still has the inode, data and attribute under its private `0x15-dead` entry. The checkpoint drops the document-id field, `UF_TRACKED` and index record when the public name goes. The descriptor still reads `hello\n`. The last close removes the private entry, inode, attribute and data. The first table pair shows the change from before unlink to after the last close. The second pair shows the change from the same starting state while the descriptor was open. [Open unlink](../open-unlink.md), [document ids](../document-ids.md).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 80; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10046; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 30; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 7 → 6; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_files` 3 → 2; `omap_oid`; `total_blocks_freed` 0 → 1; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285 |
| catalog | removed | inode 0x15 | `access_time`; `bsd_flags` 64; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 33188; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 21; `uncompressed_size` 0; `write_generation_counter` 2; `xf.3` 03000000; `xf.3.flags` 34; `xf.4` "file"; `xf.4.flags` 2; `xf.8.alloced_size` 4096; `xf.8.default_crypto_id` 0; `xf.8.flags` 32; `xf.8.size` 6; `xf.8.total_bytes_read` 0; `xf.8.total_bytes_written` 6 |
| catalog | removed | xattr 0x15 "user.x" | `data` 76; `flags` 2; `xdata_len` 1 |
| catalog | removed | dstream 0x15 | `refcnt` 1 |
| catalog | removed | extent 0x15 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| document ids | removed | document id 3 | `inode` 0x15 |
| extent refs | removed | phys of 21 | `kind` 1; `len` 1; `owning_obj_id` 21; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 80; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10046; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 30; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 7 → 6; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `num_files` 3 → 2; `omap_oid`; `total_blocks_freed` 0 → 1; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285 |
| catalog | removed | inode 0x15 | `access_time`; `bsd_flags` 64; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 33188; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 21; `uncompressed_size` 0; `write_generation_counter` 2; `xf.3` 03000000; `xf.3.flags` 34; `xf.4` "file"; `xf.4.flags` 2; `xf.8.alloced_size` 4096; `xf.8.default_crypto_id` 0; `xf.8.flags` 32; `xf.8.size` 6; `xf.8.total_bytes_read` 0; `xf.8.total_bytes_written` 6 |
| catalog | removed | xattr 0x15 "user.x" | `data` 76; `flags` 2; `xdata_len` 1 |
| catalog | removed | dstream 0x15 | `refcnt` 1 |
| catalog | removed | extent 0x15 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| document ids | removed | document id 3 | `inode` 0x15 |
| extent refs | removed | phys of 21 | `kind` 1; `len` 1; `owning_obj_id` 21; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

## While the descriptor was open

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 56; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10056; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 19; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `header.checksum`; `header.xid`; `last_mod_time`; `num_files` 3 → 2; `omap_oid`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `nchildren_or_nlink` 0 → 1; `write_generation_counter` 1 → 2 |
| catalog | added | drec 0x3 "0x15-dead" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 3837048842 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285 |
| catalog | changed | inode 0x15 | `bsd_flags` 64 → 0; `change_time`; `nchildren_or_nlink` 1 → 0; `xf.3` 03000000 → None; `xf.3.flags` 34 → None |
| document ids | removed | document id 3 | `inode` 0x15 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 44 → 56; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10063 → 10056; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 19; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `header.checksum`; `header.xid`; `last_mod_time`; `num_files` 3 → 2; `omap_oid`; `xid_copy` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x406 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `nchildren_or_nlink` 0 → 1; `write_generation_counter` 1 → 2 |
| catalog | added | drec 0x3 "0x15-dead" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 3837048842 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 3; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285 |
| catalog | changed | inode 0x15 | `bsd_flags` 64 → 0; `change_time`; `nchildren_or_nlink` 1 → 0; `xf.3` 03000000 → None; `xf.3.flags` 34 → None |
| document ids | removed | document id 3 | `inode` 0x15 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
