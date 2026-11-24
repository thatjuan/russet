# Write path: the container layer

Apple's reference is enough to implement object headers, identifiers, the checkpoint ring as a reader sees it, and object-map lookups. It covers the container and volume superblocks partly. For the space manager and the reaper it gives struct listings only, and those two decide whether a write corrupts the container. Seven images written by macOS 27.2.1 fill part of the gap: they hold 32 checkpoints, which show how macOS lays out a commit, what it rewrites every time, and how freed blocks wait in the free queues. They show nothing about snapshots, a busy reaper, the draining of the main free queue, or crash states.

Conventions: "Ref p. N" is a page of [R1]. Each section keeps three things apart: what the reference says, what we observed in the fixtures, and what we conclude. "Observed in fixture X" is our own reading of the bytes of `fixtures/out/X.img.gz` [F1]; where no image is named, the observation holds in all seven. "Unconfirmed" marks anything no source or fixture settles. Note 04 [N4] covers the record of existing writers.

## Evidence and its limits

Each image was decompressed and read with throwaway scripts that verify the Fletcher-64 checksum of every object, walk every checkpoint in the descriptor ring, and scan the whole image for checksum-valid blocks grouped by `o_xid`. Little has been overwritten on images this young, so the scan recovers nearly the full write set of each transaction.

The images are 40 MiB to 1.2 GiB, hold 4 to 9 transactions, and come from one build (macOS 27.2.1, 26B131, APFS 3288.41.1). All have 4 KiB blocks, one chunk-info block, no snapshot and no Fusion tier, and all were unmounted cleanly. `apfs_total_blocks_freed` is 0 on all nine volumes. A static image shows what was written, never the order of writes or flushes. Every "always" below means "in these seven images".

## 1. Objects and copy-on-write

The reference: every object starts with a 32-byte header holding a Fletcher-64 checksum, an identifier, the xid of the last transaction that modified it, a type with storage flags, and a subtype (Ref pp. 10–11). The checksum is named but its algorithm is not given (Ref pp. 11, 23). Physical objects are identified by their block address, virtual objects by a number resolved through an object map, ephemeral objects by a number resolved through the checkpoint (Ref pp. 7, 12). Objects on disk "are never modified in place"; unused space in a block must be zero (Ref p. 10). A new physical identifier is the address of a block obtained from the space manager; new virtual and ephemeral identifiers come from `nx_next_oid` and must increase monotonically (Ref p. 12). Identifiers below 1024 are reserved (Ref p. 13).

Observed in the fixtures:

- `nx_next_oid` starts at 1024 and serves ephemeral and virtual objects alike. In every image the space manager is 1024, the reaper 1025, and the two free-queue trees 1027 and 1029. The three volumes of `multi` are 1026, 1030 and 1032, with tree roots 1028, 1031 and 1033, all from the one counter. Identifiers are not reused: `plain-cs` deleted volume 1026 and its replacement became 1031.
- `apfs_next_obj_id` is a separate per-volume counter for file-system records and is 16 on a new volume.
- Copy-on-write stops at the object map for virtual trees. Observed in fixture `multi`: transaction 7 rewrote one leaf of a file-system tree and no other node of that tree. The move was absorbed by the chain above it: the volume object map's root node, the `omap_phys_t` that points at it, the volume superblock, the container object map's root and `omap_phys_t`, and the container superblock.
- Physical trees are copied from the changed node up to the root: every transaction that changed a mapping wrote a new object-map root and a new `omap_phys_t`, so `nx_omap_oid` changed in 24 of 25 consecutive checkpoint pairs.
- An object is copied once per transaction. Observed in fixture `plain-ci`: transaction 3 created 5,024 files and left exactly 318 file-system tree nodes stamped with xid 3, the same 318 the volume object map references. Across all seven images, each of the 190 headered objects still sitting in a main free queue is older than the transaction that queued it.

We conclude: a modified object needs a new block only if its `o_xid` is older than the current transaction; after that it changes in memory until commit. The cost of one changed leaf is the leaf, the object-map path, both superblocks and the whole checkpoint, not every ancestor in the file-system tree. Nothing structural is left to learn here.

## 2. Transaction identifiers

The reference: xids increase monotonically, zero never reaches disk, and a number is never reused (Ref p. 12). `nx_next_xid` is the next one to use (Ref p. 30). An object-map lookup takes the mapping with the largest xid not above the requested one (Ref p. 44), and a snapshot is an xid recorded in the object map's snapshot tree (Ref p. 47).

