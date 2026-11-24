# Write path: the file-system layer

This note covers what a POSIX operation must write inside one volume: the catalog B-tree, its records, the extent-reference tree and the volume superblock counters. Checkpoints, the space manager, object maps and the reaper are in the container note; ciphers and compression are in theirs. It builds on [04-write-support.md](../04-write-support.md) and does not repeat it.

Conventions: "Ref p. N" is a page of Apple's reference [R1]. "Observed in fixture X" is a byte-level reading of `fixtures/out/X.img.gz` made with throwaway scripts. Each section keeps sources, fixtures and our conclusions apart. "Unconfirmed" marks anything we did not verify.

## The fixtures and their limits

Four unencrypted images were read: `plain-ci`, `plain-cs`, `gpt` and `compressed`, written by macOS 27.2.1 (`apfs_kext 3288.41.1`). `fsck_apfs -n` passed all of them, so every layout described below is one Apple's checker accepts.

The evidence is narrow. In each image every catalog node carries one transaction id (3 in `plain-ci`, where the container is at 4), so all content reached disk in one transaction and nothing shows how macOS rewrites a node across transactions. The volumes are minutes old, were written by one macOS version, and hold no snapshot, access control list, Finder info, document id, directory-statistics record, preallocated file or device node. They have feature flags 0x2 and incompatible flags 0x1 or 0x8 only. The content script deletes and renames nothing.

New evidence should come from one-operation diffs: build an image on macOS, detach it so the state is committed, copy it, reattach, perform one operation, detach, and compare the records of the two copies. The summary table names the operation for each open point.

## 1. B-tree modification

*Sources.* The reference documents node layout well enough to implement (Ref pp. 122–129): header, table of contents, a key area growing up and a value area growing down into shared free space, and `btree_info_t` at the end of the root. Entries are padded to eight bytes unless the tree has `BTREE_KV_NONALIGNED` (p. 123). The table of contents holds `kvoff_t` when `BTNODE_FIXED_KV_SIZE` is set and `kvloc_t` otherwise; Apple resizes it eight entries at a time and says other implementations may choose differently (pp. 123, 131). Each free list gives the offset of the first free chunk and the total free bytes; a chunk starts with an `nloc_t` holding its length and the next offset, ending at `BTOFF_INVALID` (pp. 125, 128). `bt_longest_key` and `bt_longest_val` are the longest "ever" stored; `bt_key_count` and `bt_node_count` are current totals (pp. 126–127).

Modification is not described. Splitting gets one sentence under `BTREE_SEQUENTIAL_INSERT`: nodes normally split in half when almost full, and with the flag a new node is added (p. 130). `BTREE_NODE_MIN_ENTRY_COUNT` caps key size so that four entries fit a non-leaf node, because Apple splits proactively (pp. 133–134). Delete, merge, rebalance, minimum fill, free-list order and compaction are absent. Key order is object id, then type, then name "lexicographically" for attributes and directory entries (p. 71); hashed directory keys, file-extent offsets and sibling ids are not mentioned. An independent description current to macOS 27 beta says hashed keys compare the 32-bit length-and-hash word numerically, then the name bytes [S13], and that a node is compacted when its total free space suffices but its contiguous space does not [S6].

*Fixtures.* Observed in fixture `plain-ci`, catalog of 318 one-block nodes, three levels, 15,389 records:

| Question | Observation |
|---|---|
| Tree flags | Catalog 0x42: `BTREE_SEQUENTIAL_INSERT` and `BTREE_KV_NONALIGNED`. Extent-reference tree 0x52, volume object map 0x12. Key and value offsets take every residue modulo 8. |
| `btree_info_t` | `bt_key_count` and `bt_node_count` equal a recount in all four images. `bt_longest_key` 268 and `bt_longest_val` 1,005 equal the current maxima. |
| Fill, ascending inserts | 225 leaves hold 44 records each (22 inodes with their attribute) and are 97% full; the next pair would not fit. |
| Fill, random inserts | The 77 leaves holding only the 5,000 hash-ordered entries of `bigdir` average 69% full, from 13% to 98%; 17 are below 40%. Other images have leaves at 9.5% and one leaf with a single record. |
| Table of contents | Sized in multiples of eight entries, zero to seven unused. Fixed-size object-map leaves reserve all 112 entries. |
| Free lists | Used: eight nodes have a non-empty key or value list. Chains are not sorted by offset (node at block 760: 1179, 42, 1163, 1171, 1871) and adjacent chunks are not merged. The list length also counts fragments left off the chain: one node has a value list with offset `BTOFF_INVALID` and length 10, covering gaps of 3, 3 and 4 bytes. |
| Accounting | In every node of every tree: table-of-contents space + key bytes + value bytes + shared free space + both free-list lengths = node size − 56 (− 40 in the root). |
| Physical order | Keys and values sit in insertion order; only the table of contents is sorted. Non-leaf catalog nodes have flags 0, eight-byte values and a full copy of each child's first key. |
| Key order | No violation of (object id, type, then hash word, extent offset or sibling id). Attribute names sort bytewise (`com.apple.ResourceFork` before `com.apple.decmpfs`). No two entries of one directory share a hash, so the tie-break is unobserved. |

