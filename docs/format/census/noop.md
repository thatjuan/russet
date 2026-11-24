# Census: noop

`mount and unmount, nothing else`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

No catalog record changes. Mounting read-write and unmounting writes two checkpoints (the container's `next_xid` moves by two), a new volume superblock with `modified_by[0]` and `unmount_time` updated, and a new container object-map entry for it. Three old metadata blocks join the main free queue and the free count drops by three. Every other page sets these apart.

The note's preamble says each operation updates `apfs_modified_by`. macOS stamps it at every read-write mount, with or without a change. `last_mod_time` moves only when something changes.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 51; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10061; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 15; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `unmount_time` |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 51; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10061; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 15; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x402 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `unmount_time` |