Observed in the fixtures: in all 32 checkpoints the superblock has `o_xid` N and `nx_next_xid` N+1, and the checkpoint-map block and every ephemeral object carry N. The current xid also goes into `ci_xid` of each chunk whose bitmap changed (`multi`: one chunk at 8, nine untouched at 1), into free-queue keys, and at unmount into `apfs_modified_by[0].last_xid` and `apfs_cloneinfo_xid`. An untouched object keeps its old xid: at checkpoint 8, `multi`'s three volume superblocks carry xids 6, 8 and 7. Transactions are coarse. The whole fill of `plain-ci` is transaction 3, 334 headered objects.

We conclude: a writer takes the xid from the newest valid checkpoint, never from block 0, and stamps it on everything it writes. Objects of older xids stay live until modified. With snapshots, a mapping whose xid is at or below `om_most_recent_snap` is still visible to a snapshot, so the writer must add the new mapping beside it and keep the old block. The reference never states that rule; it follows from the lookup rule. Unconfirmed, because no fixture has a snapshot.

## 3. Checkpoints

The reference: the descriptor area holds checkpoint-map blocks and superblocks, the data area holds the ephemeral objects, and both are ring buffers (Ref pp. 8, 26). Mount takes the superblock with the highest xid that is well formed, reads its map blocks, and falls back to an older checkpoint if any ephemeral object is malformed (Ref pp. 26–27). An interrupted checkpoint "is invalid and therefore is ignored" (Ref p. 8). Block 0 holds a copy that may be stale after an unclean unmount and is used only to find the areas (Ref pp. 8, 26). Map blocks of one checkpoint are contiguous and the last carries `CHECKPOINT_MAP_LAST` (Ref p. 42). An area whose block count has the high bit set is not contiguous, and its base field is then a B-tree of fragments (Ref p. 30). The order of writes at commit is not described.

Observed in the fixtures:

| Image | Descriptor blocks | Data blocks | Checkpoints in ring (xids) | Ephemeral objects per checkpoint | Data blocks used so far |
|---|---|---|---|---|---|
| `plain-ci`, `compressed` | 8 | 232 | 1–4 | 2, then 4 | 14 |
| `gpt` | 8 | 124 | 1–4 | 2, then 4 | 14 |
| `plain-cs` | 8 | 124 | 4–7, ring wrapped | 5 | 31 |
| `enc-new` | 8 | 124 | 5–8, ring wrapped | 5 | 36 |
| `enc-rolled` | 8 | 124 | 6–9, ring wrapped | 4, 4, 5, 5 | 36 |
| `multi` | 20 | 1,340 | 1–8 | 2, then 4 | 30 |

- Every checkpoint is one map block followed at once by its superblock, so `nx_xp_desc_len` is 2 in all 32.
- The map block is typed physical (`0x4000000c`), its `o_oid` is its own block address, and its flags are `CHECKPOINT_MAP_LAST`. Each mapping has `cpm_size` 4096 and `cpm_fs_oid` 0.
- The ephemeral objects are the space manager, the reaper, the root of the internal-pool free queue, the root of the main free queue and, once the reaper has run, one reap list. They occupy consecutive data-area blocks in map order.
- Every checkpoint rewrites all of them. The reaper's body was byte-identical across all but one of the 25 consecutive pairs and was still rewritten with the new xid.
- `index` is the first block of this checkpoint and equals the previous checkpoint's `next`; `next` is `index + len` modulo the area size; the data `len` is the number of mappings. Observed in fixture `plain-cs`: checkpoint 4 sits at descriptor index 6 with `next` 0, and checkpoint 5 overwrote indexes 0–1. The reference's wording for `nx_xp_desc_index`, "the first valid item" (Ref p. 31), reads like the oldest checkpoint in the ring; it is the checkpoint's own start.
- An 8-block descriptor area keeps four checkpoints. No data area has wrapped; superseded ephemeral copies stay intact behind the current ones.
- Block 0 has the newest xid in all seven images and matches the newest checkpoint superblock byte for byte except `o_cksum` and `nx_counters[NX_CNTR_OBJ_CKSUM_SET]`, which is exactly 3 higher. It carries the real `nx_xp_*` values, where the reference suggests zero (Ref p. 31).
- Not every checkpoint in the ring is usable. On the six images with a 6-block internal pool, the oldest of the four checkpoints names a chunk-info block that a later transaction has reused. Observed in fixture `plain-cs`: checkpoint 4's space manager points at block 153, which now holds the chunk-info block of xid 7, and its `sm_free_count` of 10,073 disagrees with that block's 9,946.

