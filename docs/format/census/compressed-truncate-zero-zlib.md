# Census: compressed-truncate-zero-zlib

`truncate a/inline and a/fork to 0, zlib`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against WRITE-DESIGN.md

The baseline adds two files made with `aa extract -afsc zlib -afsc-all`, as the `compressed` fixture's are: `a/inline`, 3 KiB of text whose compressed form fits in `com.apple.decmpfs` (type 3), and `a/fork`, 200 KiB compressed into a resource fork (type 4). Truncating each to zero changes metadata alone, as [WRITE-DESIGN.md](../../WRITE-DESIGN.md#streams-shared-blocks-and-compression) expects, but the file it leaves is not quite the empty file the design described. On both files:

- `com.apple.decmpfs` goes: for `a/inline` an attribute stream, with its extent and physical record, for `a/fork` a 16-byte embedded header. `a/fork`'s `com.apple.ResourceFork` goes with its stream.
- `UF_COMPRESSED`, `INODE_HAS_UNCOMPRESSED_SIZE` and `uncompressed_size` clear as in a rewrite ([compressed-append-lzvn](compressed-append-lzvn.md)), and `a/fork` swaps `INODE_HAS_RSRC_FORK` for `INODE_NO_RSRC_FORK`.
- The inode gains a data stream of size 0, with no extents, whose `total_bytes_written` is the old uncompressed size, and a stream-id record with one reference. An ordinary file macOS creates empty has neither ([create](create.md)).
- Nothing is decoded, and no data block is written.

## Against russet's writer

`harness/census-russet.sh` truncated both files with `russet_write::ops::truncate` on a copy of each release's baseline, and `russet census --compare` set its census against macOS's (2026-11-26). The records and fields matched, apart from addresses, xids, checksums and times, except these, the same on both releases:

- The write generation counter advances once on russet's side and by several steps on macOS's. Nothing checks it.
- macOS allocated and freed one more block than russet, with the same net `alloc_count`.
- `modified_by[0]`, the container superblock's `counters[0]` and the space manager's free count and main queue differ as for every russet commit ([create](create.md), [unlink-fifo](unlink-fifo.md)).

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10051; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 25; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 6; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_alloced` 3 → 4; `total_blocks_freed` 0 → 3; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x18 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 278528 → 32768; `mod_time`; `uncompressed_size` 204800 → 0; `write_generation_counter` 4 → 10; `xf.8.alloced_size` None → 0; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 0; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 204800 |
| catalog | removed | xattr 0x18 "com.apple.decmpfs" | `data` 66706d63040000000020030000000000; `flags` 2; `xdata_len` 16 |
| catalog | removed | xattr 0x18 "com.apple.ResourceFork" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 2297; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 2001; `data.xattr_obj_id` 27; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x18 | `refcnt` 1 |
| catalog | changed | inode 0x19 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 294912 → 32768; `mod_time`; `uncompressed_size` 3072 → 0; `write_generation_counter` 2 → 4; `xf.8.alloced_size` None → 0; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 0; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 3072 |
| catalog | removed | xattr 0x19 "com.apple.decmpfs" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 150; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 150; `data.xattr_obj_id` 26; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x19 | `refcnt` 1 |
| catalog | removed | extent 0x1a @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1b @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | removed | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | removed | phys of 24 | `kind` 1; `len` 1; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10051; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 25; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 6; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_alloced` 3 → 4; `total_blocks_freed` 0 → 3; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x18 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 278528 → 32768; `mod_time`; `uncompressed_size` 204800 → 0; `write_generation_counter` 4 → 10; `xf.8.alloced_size` None → 0; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 0; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 204800 |
| catalog | removed | xattr 0x18 "com.apple.decmpfs" | `data` 66706d63040000000020030000000000; `flags` 2; `xdata_len` 16 |
| catalog | removed | xattr 0x18 "com.apple.ResourceFork" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 2297; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 2001; `data.xattr_obj_id` 27; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x18 | `refcnt` 1 |
| catalog | changed | inode 0x19 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 294912 → 32768; `mod_time`; `uncompressed_size` 3072 → 0; `write_generation_counter` 2 → 4; `xf.8.alloced_size` None → 0; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 0; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 3072 |
| catalog | removed | xattr 0x19 "com.apple.decmpfs" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 150; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 150; `data.xattr_obj_id` 26; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x19 | `refcnt` 1 |
| catalog | removed | extent 0x1a @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1b @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | removed | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | removed | phys of 24 | `kind` 1; `len` 1; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
