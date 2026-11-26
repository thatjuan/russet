# Census: compressed-append-lzvn

`append 1 byte to a/inline and a/fork, LZVN-compressed`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the rewrite in WRITE-DESIGN.md

macOS rewrites each file as an ordinary one, as [WRITE-DESIGN.md](../../WRITE-DESIGN.md#convert-a-compressed-file) and the [refusal note](../../../research/notes/write/04-encryption-compression-refusals.md#what-a-rewrite-as-an-ordinary-file-must-change) describe. The baseline adds two files made with `aa extract -afsc lzvn -afsc-all`, as the `compressed` fixture's are: `a/inline`, 3 KiB of text whose compressed form fits in `com.apple.decmpfs` (type 7), and `a/fork`, 200 KiB compressed into a resource fork (type 8). On both files:

- The inode keeps its identifier and `private_id`. `UF_COMPRESSED` (0x20) leaves `bsd_flags`, `INODE_HAS_UNCOMPRESSED_SIZE` (0x40000) leaves `internal_flags` and `uncompressed_size` becomes 0. `a/fork` swaps `INODE_HAS_RSRC_FORK` (0x4000) for `INODE_NO_RSRC_FORK` (0x8000); `a/inline` had the latter already.
- The inode gains a data stream whose size is the old size plus the byte, with `total_bytes_written` equal to it, a stream-id record with one reference and one file extent of the whole allocation.
- `com.apple.decmpfs` goes. For `a/inline` it is an attribute stream, whose extent and physical record go with it; for `a/fork` it is a 16-byte embedded header. `a/fork`'s `com.apple.ResourceFork` goes with its stream, extent and physical record.
- The write generation counter advances by several steps, more on the fork-form file.

## Against russet's writer

`harness/census-russet.sh` appended the byte with `russet_write::ops::write` on a copy of each release's baseline, and `russet census --compare` set its census against macOS's (2026-11-26). The records and fields matched, apart from addresses, xids, checksums and times, except these, the same on both releases:

- The write generation counter advances once per file on russet's side, by one write, against several on macOS's. Nothing checks it ([checker.md](../checker.md)).
- `modified_by[0]`, the container superblock's `counters[0]` and the space manager's free count and main queue differ as for every russet commit ([create](create.md), [unlink-fifo](unlink-fifo.md)).

The releases differ only in the space counters: macOS 27's session allocated and freed 13 more blocks than macOS 26's, with the same net `alloc_count`, and wrote the same records.

russet stages the decoded content with the appended byte as one write, so the stream has one physical extent of 51 blocks, as macOS's does.
## What macOS wrote

The two releases differ:

- only macOS 27: container changed container superblock: counters[0]=79, header.checksum, header.xid, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 27: space manager changed space manager: devices[0].free_count=9980, free_queues[0].oldest_xid, free_queues[1].count=44, header.checksum, header.xid
- only macOS 27: volume changed volume superblock: alloc_count=58, cloneinfo_xid, extentref_tree_oid, header.checksum, header.xid, last_mod_time, modified_by[0].last_xid, modified_by[0].timestamp, omap_oid, total_blocks_alloced=68, total_blocks_freed=15, unmount_time
- only macOS 26: container changed container superblock: counters[0]=65, header.checksum, header.xid, next_xid, omap_oid, xp_data_index, xp_data_next, xp_desc_index, xp_desc_next
- only macOS 26: space manager changed space manager: devices[0].free_count=10000, free_queues[0].oldest_xid, free_queues[1].count=24, header.checksum, header.xid
- only macOS 26: volume changed volume superblock: alloc_count=58, cloneinfo_xid, extentref_tree_oid, header.checksum, header.xid, last_mod_time, modified_by[0].last_xid, modified_by[0].timestamp, omap_oid, total_blocks_alloced=55, total_blocks_freed=2, unmount_time

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 79; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 9980; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 44; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 58; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_alloced` 3 → 68; `total_blocks_freed` 0 → 15; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x18 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 278528 → 32768; `mod_time`; `uncompressed_size` 204800 → 0; `write_generation_counter` 3 → 9; `xf.8.alloced_size` None → 208896; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 204801; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 204801 |
| catalog | removed | xattr 0x18 "com.apple.decmpfs" | `data` 66706d63080000000020030000000000; `flags` 2; `xdata_len` 16 |
| catalog | removed | xattr 0x18 "com.apple.ResourceFork" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 2083; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 2063; `data.xattr_obj_id` 27; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x18 | `refcnt` 1 |
| catalog | added | extent 0x18 @0 | `crypto_id`; `len_and_flags` 208896; `phys_block_num` |
| catalog | changed | inode 0x19 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 294912 → 32768; `mod_time`; `uncompressed_size` 3072 → 0; `write_generation_counter` 2 → 4; `xf.8.alloced_size` None → 4096; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 3073; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 3073 |
| catalog | removed | xattr 0x19 "com.apple.decmpfs" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 185; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 185; `data.xattr_obj_id` 26; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x19 | `refcnt` 1 |
| catalog | added | extent 0x19 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1a @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1b @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | removed | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | removed | phys of 24 | `kind` 1; `len` 1; `owning_obj_id` 24; `refcnt` 1 |
| extent refs | added | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | added | phys of 24 | `kind` 1; `len` 51; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 43 → 65; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10062 → 10000; `free_queues[0].oldest_xid`; `free_queues[1].count` 12 → 24; `header.checksum`; `header.xid` |
| volume | changed | volume superblock | `alloc_count` 8 → 58; `cloneinfo_xid`; `extentref_tree_oid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `total_blocks_alloced` 3 → 55; `total_blocks_freed` 0 → 2; `unmount_time` |
| volume omap | removed | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| volume omap | added | oid 0x404 | `flags` 0; `paddr`; `size` 4096 |
| catalog | changed | inode 0x18 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 278528 → 32768; `mod_time`; `uncompressed_size` 204800 → 0; `write_generation_counter` 3 → 9; `xf.8.alloced_size` None → 208896; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 204801; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 204801 |
| catalog | removed | xattr 0x18 "com.apple.decmpfs" | `data` 66706d63080000000020030000000000; `flags` 2; `xdata_len` 16 |
| catalog | removed | xattr 0x18 "com.apple.ResourceFork" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 2083; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 2063; `data.xattr_obj_id` 27; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x18 | `refcnt` 1 |
| catalog | added | extent 0x18 @0 | `crypto_id`; `len_and_flags` 208896; `phys_block_num` |
| catalog | changed | inode 0x19 | `bsd_flags` 32 → 0; `change_time`; `internal_flags` 294912 → 32768; `mod_time`; `uncompressed_size` 3072 → 0; `write_generation_counter` 2 → 4; `xf.8.alloced_size` None → 4096; `xf.8.default_crypto_id` None → 0; `xf.8.flags` None → 32; `xf.8.size` None → 3073; `xf.8.total_bytes_read` None → 0; `xf.8.total_bytes_written` None → 3073 |
| catalog | removed | xattr 0x19 "com.apple.decmpfs" | `data.dstream.alloced_size` 4096; `data.dstream.default_crypto_id` 0; `data.dstream.size` 185; `data.dstream.total_bytes_read` 0; `data.dstream.total_bytes_written` 185; `data.xattr_obj_id` 26; `flags` 1; `xdata_len` 48 |
| catalog | added | dstream 0x19 | `refcnt` 1 |
| catalog | added | extent 0x19 @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1a @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| catalog | removed | extent 0x1b @0 | `crypto_id`; `len_and_flags` 4096; `phys_block_num` |
| extent refs | removed | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | removed | phys of 24 | `kind` 1; `len` 1; `owning_obj_id` 24; `refcnt` 1 |
| extent refs | added | phys of 25 | `kind` 1; `len` 1; `owning_obj_id` 25; `refcnt` 1 |
| extent refs | added | phys of 24 | `kind` 1; `len` 51; `owning_obj_id` 24; `refcnt` 1 |

Also changed, as by every mount and unmount ([noop](noop.md)): container omap oid 0x402.