We conclude: a checkpoint is complete when its superblock and map blocks verify, each mapped object verifies with the mapped identifier, type and the checkpoint's xid, and the space manager's chunk-info blocks are no newer than the checkpoint. A reader can skip the last test; a writer cannot. The safe order is: new physical and virtual objects, file data, chunk-info and bitmap blocks; then the ephemeral objects and map block; flush; then the superblock; flush; then block 0. A crash before the superblock lands leaves the previous checkpoint newest and intact, provided nothing it references was reused, which is the job of the free queues (section 5). That order is inferred from the mount rules and from block 0's later counter. The order and flush points macOS uses are Unconfirmed. A writer should refuse non-contiguous areas, as the reader does [D1].

To learn: the data-area wrap, checkpoints with more than one map block (a 4 KiB block holds 101 mappings), and whether block 0 lags during a mount. Method: on a 40 MiB image, thirty times over, write a file, call `F_FULLFSYNC` and copy the raw backing file. Five data blocks per checkpoint wrap a 124-block area in 25 commits, and each copy is a crash image.

## 4. Container superblock fields

The reference documents every field's meaning (Ref pp. 27–39) but not which ones a commit touches. It gives three preservation rules: `nx_newest_mounted_version` must not be modified by other implementations (Ref p. 35), `NX_RESERVED_1` must be preserved, and `NX_RESERVED_2` must be cleared when the container is modified (Ref pp. 36–37). An unknown incompatible feature forbids mounting and an unknown read-only-compatible feature forbids writing (Ref p. 29).

Observed in the fixtures, across the 25 consecutive checkpoint pairs:

| Field | When it changed |
|---|---|
| `o_cksum`, `o_xid`, `nx_next_xid`, `nx_xp_desc_next`, `nx_xp_desc_index`, `nx_xp_data_next`, `nx_xp_data_index`, `nx_counters[0]` | Every transaction |
| `nx_omap_oid` | Whenever a volume superblock moved (24 of 25) |
| `nx_next_oid` | When a virtual or ephemeral object was created |
| `nx_xp_data_len` | When the ephemeral set grew: 2 to 4 at the first frees, 4 to 5 when a reap list appeared |
| `nx_fs_oid[]` | Volume created or deleted |
| `nx_flags`, `nx_keylocker` | `NX_CRYPTO_SW` set when the first encrypted volume was added (`multi`, xid 4); the keybag moved to a new block when rewritten (`enc-new`, 170 to 180) |
| `nx_newest_mounted_version` | 0 to 3288041001000000 in transaction 2 |
| Everything else, including `nx_spaceman_oid` (1024), `nx_reaper_oid` (1025), `nx_ephemeral_info`, the area bases and sizes, feature flags, `nx_blocked_out_prange`, the Fusion and EFI jumpstart fields | Never; bytes past offset 1408 are zero |

`nx_counters[0]` rose by about the number of objects written: 31 for the 33 found at xid 6 of `plain-cs`, 11 for 11 at xid 7.

We conclude: update the first three rows as needed and copy every other byte from the superblock being superseded. Refuse to write when `nx_blocked_out_prange` is non-empty (a shrink is in progress, Ref p. 33), when a Fusion field is set, or on any unknown flag. Unconfirmed: whether `fsck_apfs` checks the counters, and whether a foreign writer should leave `nx_newest_mounted_version` alone when macOS would have raised it.

## 5. Space manager

The reference: one sentence of purpose, then struct listings in which every structure has "No overview available." (Ref pp. 159–163). There is no description of chunks, the internal pool, the free queues, allocation zones or `SM_FLAG_VERSIONED`. Three facts sit elsewhere: bitmaps are stored without an object header (Ref p. 20), a free-queue key with no value is an extent one block long (Ref p. 130), and `nx_ephemeral_info` takes a value from `sm_fq[SFQ_MAIN].sfq_tree_node_limit` on containers of 128 MiB or less (Ref p. 34). Published forensic work does not fill the gap: the 2018 ERNW whitepaper lists a partial structure, calls the free-queue trees "History" blocks, and says of the reaper "Its purpose is yet unknown" [E1].

