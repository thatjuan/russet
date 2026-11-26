# Census: setxattr-embedded-large

`replace the embedded user.x on a/file with 8 KiB`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The embedded value of `user.x` becomes a stream, as for a new [large attribute](setxattr-large.md): the record's flags go from 0x02 to 0x11, it names a fresh stream, `next_obj_id` +1, and the stream gets one file extent and one physical extent with `refcnt` 1. Inode 3 changes as in setxattr-large.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10052; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 6 → 8; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 25; `omap_oid`; `total_blocks_alloced` 1 → 3; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x15 | `change_time` |
| catalog | changed | xattr 0x15 "user.x" | `data` 76 → None; `data.dstream.alloced_size` None → 8192; `data.dstream.default_crypto_id` None → 0; `data.dstream.size` None → 8192; `data.dstream.total_bytes_read` None → 0; `data.dstream.total_bytes_written` None → 0; `data.xattr_obj_id` None → 24; `flags` 2 → 17; `xdata_len` 1 → 48 |
| catalog | added | extent 0x18 @0 | `crypto_id`; `len_and_flags` 8192; `phys_block_num` |
| extent refs | added | phys of 24 | `kind` 1; `len` 2; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10052; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 6 → 8; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 25; `omap_oid`; `total_blocks_alloced` 1 → 3; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x3 | `change_time`; `mod_time`; `write_generation_counter` 1 → 3 |
| catalog | changed | inode 0x15 | `change_time` |
| catalog | changed | xattr 0x15 "user.x" | `data` 76 → None; `data.dstream.alloced_size` None → 8192; `data.dstream.default_crypto_id` None → 0; `data.dstream.size` None → 8192; `data.dstream.total_bytes_read` None → 0; `data.dstream.total_bytes_written` None → 0; `data.xattr_obj_id` None → 24; `flags` 2 → 17; `xdata_len` 1 → 48 |
| catalog | added | extent 0x18 @0 | `crypto_id`; `len_and_flags` 8192; `phys_block_num` |
| extent refs | added | phys of 24 | `kind` 1; `len` 2; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