*We conclude.* A writer must maintain `bt_key_count` and `bt_node_count` exactly; `fsck_apfs` reports a wrong key count as an error (section 10). It should treat the longest fields as high-water marks, keep the accounting identity above and obey each tree's own alignment flag. Nothing found requires a split point, a minimum fill or sorted free lists: macOS's own output has leaves 13% full and unsorted, unmerged chains. Every modified node is rewritten at a new address anyway, so the simplest safe writer repacks each node it touches and leaves both free lists empty, as 310 of 318 nodes already are. Unconfirmed: whether `fsck_apfs` walks free-list chains, and whether it accepts an empty non-root leaf; a writer should remove empty nodes. Multi-block nodes were not seen; refuse to modify a tree whose `bt_node_size` differs from the block size.

## 2. Records per operation

Basis: R reference, F fixtures, S an independent description [S14–S16], I our inference. Every operation also updates the touched inode's `change_time`, the parent's `mod_time`, `change_time` and `write_generation_counter` when a directory entry changes (F: 5,001 after 5,000 creates), `apfs_last_mod_time` and `apfs_modified_by` (Ref p. 57). On an encrypted volume each new extent also needs a `crypto_id`, and per-file crypto-state records exist only on iOS apart from one placeholder (Ref p. 85); the encryption note covers both.

| Operation | Inserted | Changed | Deleted | Counters | Basis |
|---|---|---|---|---|---|
| create | inode with name field; directory entry | parent `nchildren` +1 | | `apfs_num_files` +1, `apfs_next_obj_id` +1 | R F |
| mkdir | inode; entry; directory-statistics record if the parent has `INODE_MAINTAIN_DIR_STATS` | parent `nchildren` +1 | | `apfs_num_directories` +1, next id | R F |
| symlink | inode; entry; attribute `com.apple.fs.symlink` | parent | | `apfs_num_symlinks` +1, next id | R F |
| mknod | inode, with device field for block and character devices; entry | parent | | `apfs_num_other_fsobjects` +1, next id | R, F for a FIFO |
| link | entry with sibling-id field; sibling link and sibling map. First extra link: the same three for the original name | inode `nlink` +1; new parent `nchildren` +1 | | next id +1, or +2 the first time | F S |
| unlink, other links remain | | `nlink` −1; inode parent id and name when the primary goes | entry, its sibling link and map | parent `nchildren` −1 | R S |
| unlink, last link | | data-stream id `refcnt` −1; physical extents `refcnt` −1 | entry, inode, attributes, stream id at 0, file extents, physical extents at 0 | `apfs_num_files` −1, `apfs_fs_alloc_count`, `apfs_total_blocks_freed` | R I |
| rmdir | | parent `nchildren` −1 | entry, inode, attributes, statistics record | `apfs_num_directories` −1 | R I |
| rename, same directory | entry under the new hash, keeping file id, `date_added`, flags and fields | inode name field; sibling link name | old entry | | R p. 80, I |
| rename, across directories | same, with new `date_added` | inode parent id; both parents' `nchildren`; statistics chain | old entry | | I |
| rename over a name | as above | | target, as unlink | as unlink | I; document id must survive, R p. 110 |
| chmod, chown, utimens | | inode fields, `write_generation_counter` | | | R p. 76 |
| write, new blocks | file extent; physical extent, kind NEW, `refcnt` 1; stream id and stream field on first data | stream size, `alloced_size`, `total_bytes_written`; extents extended | | `apfs_fs_alloc_count`, `apfs_total_blocks_alloced` | R F |
| write, shared blocks | new private id, stream id, copied file extents, new extents | old stream id −1; physical extents split and re-counted; cloned flag | | next id +1, allocation | F, section 5 |
| truncate down | | stream sizes; last extent trimmed; tail of last block zeroed | extents past the end; physical extents at 0 | allocation counters | R pp. 90–91, I |
| extend past the end; fallocate punch hole or zero range | file extent with physical block 0; sparse-bytes field | `INODE_IS_SPARSE`; stream sizes | punched extents | allocation counters | F |
| fallocate, preallocate | file extent past the end | `alloced_size` above the size | | allocation counters | I, section 4 |
| setxattr | attribute; for a stream, file extents and a physical extent under a fresh id | inode flags for a resource fork | old value | next id, allocation | R F |
| removexattr | | | attribute and its stream | allocation | R |