Observed in the fixtures:

| Image | Blocks | Chunks | Internal pool blocks | Free-queue node limits (pool, main) | `sm_free_count` | Blocks in main queue | Blocks in pool queue |
|---|---|---|---|---|---|---|---|
| `plain-ci` | 25,600 | 1 | 6 | 1, 6 | 24,649 | 12 | 4 |
| `compressed` | 25,600 | 1 | 6 | 1, 6 | 21,035 | 12 | 4 |
| `gpt` | 9,756 | 1 | 6 | 1, 3 | 9,474 | 12 | 4 |
| `plain-cs` | 10,240 | 1 | 6 | 1, 3 | 9,946 | 22 | 4 |
| `enc-new` | 10,240 | 1 | 6 | 1, 3 | 9,798 | 26 | 4 |
| `enc-rolled` | 10,240 | 1 | 6 | 1, 3 | 9,742 | 86 | 4 |
| `multi` | 314,624 | 10 | 33 | 1, 139 | 312,687 | 42 | 14 |

Layout, the same on all seven:

- `sm_blocks_per_chunk` is 32,768 (128 MiB), `sm_chunks_per_cib` 126, `sm_cibs_per_cab` 507. One chunk-info block serves all ten chunks of `multi`. By those numbers a second is needed above about 15.75 GiB and an address block above about 7.8 TiB; neither was seen.
- `sm_flags` is `SM_FLAG_VERSIONED`, `sm_version` 1, `sm_struct_size` 2520. All sixteen allocation-zone records are zero, including on `multi`. The tier-2 device counts and queue are zero.
- Four arrays follow the fixed structure at the offsets the header gives: one u64 at `sm_ip_bm_xid_offset` holding the current xid; one u16 at `sm_ip_bitmap_offset` naming the slot in use in the internal-pool bitmap ring; sixteen u16 at `sm_ip_bm_free_next_offset`; and the chunk-info block address at `sm_dev[SD_MAIN].sm_addr_offset`.
- A chunk with no allocation has `ci_bitmap_addr` 0 and no bitmap block (nine of ten chunks in `multi`). `ci_block_count` equals bits set plus `ci_free_count` in every intact chunk.
- The main bitmap marks block 0, both checkpoint areas, the internal-pool bitmap ring and the internal pool itself as allocated.

Behaviour per transaction:

- The chunk-info block and the chunk bitmap live in the internal pool. Each transaction that changed allocation wrote a new pair into two pool blocks and put the old pair on the pool free queue, keyed by the current xid.
- The pool's own bitmap is one headerless block in a ring of 16 (`sm_ip_bm_block_count`). Each transaction took the slot at `sm_ip_bm_free_head` and appended the slot it left to `sm_ip_bm_free_tail`. The u16 array is that list's links, with `0xffff` for the slot in use and for the tail.
- Old copies of every copied object went on the main free queue as (xid, address) keys with a block count as the value, or no value for one block.
- Queued blocks stay marked allocated. All 212 blocks in the seven main queues have their bitmap bit set, and `sm_free_count` equals the number of clear bits, so it excludes them.
- Release is lazy and oldest first. With a 6-block pool, each transaction took the oldest queue entry, freed two or three transactions earlier, and `sfq_oldest_xid` advanced. With `multi`'s 33-block pool nothing was released in eight transactions. No main queue released anything: every one still holds its entries from xid 2.
- Fields that changed between checkpoints: `sm_dev[SD_MAIN].sm_free_count`, the queues' `sfq_count` and `sfq_oldest_xid` (and `sfq_tree_oid` once, when a queue got its tree), `sm_ip_bm_free_head`, `sm_ip_bm_free_tail` and the four arrays. Nothing else.

