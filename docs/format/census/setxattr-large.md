# Census: setxattr-large

`user.large = 8 KiB on a/file (a data stream)`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It agrees with section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation) on the attribute record, its file extent and a physical extent under a fresh identifier (`next_obj_id` +1), and the allocation counters. Not in the note:

- The attribute's flags are 0x11: stream (0x01) and 0x10, a bit the reference does not define.
- The stream gets no stream-id record, unlike a file's first data, although its physical extent has `refcnt` 1 under the stream's identifier.
- The stream's `total_bytes_written` stays 0.
- Inode 3, the private directory, changes too: `mod_time`, `change_time` and `write_generation_counter` 1 → 3.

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
| catalog | added | xattr 0x15 "user.large" | `data.dstream.alloced_size` 8192; `data.dstream.default_crypto_id` 0; `data.dstream.size` 8192; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 0; `data.xattr_obj_id` 24; `flags` 17; `xdata_len` 48 |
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
| catalog | added | xattr 0x15 "user.large" | `data.dstream.alloced_size` 8192; `data.dstream.default_crypto_id` 0; `data.dstream.size` 8192; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 0; `data.xattr_obj_id` 24; `flags` 17; `xdata_len` 48 |
| catalog | added | extent 0x18 @0 | `crypto_id`; `len_and_flags` 8192; `phys_block_num` |
| extent refs | added | phys of 24 | `kind` 1; `len` 2; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