Unconfirmed: whether macOS deletes a large or still-open file inline or parks it first; the user reports in section 10 about `nchildren` of object 3, the private directory, suggest it holds such files.

## 3. Inodes

*Sources.* Fields: enough to implement (Ref pp. 73–77). Flags and extended fields: partly (pp. 88–94, 108–114). Timestamps are nanoseconds since 1970 UTC. `private_id` equals the object id for an inode without data. Reserved fields are zero on create and preserved on change. `access_time` moves on read only when earlier than `mod_time` unless `APFS_FEATURE_STRICTATIME` is set (p. 68). Extended-field types above 16 exist on current volumes and are not in the reference [S14].

*Fixtures.* Observed in fixture `plain-ci`, 5,110 inodes:

| Field | Observation |
|---|---|
| `parent_id`, name | Every inode has `INO_EXT_TYPE_NAME` with flag `XF_DO_NOT_COPY`, although Ref p. 111 says it is used only for hard links. For every inode with one link it equals the name in its directory entry, and `parent_id` matches. Entries naming `root` and `private-dir` exist under id 1. |
| `private_id` | Equals the inode id except for the two clones. |
| Timestamps | Nanosecond precision: 5,104 modification times are not multiples of a microsecond. `touch -t` to year 2000 pulled `create_time` back to the same value; year 2040 left it. |
| `internal_flags` | `INODE_NO_RSRC_FORK` on 5,105, including directories, symlinks and the FIFO; `INODE_HAS_RSRC_FORK` on the file with a fork; `INODE_IS_SPARSE` on the sparse file; cloned flags in section 5. Compressed files add `INODE_HAS_UNCOMPRESSED_SIZE` and BSD flag 0x20. |
| Other fixed fields | `bsd_flags` 0, `pad1` 0, `uncompressed_size` 0, `write_generation_counter` 1 on a fresh inode, `default_protection_class` 0 except 4 on the FIFO (unexplained). |
| Data stream field | Present only when the file has data, flag `XF_SYSTEM_FIELD`. An empty file has no stream field, no stream-id record and no extent. |
| Field order | Name then stream on 20 inodes, stream then name on the two cloned ones: order is not fixed. |
| Owner, group, mode | 99:99 on every inode macOS created for the user; the manifests, taken through macOS, show 501:20 for the same files. Root directory 501:20 or 0:0; private directory 0:0, mode 0644. Modes are stored as given, with the type bits matching the entry's type. |

*Owner and group.* On a mount that ignores ownership, XNU returns the mount's configured owner, by default 99, for every file, replaces 99 with the caller's own id for anyone but root, and silently drops owner changes [X1] (APSL, facts only). Files created there are stored as 99 [U1], which is what the fixtures show.

*We conclude.* In russet's default mode, where files appear owned by the mounting user, a new inode should be stored 99:99 and `chown` should succeed without changing the disk, as on macOS. With `--owner=disk` the caller's numeric ids are stored. Unrelated updates never rewrite an existing owner. A new inode needs the name field, `INODE_NO_RSRC_FORK`, zeroed reserved fields and no stream field until data exists. Unconfirmed, for lack of fixtures: document id, Finder info, device and file-system UUID fields.

## 4. Extents