Accounting holds exactly on all seven images. Allocated bits equal the sum of `apfs_fs_alloc_count`, plus the main-queue blocks, plus the fixed areas, plus one block per volume superblock, two for the container object map, and two keybag blocks where a volume is encrypted (inferred from the remainder, not traced). For `plain-cs`: 294 = 114 + 22 + 155 + 1 + 2. For `multi`: 1,937 = 478 + 42 + 1,410 + 3 + 2 + 2. On all nine volumes `apfs_fs_alloc_count` equals `apfs_total_blocks_alloced` plus the volume's metadata blocks (file-system tree nodes, object map and its nodes, extent-reference and snapshot-metadata nodes). The volume superblock is not charged to the volume. `sm_fs_reserve_block_count`, `apfs_fs_reserve_block_count` and `apfs_fs_quota_block_count` are 0 everywhere. The saved `fsck_apfs` runs include "Checking the space manager free queue trees" and "Verifying allocated space" [F1], so that tool is an oracle for these sums.

We conclude: a block freed in transaction F must go on a free queue with xid F, keep its bitmap bit, and not be handed out again before checkpoint F is durable. The earliest reuse observed is F+2. Whether macOS permits F+1, or applies a stricter test, is Unconfirmed. Volumes share the space manager, so every allocation changes container counts and one volume's count together, and the allocator needs one container-wide lock. Quotas and reserves (Ref p. 54) are set on no fixture, so their bookkeeping is Unconfirmed. A writer that never releases main-queue entries stays correct until space runs out, which is the conservative first design if macOS accepts growing queues. What bounds them is Unconfirmed: `sfq_tree_node_limit` suggests 1 node for the pool queue and 3 to 139 for the main queue.

To learn, with methods:

- When the main queue is released: create and delete a 1 MiB file 200 times on a 40 MiB image, syncing between, and record `sfq_count`, `sfq_oldest_xid` and the bitmap after each step.
- A second chunk-info block and an address block: format sparse raw files of 20 GiB and 8 TiB and write across chunk boundaries.
- Allocation zones and "versioned": fill a 4 GiB image until the zone records stop being zero, then compare their boundaries with where data and metadata land.
- Acceptance: after each of our own commits run `fsck_apfs -n`, have macOS mount, write and unmount, and run it again. macOS reusing our queue entries is the real test.

## 6. Object maps

The reference: lookups, the key and value structures and all flags are documented (Ref pp. 44–50). `OMAP_MANUALLY_MANAGED` must be set on the container's map (Ref p. 49). `OMAP_VAL_DELETED` marks a placeholder for a deleted object and `OMAP_VAL_SAVED` is never used (Ref p. 48). The encryption flags are described in a sentence each (Ref pp. 48–50). Inserting, replacing and removing mappings, and the snapshot tree's role in them, are not described.

Observed in the fixtures: 41 container maps and 26 volume maps survive on the seven images. Every one has `om_tree_type` physical with `om_tree_oid` equal to the root's block address, where the reference calls it a virtual identifier (Ref p. 45). Container maps have `om_flags` 1; volume maps 0. All have `om_snap_count` 0, `om_snapshot_tree_oid` 0, `om_most_recent_snap` 0 and zero pending-revert fields. Mappings are replaced, never accumulated: each volume has one container-map entry, keyed by the xid of its current superblock, and no volume map holds two xids for one identifier. Values are flags 0 and size 4096 on plain volumes and `OMAP_VAL_ENCRYPTED` on encrypted ones. Observed in fixture `enc-rolled`: the six surviving volume maps from xids 2 to 7 all have `om_flags` 0, although `apfs_er_state_oid` was set at xids 6 and 7.

We conclude: without snapshots, moving a virtual object means deleting its (oid, old xid) key, inserting (oid, current xid) with the new address, and queueing the old block. A first writer should require `om_snap_count` 0 and zero pending-revert fields, and refuse any map with `OMAP_ENCRYPTING`, `OMAP_DECRYPTING` or `OMAP_KEYROLLING` set or with `apfs_er_state_oid` non-zero. To learn: the snapshot rule of section 2, and when `OMAP_VAL_DELETED` entries are written and removed. Method: the snapshot fixtures planned in `fixtures/README.md`, read with the same per-checkpoint walk.

## 7. The reaper

The reference: it deletes objects "too large to be deleted in the time between transactions" and keeps state so that deletion can span transactions (Ref p. 26). The structures have no descriptions except `NR_BHM_FLAG` ("must always be set"), `NR_CONTINUE`, and the two object-map reaping states (Ref pp. 164–168).

Observed in the fixtures:

