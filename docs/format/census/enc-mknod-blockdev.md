# Census: enc-mknod-blockdev

`mknod a/newblock b 1 5, on an encrypted volume`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The volume is encrypted when created, with one key, as the `enc-new` fixture is (`census-op.sh enc-<op>`). macOS changed the same records and fields as for the plain [mknod-blockdev](mknod-blockdev.md), with the same values; only the catalog nodes it rewrote are encrypted, which the census does not show. A FIFO, socket or device node keeps `default_protection_class` 4, gets no crypto-state record and no data stream, and a device keeps its `INO_EXT_TYPE_RDEV` field. russet's own node, made by `harness/census-russet.sh` on this baseline, changes the same records and fields. Its new inode stores owner and group 99, russet's default, where macOS stores root's 0, as on a plain volume; the rest is the commit bookkeeping every census shows. The two releases differ only in the container's and space manager's counters, which started from different values and moved by the same amounts.

## What macOS wrote

The two releases differ:

- only macOS 27: container changed container superblock: counters[0]=97, header.checksum, header.xid, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 27: space manager changed space manager: devices[0].free_count=10041, free_queues[0].oldest_xid, free_queues[1].count=33, header.checksum, header.xid
- only macOS 26: container changed container superblock: counters[0]=101, header.checksum, header.xid, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 26: space manager changed space manager: devices[0].free_count=10038, free_queues[0].oldest_xid, free_queues[1].count=36, header.checksum, header.xid

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 74 → 97; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10050 → 10041; `free_queues[0].oldest_xid`; `free_queues[1].count` 24 → 33; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 25; `num_other_fsobjects` 0 → 1; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 5; `write_generation_counter` 5 → 6 |
| catalog | added | drec 0x11 "newblock" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 412067849 |
| catalog | added | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 24996; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 05000001; `xf.14.flags` 34; `xf.4` "newblock"; `xf.4.flags` 2 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 78 → 101; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10047 → 10038; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 36; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 25; `num_other_fsobjects` 0 → 1; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 5; `write_generation_counter` 5 → 6 |
| catalog | added | drec 0x11 "newblock" | `date_added`; `file_id` 24; `flags` 6; `key.name_len_and_hash` 412067849 |
| catalog | added | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 4; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 24996; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.14` 05000001; `xf.14.flags` 34; `xf.4` "newblock"; `xf.4.flags` 2 |
