# Census: symlink

`ln -s file a/newlink`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

It agrees with section 2 of [the write-path note](../../../research/notes/write/03-filesystem-layer.md#2-records-per-operation). The target is stored as `com.apple.fs.symlink` with its terminating NUL, attribute flags 6 (embedded, owned by the file system), and the inode's mode is 0o120755.

## Against russet's writer

`harness/census-russet.sh` performed the same operation with `russet_write::ops::symlink` on a copy of each release's baseline, and `russet census --compare` set its census against macOS's (2026-11-24). Every record and field matched, apart from addresses, xids, checksums and times, except four, the same on both releases (the target attribute matches macOS's byte for byte):

- The new inode's `owner` and `group` are 99 where macOS's are 0. The census runs the operation as root; the writer stores 99, macOS's unknown owner, on everything it creates (WRITE-DESIGN.md "What is being built").
- `modified_by[0]` names `russet (0.1.0)`, with the macOS entry moved to `modified_by[1]`, where macOS refreshed its own entry. The writer stamps its first commit of a mount (WRITE-DESIGN.md "Catalog operations in step A").
- The container superblock's `counters[0]`, the count of checksums computed, differs. Nothing checks it ([commit.md](../commit.md)).
- The space manager's `devices[0].free_count` is 3 blocks higher and the main free queue's count 3 lower. macOS's unmount makes a second commit that rewrites the volume superblock and the two object-map blocks above it ([commit.md](../commit.md)); russet's unmount writes only block 0.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 25; `num_symlinks` 1 → 2; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 5; `write_generation_counter` 5 → 6 |
| catalog | added | drec 0x11 "newlink" | `date_added`; `file_id` 24; `flags` 10; `key.name_len_and_hash` 1979193352 |
| catalog | added | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 41453; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.4` "newlink"; `xf.4.flags` 2 |
| catalog | added | xattr 0x18 "com.apple.fs.symlink" | `data` 66696c6500; `flags` 6; `xdata_len` 5 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 64; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10064 → 10055; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 21; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `next_obj_id` 24 → 25; `num_symlinks` 1 → 2; `omap_oid`; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 4 → 5; `write_generation_counter` 5 → 6 |
| catalog | added | drec 0x11 "newlink" | `date_added`; `file_id` 24; `flags` 10; `key.name_len_and_hash` 1979193352 |
| catalog | added | inode 0x18 | `access_time`; `bsd_flags` 0; `change_time`; `create_time`; `default_protection_class` 0; `group` 0; `internal_flags` 32768; `mod_time`; `mode` 41453; `nchildren_or_nlink` 1; `owner` 0; `pad1` 0; `parent_id` 17; `private_id` 24; `uncompressed_size` 0; `write_generation_counter` 1; `xf.4` "newlink"; `xf.4.flags` 2 |
| catalog | added | xattr 0x18 "com.apple.fs.symlink" | `data` 66696c6500; `flags` 6; `xdata_len` 5 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
