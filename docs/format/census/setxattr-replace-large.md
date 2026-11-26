# Census: setxattr-replace-large

`replace an 8 KiB user.large on a/file with 12 KiB`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The attribute record keeps its name and flags 0x11 and names a fresh stream, `next_obj_id` +1, with the new size and allocation. The old stream's file extent and physical extent go and its blocks are freed (`total_blocks_freed` +2); the new stream gets a file extent and a physical extent owned by its identifier, `refcnt` 1. No stream-id record is written for either. Inode 3, the private directory, changes as in [setxattr-large](setxattr-large.md): `mod_time`, `change_time` and `write_generation_counter` +2.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10049; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 9; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 25 → 26; `omap_oid`; `total_blocks_alloced` 3 → 6; `total_blocks_freed` 0 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 3 → 5 |
| catalog | changed | inode 0x15 | `change_time` |
| catalog | changed | xattr 0x15 "user.large" | `data.dstream.alloced_size` 8192 → 12288; `data.dstream.size` 8192 → 12288; `data.xattr_obj_id` 24 → 25 |
| catalog | removed | extent 0x18 @0 | `crypto_id`; `len_and_flags` 8192; `phys_block_num` |
| catalog | added | extent 0x19 @0 | `crypto_id`; `len_and_flags` 12288; `phys_block_num` |
| extent refs | removed | phys of 24 | `kind` 1; `len` 2; `owning_obj_id` 24; `refcnt` 1 |
| extent refs | added | phys of 25 | `kind` 1; `len` 3; `owning_obj_id` 25; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10049; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 9; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 25 → 26; `omap_oid`; `total_blocks_alloced` 3 → 6; `total_blocks_freed` 0 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 3 → 5 |
| catalog | changed | inode 0x15 | `change_time` |
| catalog | changed | xattr 0x15 "user.large" | `data.dstream.alloced_size` 8192 → 12288; `data.dstream.size` 8192 → 12288; `data.xattr_obj_id` 24 → 25 |
| catalog | removed | extent 0x18 @0 | `crypto_id`; `len_and_flags` 8192; `phys_block_num` |
| catalog | added | extent 0x19 @0 | `crypto_id`; `len_and_flags` 12288; `phys_block_num` |
| extent refs | removed | phys of 24 | `kind` 1; `len` 2; `owning_obj_id` 24; `refcnt` 1 |
| extent refs | added | phys of 25 | `kind` 1; `len` 3; `owning_obj_id` 25; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
