# Census: removexattr-large

`remove an 8 KiB user.large from a/file`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The attribute record, its stream's file extent and its physical extent go, the blocks are freed (`total_blocks_freed` +2, `alloc_count` −2), and the inode's `change_time` moves, as for an [embedded attribute](removexattr.md). Inode 3 does not change.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10052; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 6; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_freed` 0 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x15 | `change_time` |
| catalog | removed | xattr 0x15 "user.large" | `data.dstream.alloced_size` 8192; `data.dstream.default_crypto_id` 0; `data.dstream.size` 8192; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 0; `data.xattr_obj_id` 24; `flags` 17; `xdata_len` 48 |
| catalog | removed | extent 0x18 @0 | `crypto_id`; `len_and_flags` 8192; `phys_block_num` |
| extent refs | removed | phys of 24 | `kind` 1; `len` 2; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10052; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 6; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_freed` 0 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x15 | `change_time` |
| catalog | removed | xattr 0x15 "user.large" | `data.dstream.alloced_size` 8192; `data.dstream.default_crypto_id` 0; `data.dstream.size` 8192; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 0; `data.xattr_obj_id` 24; `flags` 17; `xdata_len` 48 |
| catalog | removed | extent 0x18 @0 | `crypto_id`; `len_and_flags` 8192; `phys_block_num` |
| extent refs | removed | phys of 24 | `kind` 1; `len` 2; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
