# Census: write-cloned

`1 byte at offset 0 of a/clone, a clone of a/file`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It agrees with section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation), "write, shared blocks", on a new private id (`private_id` 21 → 25, `next_obj_id` +1), a new stream-id record, a new file extent, and the old stream's `refcnt` dropping from 2 to 1. It differs on the rest:

- No physical extent is split or re-counted. The clone's sharing is counted in the stream-id record, and the old block's physical extent is unchanged.
- The new physical extent's `owning_obj_id` is the inode's identifier (24), not the new stream's (25). For a file's first data the two are the same ([write-1](write-1.md)), so only a clone shows which it is.
- The cloned flag changes as `internal_flags` 0x8410 → 0x8400: bit 0x10 is cleared, and 0x400 stays.
- The new stream carries the old one's counters: `total_bytes_written` goes from 6 to 7.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10053; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 6 → 7; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 25 → 26; `omap_oid`; `total_blocks_alloced` 1 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | dstream 0x15 | `refcnt` 2 → 1 |
| catalog | changed | inode 0x18 | `change_time`; `internal_flags` 33808 → 33792; `mod_time`; `private_id` 21 → 25; `write_generation_counter` 1 → 2; `xf.8.total_bytes_written` 6 → 7 |
| catalog | added | dstream 0x19 | `refcnt` 1 |
| catalog | added | extent 0x19 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | added | phys of 24 | `kind` 1; `len` 1; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10053; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 22; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 6 → 7; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 25 → 26; `omap_oid`; `total_blocks_alloced` 1 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | dstream 0x15 | `refcnt` 2 → 1 |
| catalog | changed | inode 0x18 | `change_time`; `internal_flags` 33808 → 33792; `mod_time`; `private_id` 21 → 25; `write_generation_counter` 1 → 2; `xf.8.total_bytes_written` 6 → 7 |
| catalog | added | dstream 0x19 | `refcnt` 1 |
| catalog | added | extent 0x19 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | added | phys of 24 | `kind` 1; `len` 1; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