*Sources.* Partly documented: every field has a one-line meaning (Ref pp. 102–107) and nothing describes behaviour. A file extent's length is in bytes and a multiple of the block size; a physical extent's is in blocks, with a kind, an owner and a reference count; `alloced_size` is the space allocated "including any unused space". Preallocation, hole representation, extent splitting and zeroing on truncate are absent. Current volumes can carry an extent flag for allocated-but-unwritten blocks behind incompatible feature 0x80; the reference defines neither [S12][S16]. `F_PREALLOCATE` may allocate more than was asked, and `F_PUNCHHOLE` requires block alignment [A2].

*Fixtures.*

- All 66 data streams in the four images have `alloced_size` equal to the size rounded up to 4,096. No file is over-allocated, so the state behind issue #136 of note 04 is absent here.
- Observed in fixture `plain-ci`, `sparse/8m-hole`: the hole is an explicit file-extent record of 8,372,224 bytes with physical block 0 and no physical-extent record. The sparse-bytes field holds 8,372,224. `alloced_size` is 8,388,608: it counts the hole. The single byte written occupies a 16,384-byte extent, so the hole ends on a 16 KiB boundary, presumably the page size of the Mac that wrote it. Unconfirmed.
- File extents and physical extents do not correspond one to one. One 48-block file extent is covered by three physical records (section 5). One three-block physical record covers a file's data block and its two-block resource fork, which have different stream ids. Adjacent allocations of different inodes are not merged.
- `owning_obj_id` is not always the stream's id as Ref p. 103 has it. It was the inode id in both cases where the two differ and the data went through the file write path (the fork above, written through `..namedfork/rsrc`, and a clone's rewritten range), and the attribute stream's id for an 8 KiB value set with `setxattr`.
- Every physical extent has kind NEW. `total_bytes_read` is 0 everywhere.

*We conclude.* A writer must keep three things true, each backed by a checker message in section 10. A stream's file extents cover offset 0 to `alloced_size` with no overlap, holes included. `alloced_size` equals the sum of their lengths and is never recomputed from the size. Every non-zero block a file extent names is covered by physical-extent records whose reference count equals the number of streams that name it. On truncate the tail of the last kept block must be zeroed, or a later extension exposes old bytes, which `fsck_apfs` does not notice. A preallocated tail left by macOS must be preserved, or trimmed with its extent, reference count and allocation counter together. `fallocate` should begin as punch-hole and zero-range on block boundaries, with other modes refused, until over-allocated fixtures exist. Volumes with incompatible flags beyond the 2020 reference stay read-only.

## 5. Clones and snapshots

*Sources.* The reference gives three flag descriptions and no representation (Ref pp. 90–91, 93): `INODE_WAS_CLONED` means created by cloning, `INODE_WAS_EVER_CLONED` means blocks may be shared, so reference counts must be checked before freeing. `clonefile(2)` promises shared data blocks, separate attributes and private later writes [A2]. An independent description says a clone takes the source's `private_id`, the stream-id count rises, no extent is copied and both flags are set on both files [S16]. Newer volumes may add clone-group records [S18]; none are in the fixtures.

*Fixtures.* Observed in fixture `plain-ci`, `clones/` (192 KiB original, a clone, and a clone with its middle 64 KiB rewritten); `plain-cs` and `gpt` show the same pattern:

| Inode | `private_id` | Cloned flags | Stream-id record | File extents |
|---|---|---|---|---|
| 26 original | 26 | was-cloned, ever-cloned | id 26, `refcnt` 2 | one, 48 blocks at 540 |
| 27 clone | 26 | was-cloned, ever-cloned | shares id 26 | none of its own |
| 28 diverged | 29 | ever-cloned only | id 29, `refcnt` 1 | 16 blocks at 540, 588 and 572 |

The extent-reference tree holds 540+16 with `refcnt` 2, 556+16 with 1 and 572+16 with 2, all owned by 26, and 588+16 with 1 owned by 28. The two inodes that share id 26 carry byte-identical stream fields. The diverged file's `total_bytes_written` is the original's plus 65,536.

*We conclude.* An unmodified clone is a second inode on the same stream id. The physical reference count counts streams, and rises only when a write gives one inode a stream of its own. Breaking sharing takes eight steps: allocate a private id, insert its stream-id record, decrement the old one, copy the file-extent records, split physical records at the edges of the rewritten range, raise the count on the pieces still shared, write the new range to new blocks, and clear was-cloned on the writer while keeping ever-cloned. A write must do this whenever the inode has was-cloned, its stream-id count is above 1, or a physical extent it would overwrite or free has a count above 1.