| Images | Reaper state |
|---|---|
| `plain-ci`, `gpt`, `compressed`, `multi` | Never used: `nr_next_reap_id` 1, `nr_completed_id` 0, `nr_head` and `nr_tail` 0, `nr_flags` `NR_BHM_FLAG`, state buffer of 3,984 zero bytes |
| `plain-cs`, `enc-new` | One job done, the deletion of the volume `hdiutil` created (oid 1026): `nr_next_reap_id` 2, `nr_completed_id` 1, a reap list at oid 1030 with `nrl_count` 0 and stale entries for the volume and three of its physical trees |
| `enc-rolled` | One job done at xid 8, when encryption finished: a reap list at oid 1048 with stale entries for a general-purpose bitmap and its tree |

After a job the reaper keeps its reap list as a fifth ephemeral object, and its type, size, xid and entry-flag fields keep the last job's values. In all 32 checkpoints `nr_completed_id + 1` equals `nr_next_reap_id` and `NR_CONTINUE` is clear.

We conclude: volume deletion and the end of encryption rolling create reaper work. Snapshot deletion does too, by the reference's `omap_cleanup_state_t` (Ref p. 166). Whether deleting a large file does is Unconfirmed. A writer that never deletes a volume or snapshot can leave the reaper's contents alone, but must still rewrite the reaper and any reap list in every checkpoint with the new xid. A writer that cannot run the reaper should refuse read-write when `NR_CONTINUE` is set, when `nr_completed_id + 1` differs from `nr_next_reap_id`, or when a reap list has `nrl_count` above 0. To learn: copy the backing file of a 4 GiB image repeatedly while macOS deletes a filled volume and a multi-gigabyte file.

## 8. Volume superblock

The reference documents the fields (Ref pp. 51–60), including how to shift `apfs_modified_by` (Ref p. 57). Two statements are wrong against the fixtures: `nx_fs_oid` entries are said to be B-trees (Ref p. 32) and are volume superblocks of type `OBJECT_TYPE_FS`; `apfs_snap_meta_tree_oid` is called virtual (Ref p. 55) and is a physical block address.

Observed in the fixtures: a volume superblock is a virtual object. A transaction that touched the volume wrote it to a new block, replaced its container-map entry, and queued the old block.

| Transaction | Fields that changed |
|---|---|
| Creation | `apfs_formatted_by` = `newfs_apfs (3288.41.1)` or `storagekitd (3288.41.1)` with the creating xid; `apfs_fs_alloc_count` 5; `apfs_next_obj_id` 16; `apfs_modified_by` empty |
| Ordinary writes | `apfs_fs_alloc_count`, `apfs_total_blocks_alloced`, `apfs_omap_oid`, `apfs_extentref_tree_oid`, `apfs_next_obj_id`, the four object counts, `apfs_last_mod_time`, `apfs_cloneinfo_id_epoch` (0 to 16, once) |
| Unmount | `apfs_unmount_time`, `apfs_cloneinfo_xid` = current xid, `apfs_modified_by[0]` = `apfs_kext (3288.41.1)` with a timestamp and the current xid |

`apfs_modified_by` is written at unmount, not at mount or first write, and every volume ends with exactly one entry. `apfs_root_tree_oid` and `apfs_snap_meta_tree_oid` never changed. Six non-zero fields lie past the documented end of the structure at offset 1056: two 64-bit values equal to the superblock's own xid (offsets 1056 and 1120) and constants 16, 2, 2 and 12 (offsets 1064, 1068, 1104 and 1128). `reserved_type` is `0x40000002`. A 2020 study found undocumented superblock fields the same way on macOS 10.15.2 [E2].

We conclude: copy the whole block, change the documented fields in the table, add our own `apfs_modified_by` entry at unmount, and keep the undocumented tail except for the two xid copies. Whether those two must track the xid is Unconfirmed, and it is the first thing to test against `fsck_apfs`. To learn: the tail fields, by diffing superblocks across operations (rename, clone, snapshot, volume-group creation) until each value moves.

## Summary

