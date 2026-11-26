# Census: rename-link-primary

`mv a/file a/moved, a/file having a second link, b/twin`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The renamed entry is the inode's primary name, the first of two links. Its directory entry moves to the new name's hash and keeps its `date_added`, flags and sibling-id field. The sibling link with that id changes its name and keeps its parent. The inode's name field follows the entry, its `parent_id` stays, and only its `change_time` moves. The parent changes as in [rename-within](rename-within.md). The second link, `b/twin`, and both sibling maps stay as they were.

The macOS 27 run allocated one more object before the operation, so its inode and sibling ids are one higher than macOS 26's; the records and fields are the same.

## What macOS wrote

The two releases differ:

- only macOS 27: catalog added drec 0x12 "moved": date_added, file_id=22, flags=8, key.name_len_and_hash=2530459654, xf.1=1900000000000000, xf.1.flags=2
- only macOS 27: catalog changed inode 0x12: change_time, mod_time, write_generation_counter=6
- only macOS 27: catalog changed inode 0x16: change_time, xf.4="moved"
- only macOS 27: catalog changed sibling link 0x16 0x19: name="moved"
- only macOS 27: catalog removed drec 0x12 "file": date_added, file_id=22, flags=8, key.name_len_and_hash=972129285, xf.1=1900000000000000, xf.1.flags=2
- only macOS 27: container changed container superblock: counters[0]=77, header.checksum, header.xid, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 27: space manager changed space manager: devices[0].free_count=10048, free_queues[0].oldest_xid, free_queues[1].count=27, header.checksum, header.xid
- only macOS 26: catalog added drec 0x11 "moved": date_added, file_id=21, flags=8, key.name_len_and_hash=2530459654, xf.1=1800000000000000, xf.1.flags=2
- only macOS 26: catalog changed inode 0x11: change_time, mod_time, write_generation_counter=6
- only macOS 26: catalog changed inode 0x15: change_time, xf.4="moved"
- only macOS 26: catalog changed sibling link 0x15 0x18: name="moved"
- only macOS 26: catalog removed drec 0x11 "file": date_added, file_id=21, flags=8, key.name_len_and_hash=972129285, xf.1=1800000000000000, xf.1.flags=2
- only macOS 26: container changed container superblock: counters[0]=64, header.checksum, header.xid, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 26: space manager changed space manager: devices[0].free_count=10055, free_queues[0].oldest_xid, free_queues[1].count=21, header.checksum, header.xid

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 56 → 77; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10057 → 10048; `free_queues[0].oldest_xid`; `free_queues[1].count` 18 → 27; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x12 | `change_time`; `mod_time`; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x12 "file" | `date_added`; `file_id` 22; `flags` 8; `key.name_len_and_hash` 972129285; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | added | drec 0x12 "moved" | `date_added`; `file_id` 22; `flags` 8; `key.name_len_and_hash` 2530459654; `xf.1` 1900000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x16 | `change_time`; `xf.4` "file" → "moved" |
| catalog | changed | sibling link 0x16 0x19 | `name` "file" → "moved" |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `write_generation_counter` 5 → 6 |
| catalog | removed | drec 0x11 "file" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 972129285; `xf.1` 1800000000000000; `xf.1.flags` 2 |
| catalog | added | drec 0x11 "moved" | `date_added`; `file_id` 21; `flags` 8; `key.name_len_and_hash` 2530459654; `xf.1` 1800000000000000; `xf.1.flags` 2 |
| catalog | changed | inode 0x15 | `change_time`; `xf.4` "file" → "moved" |
| catalog | changed | sibling link 0x15 0x18 | `name` "file" → "moved" |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