A plain copy made on Linux must get a private id equal to its own inode id, its own blocks and no cloned flag. It must never point at the source's stream. Issue #133 of note 04 was a stream shared without macOS's markings, which macOS then wrote in place. Our inference is that macOS decides from the inode flag; Unconfirmed. Reflink requests should be refused at first so that `cp` copies data. Unconfirmed: whether was-cloned clears on the last sharer.

Snapshots: the current extent-reference tree moves to the snapshot and a new empty one starts (Ref p. 55); a record of kind UPDATE changes data that is part of a snapshot (p. 87). The reference does not say when a block that a snapshot still references may be freed. There is no snapshot fixture, so a writer must refuse volumes with `apfs_num_snapshots` above 0.

## 6. Extended attributes

*Sources.* Enough to implement the two storage forms (Ref pp. 82–83, 94–95, 97, 106): exactly one of `XATTR_DATA_EMBEDDED` and `XATTR_DATA_STREAM`; embedded values below `XATTR_MAX_EMBEDDED_SIZE`, 3,804; a stream value holds an id and a `j_dstream_t`; the symlink target is `com.apple.fs.symlink` with `XATTR_FILE_SYSTEM_OWNED`. Attributes macOS manages are not covered. `com.apple.FinderInfo` must be 32 bytes, only the resource fork accepts a position, and copy-control flags are encoded in the attribute's name after `#` [A2].

*Fixtures.*

| Attribute | Stored as |
|---|---|
| `user.small`, 1 byte | embedded, flags 0x2 |
| `com.apple.fs.symlink` | embedded, flags 0x6, target plus NUL, up to 1,001 bytes seen |
| `com.apple.ResourceFork`, 5,000 bytes | stream, flags 0x1; inode has `INODE_HAS_RSRC_FORK` |
| `user.big`, 8,192 bytes | stream, flags 0x11; bit 0x10 is not in the reference |
| `com.apple.decmpfs`, 1,194 bytes (`compressed`) | stream, flags 0x1, although small enough to embed |
| `com.apple.provenance`, 11 bytes | embedded, on every inode macOS created |

A stream attribute takes a fresh object id, has file-extent records under that id and no stream-id record. No value between 1,002 and 4,999 bytes exists, so the size at which macOS switches is unobserved.

*We conclude.* Embed values under 3,804 bytes and use a stream otherwise, since the reference is ambiguous about exactly 3,804; reading must accept streams of any size. Store names verbatim, `#` suffix included. Never invent `com.apple.provenance`, `com.apple.quarantine`, `com.apple.metadata:*` or `com.apple.lastuseddate#PS`, and never strip one that exists; carry all attributes through rename. Refuse to set or remove `com.apple.decmpfs`, `com.apple.fs.*` and the resource fork of a compressed file. Enforce 32 bytes for Finder info. Unconfirmed: whether macOS also mirrors Finder info into the inode's extended field, the meaning of bit 0x10, and the attribute that holds access control lists; an inode with `INODE_HAS_SECURITY_EA` should be left alone.

## 7. Hard links

*Sources.* Partly: the records are defined, the procedures are not (Ref pp. 76, 109, 115–116). With `nlink` above 1 the inode's parent id and name are those of the primary link, the sibling with the lowest id. The first extra link also promotes the original name, so it consumes two ids; removing the primary moves the inode's parent and name to the next-lowest sibling [S15].

*Fixtures.* Observed in fixture `plain-ci`: inode 32, `nlink` 2, parent 31, name `file`. Two sibling-link records under 32 (ids 34 and 35, each with parent and name) and two sibling-map records keyed 34 and 35 pointing to 32. Both directory entries carry `DREC_EXT_TYPE_SIBLING_ID` with flag `XF_DO_NOT_COPY`. The ids follow the next directory's inode id, so they were allocated together at link time from `apfs_next_obj_id`. The file counts once in `apfs_num_files`. The second entry's `date_added` is the link time.

*We conclude.* Removing a middle link deletes its entry, sibling link and sibling map and decrements `nlink`. Removing the first also rewrites the inode's parent id and name. Removing the last is a full delete. Names in the inode, the sibling link and the directory entry must be byte-identical; note 04 records a wrong primary name that `fsck_apfs` missed. Unconfirmed: whether macOS removes the remaining sibling records and field when `nlink` returns to 1.

