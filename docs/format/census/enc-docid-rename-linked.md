# Census: enc-docid-rename-linked

`as docid-rename-linked, on an encrypted volume`, on the baseline of [harness/guest/census-op.sh](../../../harness/guest/census-op.sh), by `harness/census.sh`.

## Against the write-path note

The volume is encrypted when created, with one key (`census-op.sh enc-<op>`). macOS changed the same records and fields as for the plain [docid-rename-linked](docid-rename-linked.md), the document-id index included, with the same values. The index's node is ciphertext on disk like the catalog's: it decrypts with the volume key and a tweak from its block address, and its object-map value has `OMAP_VAL_ENCRYPTED` (0x4). [document-ids.md](../document-ids.md) describes the index. russet's own rename, made by `harness/census-russet.sh` on this baseline, changes the same records and fields, the index included, with the same differences as on a plain volume. The two releases differ only in the container's and space manager's counters, which started from different values and moved by the same amounts.

## What macOS wrote

macOS 26 changed the same records and fields, to the same values, as macOS 27.

### macOS 27.2.1 (26B131)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 79 → 103; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10045 → 10035; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 37; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x409 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x409 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "new" | `date_added`; `file_id` 24; `flags` 8; `key.name_len_and_hash` 2929298436 |
| catalog | changed | drec 0x11 "file" | `date_added`; `file_id` 21 → 24; `xf.1` 1900000000000000 → None; `xf.1.flags` 2 → None |
| catalog | changed | inode 0x15 | `bsd_flags` 64 → 0; `change_time`; `nchildren_or_nlink` 2 → 1; `parent_id` 17 → 19; `xf.3` 03000000 → None; `xf.3.flags` 34 → None; `xf.4` "file" → "twin" |
| catalog | removed | sibling link 0x15 0x19 | `name` "file"; `parent_id` 17 |
| catalog | changed | inode 0x18 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34; `xf.4` "new" → "file" |
| catalog | removed | sibling map 0x19 | `file_id` 21 |
| document ids | changed | document id 3 | `inode` 0x15 → 0x18 |

### macOS 26.6.2 (25G83)

| Section | Change | Record | Fields |
|---|---|---|---|
| container | changed | container superblock | `counters[0]` 79 → 103; `header.checksum`; `header.xid`; `next_xid`; `omap_oid`; `xp_data_index`; `xp_data_next`; `xp_desc_index`; `xp_desc_next` |
| space manager | changed | space manager | `devices[0].free_count` 10045 → 10035; `free_queues[0].oldest_xid`; `free_queues[1].count` 27 → 37; `header.checksum`; `header.xid` |
| container omap | removed | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| container omap | added | oid 0x407 | `flags` 0; `paddr`; `size` 4096 |
| volume | changed | volume superblock | `cloneinfo_xid`; `header.checksum`; `header.xid`; `last_mod_time`; `modified_by[0].last_xid`; `modified_by[0].timestamp`; `omap_oid`; `unmount_time`; `xid_copy` |
| volume omap | removed | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x408 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | removed | oid 0x409 | `flags` 4; `paddr`; `size` 4096 |
| volume omap | added | oid 0x409 | `flags` 4; `paddr`; `size` 4096 |
| catalog | changed | inode 0x11 | `change_time`; `mod_time`; `nchildren_or_nlink` 5 → 4; `write_generation_counter` 6 → 7 |
| catalog | removed | drec 0x11 "new" | `date_added`; `file_id` 24; `flags` 8; `key.name_len_and_hash` 2929298436 |
| catalog | changed | drec 0x11 "file" | `date_added`; `file_id` 21 → 24; `xf.1` 1900000000000000 → None; `xf.1.flags` 2 → None |
| catalog | changed | inode 0x15 | `bsd_flags` 64 → 0; `change_time`; `nchildren_or_nlink` 2 → 1; `parent_id` 17 → 19; `xf.3` 03000000 → None; `xf.3.flags` 34 → None; `xf.4` "file" → "twin" |
| catalog | removed | sibling link 0x15 0x19 | `name` "file"; `parent_id` 17 |
| catalog | changed | inode 0x18 | `bsd_flags` 0 → 64; `change_time`; `xf.3` None → 03000000; `xf.3.flags` None → 34; `xf.4` "new" → "file" |
| catalog | removed | sibling map 0x19 | `file_id` 21 |
| document ids | changed | document id 3 | `inode` 0x15 → 0x18 |
