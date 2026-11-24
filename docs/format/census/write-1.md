# Census: write-1

`1 byte at offset 0 of a/empty`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It agrees with section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation), in "write, new blocks" on the first data: a data-stream field on the inode (field flags 0x20), a stream-id record with `refcnt` 1, one file extent rounded up to a whole block, and one physical extent of kind 1 (new) with `refcnt` 1. `alloc_count` and `total_blocks_alloced` grow by one. `total_bytes_written` counts bytes, not blocks.

Not in the note: `write_generation_counter` moves once per write call, not once per operation. Compare [write-4k](write-4k.md), whose `dd` wrote in 512-byte calls and moved it from 1 to 9.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10053; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 6 → 7; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_alloced` 1 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x16 | `change_time`; `mod_time`; `write_generation_counter` 1 → 2; `xf.8.alloced_size` None → 4096; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 1; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 1 |
| catalog | added | dstream 0x16 | `refcnt` 1 |
| catalog | added | extent 0x16 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | added | phys of 22 | `kind` 1; `len` 1; `owning_obj_id` 22; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10053; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 6 → 7; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_alloced` 1 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x16 | `change_time`; `mod_time`; `write_generation_counter` 1 → 2; `xf.8.alloced_size` None → 4096; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 1; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 1 |
| catalog | added | dstream 0x16 | `refcnt` 1 |
| catalog | added | extent 0x16 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | added | phys of 22 | `kind` 1; `len` 1; `owning_obj_id` 22; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
