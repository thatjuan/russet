# Census: compressed-open-lzvn

`open a/inline and a/fork for writing and close them`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the rewrite in WRITE-DESIGN.md

The baseline adds two files made with `aa extract -afsc lzvn -afsc-all`, as the `compressed` fixture's are: `a/inline`, 3 KiB of text whose compressed form fits in `com.apple.decmpfs` (type 7), and `a/fork`, 200 KiB compressed into a resource fork (type 8). The operation opens each for writing and closes it without writing, and macOS rewrites both as ordinary files, record for record as in [compressed-append-lzvn](compressed-append-lzvn.md) but for the appended byte, as the [refusal note](../../../research/notes/write/04-encryption-compression-refusals.md#what-macos-does-when-a-compressed-file-changes) found on macOS 27. russet keeps them compressed: Juan's step D decision 4 converts only on a nonempty write or a size-changing truncate ([WRITE-DESIGN.md](../../WRITE-DESIGN.md#step-d-decisions-taken-on-2026-11-25)), and russet's writable open changes nothing on disk. This page records the difference the decision chose.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10001; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 57; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_alloced` 3 → 54; `total_blocks_freed` 0 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x18 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 278528 → 32768; `mod_time`; `uncompressed_size` 204800 → 0; `write_generation_counter` 3 → 8; `xf.8.alloced_size` None → 204800; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 204800; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 204800 |
| catalog | removed | xattr 0x18 "com.apple.decmpfs" | `data` 66706d63080000000020030000000000; `flags` 2; `xdata_len` 16 |
| catalog | removed | xattr 0x18 "com.apple.ResourceFork" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 2083; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 2063; `data.xattr_obj_id` 27; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x18 | `refcnt` 1 |
| catalog | added | extent 0x18 @0 | `crypto_id`; `len_and_flags` 204800; `phys_block_num` |
| catalog | changed | inode 0x19 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 294912 → 32768; `mod_time`; `uncompressed_size` 3072 → 0; `write_generation_counter` 2 → 3; `xf.8.alloced_size` None → 4096; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 3072; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 3072 |
| catalog | removed | xattr 0x19 "com.apple.decmpfs" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 185; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 185; `data.xattr_obj_id` 26; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x19 | `refcnt` 1 |
| catalog | added | extent 0x19 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1a @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1b @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | removed | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | removed | phys of 24 | `kind` 1; `len` 1; `owning_obj_id` 24; `refcnt` 1 |
| extent refs | added | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | added | phys of 24 | `kind` 1; `len` 50; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10001; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 57; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_alloced` 3 → 54; `total_blocks_freed` 0 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x18 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 278528 → 32768; `mod_time`; `uncompressed_size` 204800 → 0; `write_generation_counter` 3 → 8; `xf.8.alloced_size` None → 204800; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 204800; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 204800 |
| catalog | removed | xattr 0x18 "com.apple.decmpfs" | `data` 66706d63080000000020030000000000; `flags` 2; `xdata_len` 16 |
| catalog | removed | xattr 0x18 "com.apple.ResourceFork" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 2083; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 2063; `data.xattr_obj_id` 27; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x18 | `refcnt` 1 |
| catalog | added | extent 0x18 @0 | `crypto_id`; `len_and_flags` 204800; `phys_block_num` |
| catalog | changed | inode 0x19 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 294912 → 32768; `mod_time`; `uncompressed_size` 3072 → 0; `write_generation_counter` 2 → 3; `xf.8.alloced_size` None → 4096; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 3072; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 3072 |
| catalog | removed | xattr 0x19 "com.apple.decmpfs" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 185; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 185; `data.xattr_obj_id` 26; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x19 | `refcnt` 1 |
| catalog | added | extent 0x19 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1a @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1b @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | removed | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | removed | phys of 24 | `kind` 1; `len` 1; `owning_obj_id` 24; `refcnt` 1 |
| extent refs | added | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | added | phys of 24 | `kind` 1; `len` 50; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