| Structure | Documented well enough? | Learn from macOS output | How | Risk if wrong |
|---|---|---|---|---|
| Object header, checksum, identifiers | Enough to implement, except the checksum algorithm (Ref pp. 10–13) | Nothing more; fixtures confirm | Verify our objects with the reader | Object rejected at mount |
| Transaction identifiers | Enough (Ref p. 12) | Snapshot pinning | Snapshot fixtures | Snapshot silently damaged |
| Checkpoint ring | Partly: reading yes, commit order no (Ref pp. 26–31, 40–42) | Data-area wrap, multi-block maps, flush order, block 0 timing | 30 fsynced commits on a 40 MiB image, copying the backing file each time | Container unmountable after a crash |
| Container superblock | Partly (Ref pp. 27–39) | Counters, `nx_newest_mounted_version` policy | Vary one field, run `fsck_apfs` | Mount refused, or a warning |
| Space manager | Struct listing only (Ref pp. 159–163) | Queue release rule, queue limits, zones, "versioned", several chunk-info blocks | Churn tests, sparse 20 GiB and 8 TiB images, macOS writing after us | Double allocation: silent data loss in any volume |
| Object maps | Partly: lookups yes, updates and snapshots no (Ref pp. 44–50) | Mapping retention under snapshots, deleted placeholders | Snapshot fixtures | Snapshot or live tree corrupted |
| Reaper | Struct listing only (Ref pp. 164–168) | Job format, what queues work, resumption | Backing-file copies during large deletions | Leaked space, or interference with a pending deletion |
| Volume superblock | Partly (Ref pp. 51–60); two errors; tail undocumented | Six tail fields | Diff across operations | `fsck_apfs` failure, wrong free space |

## Open format questions

1. In what order does macOS write and flush a checkpoint, and is block 0 written at every commit or only at unmount? Answered for macOS 27 and 26 in [docs/format/commit.md](../../../docs/format/commit.md).
2. When may a free-queue entry be released: once its xid is below the current one, or later? What forces release on the main queue, and what does `sfq_tree_node_limit` bound? Answered for macOS 27 and 26 in [docs/format/free-queues.md](../../../docs/format/free-queues.md), except what macOS does at the node limit.
3. What does `SM_FLAG_VERSIONED` change, and what are `ci_xid` and the internal-pool bitmap's xid used for at mount?
4. When do allocation zones become non-zero, and must a writer honour or update them? Never, in any run of [docs/format/space-manager-scale.md](../../../docs/format/space-manager-scale.md) on macOS 27, up to 8 TiB and a full 4 GiB volume; a writer refuses non-zero zones.
5. How do several chunk-info blocks and an address block change the internal pool, and how is `sm_ip_block_count` sized (6 for one chunk, 33 for ten)? Answered for macOS 27 in [docs/format/space-manager-scale.md](../../../docs/format/space-manager-scale.md): the pool is 3 × (chunks + chunk-info blocks + address blocks).
6. Under snapshots, which mappings and blocks must be kept, and how are `om_most_recent_snap` and the snapshot tree maintained on each write?
7. Which operations add reaper work, and what must a mounting writer do with a non-idle reaper?
8. What are the six fields past offset 1056 of the volume superblock, and does `fsck_apfs` check them?
9. How does a checkpoint with more than 101 ephemeral objects lay out its map blocks, and how does the data area wrap? The wrap is answered for macOS 27 and 26 in [docs/format/commit.md](../../../docs/format/commit.md); no workload produced a second map block.
10. Does `fsck_apfs` verify `nx_counters`, and may a foreign writer raise `nx_newest_mounted_version`?

No MIT-licensed incremental writer exists to answer these: go-apfs-v2 builds whole images, and its README lists distinct transaction ids and incremental checkpoints as planned work [G1].

## Sources

All accessed 2026-11-24.

- [R1] Apple, *Apple File System Reference*, revision 2020-06-22. https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf
- [F1] This repository: `fixtures/README.md`, `fixtures/out/*.img.gz` and `fixtures/out/*.fsck.txt` (images made on macOS 27.2.1, 26B131), read as bytes.
- [N4] This repository: `research/notes/04-write-support.md`.
- [D1] This repository: `DESIGN.md`, "Objects and checkpoints".
- [E1] A. Dewald and J. Plum, "APFS Internals for Forensic Analysis", ERNW Whitepaper 65, 2018-04-16, sections 2.4–2.9. https://static.ernw.de/whitepaper/ERNW_Whitepaper65_APFS-forensics_signed.pdf
- [E2] A. Koolhaas and W. van Steenbergen, "APFS Slack Analysis and Detection of Hidden Data", University of Amsterdam, 2020-02-09, section IV. https://www.os3.nl/_media/2019-2020/courses/rp1/p23_report.pdf
- [G1] go-apfs-v2 `README.md`. https://github.com/deploymenttheory/go-apfs-v2