## 8. Directory statistics and counters

*Sources.* Partly (Ref pp. 54–58, 80–81, 89–90). `nchildren` is the number of entries. A statistics record exists for directories with `INODE_MAINTAIN_DIR_STATS`, inherited by subdirectories, and its `gen_count` must rise whenever anything beneath changes. The reference is inconsistent here: it gives the record's value type as `j_drec_val_t` (p. 86). `fsck_apfs` names fields, "descendants" and "physical_size", that the 2020 structure lacks (section 10). Counters have one-line definitions.

*Fixtures.* `nchildren` equals the entry count for all 152 directories in the four images. No statistics record or flag exists. The counters in all four:

| Counter | Observed to equal |
|---|---|
| `apfs_num_files`, `_symlinks`, `_other_fsobjects` | inodes of that type; a hard-linked file once |
| `apfs_num_directories` | directory inodes minus the root and private directory |
| `apfs_next_obj_id` | highest id in the catalog + 1; inode, private, sibling and attribute-stream ids share the space |
| `apfs_fs_alloc_count` | blocks in the extent-reference tree + catalog nodes + extent-reference nodes + object-map nodes + 2 (673, 114, 112, 4,287) |
| `apfs_total_blocks_alloced` | blocks in the extent-reference tree only; `apfs_total_blocks_freed` is 0 |

*We conclude.* The counters follow simple rules a writer can maintain, and `fsck_apfs` warns on each. The "+ 2" is presumably the object-map object and the snapshot-metadata root; Unconfirmed. A writer should refuse to modify anything under a directory that maintains statistics until that record is understood from a real data volume, where the user reports show it is common.

## 9. Names

*Sources.* The hash is documented well enough bar one error (Ref pp. 78–79): the low 10 bits of the key word hold the length including NUL, the upper 22 the low bits of the complemented CRC-32C over the NFD name as UTF-32. `docs/format/names.md` establishes that the NUL is not hashed, that case-insensitive volumes fold between two NFD passes with full folding and no Turkic mappings, and that macOS 27 hashes names on case-sensitive volumes too. Apple wrote in 2018 that the bytes are stored as given, that normalisation and folding follow Unicode 9.0, and that names with code points unassigned in Unicode 9.0 are rejected [A1]. The scratch test in `names.md` shows macOS 27 folding Vithkuqi, added in Unicode 14. So Apple has changed tables since, and the version is unpublished: repository issue #23.

*Fixtures.* Observed in fixtures `plain-ci` and `plain-cs`: `café` is stored once as `63 61 66 C3 A9` and once as `63 61 66 65 CC 81`, with the same hash 0x2868E1 on both volumes. Names of 255 bytes are stored with length 256 in a 268-byte key, the tree's longest. `Case.txt` and `case.txt` hash differently on the case-sensitive volume.

*We conclude.* Store the caller's bytes plus NUL; hash the canonical form. Before inserting, compare the canonical form against every entry with the same hash and return `EEXIST` on a match; distinct names with one hash coexist, ordered by name bytes [S13], which no fixture confirms. A rename stores the spelling passed to it (note 04, issue #135). A writer must refuse names that are not valid UTF-8, contain NUL or `/`, exceed 255 bytes, or contain any code point that is unassigned, or decomposes or folds differently, in any Unicode version from 9.0 to the tables russet ships. Such a name could be hashed by russet in a way macOS cannot find. Unconfirmed: whether macOS accepts names longer than 255 bytes.

## 10. What `fsck_apfs` checks

The reference says nothing. These messages come from user reports and from note 04's issue threads, verbatim apart from forum typography:

| Message | Invariant it reveals | Source |
|---|---|---|
| "error: btn: invalid btn_btree.bt_key_count (expected 2000421, actual 2000470)" | `bt_key_count` is recounted | [F2] |
| "error: (oid 0x26db3) apfs_root: btn: invalid o_xid (0xb960, expected 0xb98b)"; "invalid o_subtype (0xf, expected 0xe)" | node headers match the object map and tree type | [F1] |
| "error: btn: key (2) compare error: 22" | keys are compared | [F3] |
| "error: directory valence check: directory (oid 0x3): nchildren (355) does not match drec count (356)" | `nchildren` equals entries | [F4] |
| "warning: directory valence check: directory (oid 0x7): orphan directory record"; "warning: drec_val object (oid 0x7): invalid flags (0x804)" | entries need an owner and known flags | [F5] |
| "warning: apfs_num_other_fsobjects (60) is not valid (62)"; "warning: apfs_fs_alloc_count is not valid (expected 2155043, actual 2155057)" | superblock counters are recounted | [F2][F6] |
| "error: alloced_size (131072) of dstream (id 3904) does not match calculated size (135168)" | `alloced_size` equals the extents' total | [I136] |
| "error: alloced_size (18878464) of dstream (id 17614440, object-id 17621035) does not match previously found size (18206720)" | inodes sharing a stream id carry equal sizes (our reading) | [F7] |
| "error: found file extent overlap (id 3904) with next extent / end of dstream at logical address 69632+61440" | extents do not overlap or pass the end | [I136] |
| "error: Cross Check : FSroot tree references extent (0xba142d5 + 1) which is not present in the ExtentRef tree"; "error: missing/invalid physical extent (21018 + 15) with refcnt 1" | every file extent has a physical record | [F8][I136] |
| "error: Cross Check : Mismatch between extentref entry reference count (0) and calculated fsroot entry reference count (1) for extent (0x3cdcfd1 + 1)" | reference counts are recomputed | [F5] |
| "error: Cross Check : ExtentRef physical extent (0x313f0e + 1) has kind APFS_KIND_UPDATE but was not referenced previously" | kind UPDATE needs an earlier snapshot reference | [F8] |
| "warning: found orphan dstream id object (id 19472155, refcnt 1)" | stream-id records need an inode | [F9] |
| "warning: missing dir-stats object (id 45026142) referenced by 2 files / directories"; "warning: descendants (2727) of dir-stats object (id 272950) is less than expected (2729)" | statistics are recounted | [F10][F11] |
| "error: doc-id tree record exists for doc-id 181308, but no inode references this doc-id" | a document-id tree exists; not in the reference | [F12] |
| "warning: inode (id 113812826): Resource Fork xattr is missing for compressed file" | compression needs its attributes | [E1] |

Note 04 lists what the checker misses: stale data after truncate, a stream shared without clone markings, and a wrong primary-link name. A clean check is necessary and not sufficient.

## Summary

| Operation or structure | Documented well enough? | Learn from macOS output | How | Risk if wrong |
|---|---|---|---|---|
| Insert into a node | Enough, pp. 122–129 | Whether free-list chains are validated | Write packed nodes; run `fsck_apfs -n -W` | Volume flagged corrupt |
| Split, merge, empty nodes | Struct listing only | Thresholds; empty leaves | Fill, then delete in batches with detaches | Corrupt tree |
| `btree_info_t` | Enough, pp. 126–127 | | | "fsroot tree is invalid" |
| Key order, hashed entries | Partly, p. 71 | Tie-break on equal hash | Find names with one 22-bit hash offline; create them on macOS | Entries macOS cannot find |
| New inode | Enough, pp. 73–77 | Fields unseen here | One-operation diffs | Checker warnings |
| Owner and group | Enough | | | Files unreadable on the Mac |
| Extents, `alloced_size` | Partly, pp. 102–107 | Preallocation, unwritten flag | Append, preallocate, truncate, diff | Corruption; stale data |
| Holes | Struct listing only | Hole granularity | Sparse files from Intel and Apple silicon | Checker errors |
| Clones | Struct listing only | Flag clearing; clone groups | Clone, write, delete, diff | Silent change to another file |
| Snapshots | Partly, pp. 55, 87 | Everything else | Snapshot fixtures, not made yet | Snapshot data destroyed |
| Extended attributes | Enough, pp. 82–83, 94–97 | Bit 0x10, Finder info, ACLs | Set each on macOS, diff | Lost metadata |
| Hard links | Partly, pp. 115–116 | State after links drop to one | Link, unlink, diff | Dangling sibling records |
| Directory statistics | Partly, pp. 80–81 | Current record layout | A real data volume | Checker warnings |
| Volume counters | Partly, pp. 54–58 | The "+ 2" | Count on larger volumes | Checker warnings |
| Name hash | Enough, pp. 78–79 | Unicode version | Probe names per Unicode version | Unreachable files |

## Open format questions

1. Does `fsck_apfs` validate free-list chains, and does it accept an empty non-root leaf?
2. When does macOS merge or rebalance nodes, and does anything depend on it?
3. What decides `owning_obj_id`, given three observed behaviours?
4. How does macOS represent space preallocated past end of file on current volumes, and what do incompatible flags 0x80 and 0x200 require of a writer?
5. Does macOS choose copy-on-write from the inode flag, the stream-id count or the physical count?
6. When may a block referenced by a snapshot be freed, and when is kind UPDATE written?
7. What is xattr flag 0x10?
8. What remains of sibling records when a file returns to one link?
9. What is the layout and update rule of directory-statistics records on macOS 27?
10. Which Unicode version does each macOS release use to normalise and fold, and how do equal-hash names order?
11. What are the two extra blocks in `apfs_fs_alloc_count`, and what is the document-id tree?

go-apfs-v2, an MIT image builder the project may read, was not consulted; it could cross-check questions 1 and 3.

## Sources

All accessed 2026-11-24.

- [R1] Apple, *Apple File System Reference*, revision 2020-06-22. https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
- Repository: `docs/format/names.md`, `research/notes/04-write-support.md`, `fixtures/README.md`, and `fixtures/out/{plain-ci,plain-cs,gpt,compressed}` images, manifests and `fsck_apfs` output.
- [A1] Apple, *Apple File System Guide*, "Frequently Asked Questions", retired document updated 2018-06-04. https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/APFS_Guide/FAQ/FAQ.html
- [A2] macOS 27.2 manual pages read locally: `clonefile(2)`, `fcntl(2)`, `setxattr(2)`, `xattr_name_with_flags(3)`, `fsck_apfs(8)`.
- [X1] Apple, XNU, `bsd/vfs/kpi_vfs.c`, attribute get and set paths (APSL, facts only). https://github.com/apple-oss-distributions/xnu/blob/main/bsd/vfs/kpi_vfs.c
- [U1] G. Miller, "User 99, Unknown", Official Google Mac Blog, 2007-03-14. https://googlemac.blogspot.com/2007/03/user-99-unknown.html
- [S6]–[S18] J. T. Sylve, "APFS Internals", a prose series that states it is current to macOS 27 beta; the number is the part: 6 and 7 B-Trees, 12 Volume Superblock Objects, 13 File System Trees, 14 Inode and Directory Records, 15 Hard Links and Siblings, 16 Data Streams, 18 Clonegroups. Part 24, Snapshot Metadata, was read and is not cited. https://jtsylve.blog/apfs/
- [E1] H. Oakley, "What to do with common APFS warnings and errors", The Eclectic Light Company, 2023-08-31. https://eclecticlight.co/2023/08/31/what-to-do-with-common-apfs-warnings-and-errors/
- [F1] Apple Developer Forums, attachment with `fsck_apfs` output. https://developer.apple.com/forums/content/attachment/28553fa9-f3e1-4563-bfac-b902bad770a9
- Apple Support Communities threads, read through web.archive.org captures because the live site redirected: [F2] 251561211 (macOS 10.14, 2020), [F3] 250020901 (10.14.2, 2018), [F4] 250880123 (10.14, 2019), [F5] 250800173 (2019), [F6] 254438608 (macOS 13, 2022), [F7] 251371483 (2020), [F10] 255192520 (macOS 14.0, 2023). https://discussions.apple.com/thread/251561211, with the other thread numbers in the same place.
- MacRumors Forums threads: [F8] 2251817 (2020), [F9] 2454276 (macOS 10.14), [F12] 2395199 (macOS 13). https://forums.macrumors.com/threads/disk-utility-error-cross-check-failures-during-check.2251817/, https://forums.macrumors.com/threads/consistency-errors-after-installing-mojave.2454276/, https://forums.macrumors.com/threads/disk-utility-errors-first-aid.2395199/
- [F11] Apple Developer Forums thread 739654 (macOS 14, 2023). https://developer.apple.com/forums/thread/739654
- [I136] linux-apfs-rw issue 136, discussion text only; issues 130, 133, 134 and 135 were read the same way and are cited through note 04. https://github.com/linux-apfs/linux-apfs-rw/issues/136
