# The space manager on large containers

Every fixture is a container under 1.2 GiB with one chunk-info block. This page records how macOS 27.2.1 (26B131) lays out the space manager and the checkpoint rings from 1 GiB to 8 TiB, what a commit rewrites when the chunk-info blocks are several or sit behind address blocks, and what allocation zones held, and it recommends the shapes a read-write mount should accept at first. Formulas are fits to these observations, not rules from Apple. The experiment ran in the macOS 27 VM only, as issue 51 asks.

The scripts are in [harness/experiments/scale/](../../harness/experiments/scale/), the summary in its `results/` folder.

## Method

`guest.py` formats sparse raw files with `newfs_apfs` (one plain volume, container at byte 0) and clones the backing file after each step:

- `format`: 1 GiB, 20 GiB, 200 GiB, 2 TiB and 8 TiB, each with one 5,000-byte file written and the volume unmounted.
- `cibs`: on 20 GiB, a small file; a 16 GiB file allocated with `F_PREALLOCATE`, so that later allocations reach the chunks of the second chunk-info block; a 1 MiB file; the big file deleted; unmount.
- `fill`: on 4 GiB, files of 400 MiB until the volume is full, then every other one deleted, then unmount.
- `end`: on 8 TiB, a preallocation of all but 64 GiB, then a 1 MiB file, then unmount.

`analyze.py` reads every copy with `probe` and runs `russet info` and a read-only `russet mount` on each, checking the files' contents.

## Structures at each size

Block size 4096 throughout. `sm_blocks_per_chunk` is 32,768 (128 MiB), `sm_chunks_per_cib` 126 and `sm_cibs_per_cab` 507 at every size, `sm_flags` is `SM_FLAG_VERSIONED`, and the space manager is one block. Each checkpoint has one map block and four ephemeral objects at every size, including 8 TiB.

| Size | Chunks | Chunk-info blocks | Address blocks | Internal pool | Pool bitmap ring (16 × bitmap width) | Descriptor ring | Data ring | Free-queue node limits (pool, main) |
|---|---|---|---|---|---|---|---|---|
| 40 MiB (fixtures) | 1 | 1 | 0 | 6 | 16 × 1 | 8 | 124 | 1, 3 |
| 1 GiB | 8 | 1 | 0 | 27 | 16 × 1 | 16 | 992 | 1, 116 |
| 1.2 GiB (`multi`) | 10 | 1 | 0 | 33 | 16 × 1 | 20 | 1,340 | 1, 139 |
| 20 GiB | 160 | 2 | 0 | 486 | 16 × 1 | 128 | 12,304 | 1, 512 |
| 200 GiB | 1,600 | 13 | 0 | 4,839 | 16 × 1 | 280 | 27,680 | 5, 512 |
| 2 TiB | 16,384 | 131 | 0 | 49,545 | 16 × 2 | 280 | 27,836 | 44, 512 |
| 8 TiB | 65,536 | 521 | 2 (507 and 14 chunk-info blocks) | 198,177 | 16 × 7 | 288 | 28,360 | 175, 512 |

These fit every size above:

- Chunk-info blocks = ⌈chunks / 126⌉, and address blocks = ⌈chunk-info blocks / 507⌉ when there are any.
- Internal pool = 3 × (chunks + chunk-info blocks + address blocks): three pool blocks for each bitmap, chunk-info block and address block.
- `sm_ip_bm_size_in_blocks` = ⌈internal pool / 32,768⌉, one bit per pool block. The bitmap ring has 16 times that many physical blocks (`sm_ip_bm_block_count`). See the [2 TB capture](#two-block-pool-bitmap-at-2-tb) for the mapping from bitmap blocks to physical slots.
- Address blocks appear when the chunk-info addresses no longer fit in the space-manager block, not at 507 chunk-info blocks. The addresses start at `sm_dev[SD_MAIN].sm_addr_offset` (2,568 on small containers, 2,608 at 2 TiB, 2,816 at 8 TiB, growing with the pool-bitmap arrays before it), so a 4 KiB block has room for about 186 of them. At 8 TiB, 521 do not fit and the block lists the two address blocks instead. The threshold therefore lies between 131 chunk-info blocks (2 TiB, observed without) and about 186, roughly 2 to 2.9 TiB. The container-layer note's "above about 7.8 TiB" was taken from `sm_cibs_per_cab` and is wrong.
- The main queue's node limit grows with the container and stops at 512; the pool queue's stays 1 up to 20 GiB and then grows. No simple formula fitted the two checkpoint rings, which grow quickly to 20 GiB and then barely. A writer never formats, so it reads these sizes from the superblock.

## What a commit rewrites

The main bitmap of a chunk with no allocation is absent (`ci_bitmap_addr` 0); macOS gives a chunk a bitmap block when it first allocates there. A commit writes a new bitmap block for every chunk whose bitmap changed, and a new copy of every chunk-info block that holds such a chunk, each in a fresh internal-pool block. Chunk-info blocks with no changed chunk keep their old block and xid.

On 20 GiB:

| Step | Chunk-info blocks rewritten | Chunks rewritten |
|---|---|---|
| First file | 0 | chunks 2 and 5 of block 0 |
| 16 GiB preallocated | 0 and 1 | 130, across both |
| 1 MiB file | 0 and 1 | chunk 2 of block 0 (metadata) and chunk 7 of block 1 (the data) |
| Big file deleted | 0 only | chunk 2 of block 0: the freed 4,194,304 blocks went to the main queue with their bits set, so no other bitmap changed |
| Unmount, three commits later | 0 only | chunk 2 of block 0. The main queue had been released (4,194,334 blocks down to 16) |

On 8 TiB, every commit also rewrote address block 0, the one that lists a rewritten chunk-info block, and the space manager's address array with it. Address block 1 was never rewritten, since no chunk behind it changed. The 1 MiB file landed in chunk 433 (at 54 GiB) and the metadata in chunk 216 (at 27 GiB). Nothing reached the chunk-info blocks behind address block 1. Preallocating 7.9 TiB failed at once with `ENOSPC`, and at the 16 GiB preallocation's rate (32 s) reaching the end otherwise would take hours, so a write near the end was not made.

## Allocation zones

All sixteen allocation-zone records were zero in every copy of every run: at every size, through a fill of the 4 GiB volume from empty to `ENOSPC` in steps of 400 MiB, after deleting half of it, and after unmount. On that fill, data went to the lowest free blocks and each new file followed the last one; the new metadata of each step (8 to 10 objects) sat in the pool area at the start and directly after the data the step wrote. Experiments on these sizes show nothing that sets the zones; a writer should refuse a container whose zone records are not all zero.

## The reader

`russet info` opened all 27 copies, and a read-only `russet mount` read back every file the guest wrote, with the right contents, on 1 GiB to 8 TiB, including the file behind the second chunk-info block of 20 GiB and the file at 54 GiB of the 8 TiB container. No reader issue was found.

## What a read-write mount should accept at first

Recommended, as the shapes a writer can be tested on before others:

1. One chunk-info block, no address block, a one-block pool bitmap, all zone records zero, no tier-2 device: containers up to 15.75 GiB (126 chunks). The writer rewrites at most one chunk-info block per commit, as on every fixture.
2. Next, once tested: several chunk-info blocks listed directly in the space manager, with a one-block pool bitmap. By the fits above the pool bitmap stays one block while the pool is under 32,768 blocks, about 10,800 chunks or 1.3 TiB, below the address-block threshold. A commit then rewrites each chunk-info block that holds a changed chunk, into a new pool block, and updates its address in the space manager. This covers the stage 1 exit gate's 1 TiB image.
3. Refused until exercised: address blocks (from somewhere between 2 and 2.9 TiB), pool bitmaps of more than one block (above about 1.3 TiB), non-zero allocation zones, and any tier-2 device.

WRITE-DESIGN.md "What a read-write mount accepts" names these shapes in this pull request.

## Fixtures

A compressed specimen of the 20 GiB container is about 93 MB with gzip, because gzip reads the image's holes as zeros, which is more than the few megabytes the fixtures allow. The script regenerates the specimens instead: `harness/locked.sh harness/experiments/scale/run.sh` makes all of them in under half an hour, and the `format 20g` and `cibs` jobs of `guest.py` make the 20 GiB ones.

## Two-block pool bitmap at 2 TB

macOS 27.2.1 (26B131) and 26.6.2 (25G83) formatted the same space-manager layout on sparse images of 488,370,192 blocks of 4,096 bytes, about 1.82 TiB. The images had one plain or one encrypted volume. There were 14,904 chunks, 119 directly listed chunk-info blocks, no address blocks and zero allocation zones. The descriptor and data rings held 280 and 27,820 blocks, and the pool and main free-queue node limits were 40 and 512. The internal pool held 45,069 blocks, so its bitmap needed two blocks. The pool bitmap ring held 32 individual block slots.

For each logical bitmap block, the space manager stores its xid as a `u64` at `sm_ip_bm_xid_offset` and its current physical slot as a `u16` at `sm_ip_bitmap_offset`. These arrays follow bitmap order, with each block covering the next 32,768 pool blocks. The slot number is a block offset from `sm_ip_bm_base`. A bitmap's blocks can occupy nonadjacent slots. The `sm_ip_bm_free_next_offset` array has one `u16` per physical slot. `0xffff` ends the free list and is also stored in the link for each current slot. On these images the xid, slot, free-link and chunk-info address arrays began at bytes 2,520, 2,536, 2,544 and 2,608.

At format, both bitmap blocks had xid 1 and occupied slots 0 and 1, with free head 2 and tail 31. As macOS created and replaced the volume, the first bitmap block advanced through the free list and its old slot went to the free tail. The second bitmap block stayed in slot 1 with xid 1. The old one-block writer guard refused this two-block bitmap geometry. The directly listed chunk-info blocks already fit its existing layout.

russet writes both bitmap blocks on each commit. Each takes a slot from the free head in bitmap order, and its old slot goes to the free tail. The writer records the new slots and xids in the checkpoint's space manager and flushes both bitmap blocks before publishing the checkpoint superblock. A slot comes back to the free head 15 commits after it was left, as with a one-block bitmap in its ring of 16, so the previous checkpoint's bitmap is never overwritten. The guard opens exactly the slots the commit reserved, and the rollback journal saves the whole ring before the session's first write.

The writer refuses containers of more than these 488,370,192 blocks. Up to the first address block a larger container has the same layout, but russet writes only layouts it has checked, so each larger size waits for its own tests.

### Round trips at 1.82 TiB

`harness/large-2tb.sh` ran a round trip of each kind on each release: macOS formatted a blank sparse image of 488,370,192 blocks with one plain or one encrypted volume, russet made 20 commits on it, each a new file of 65,537 bytes and its `fsync`, then macOS checked it with `fsck_apfs -n -W`, mounted it, compared its walk with the expected tree, wrote a file of its own and checked it again. All four passed: `fsck_apfs` found both checkpoints OK, the walks matched, and `russet verify` and `russet check` passed on the image macOS returned.

The 20 commits took 40 slots, so the ring wrapped. On the plain images both bitmap blocks went from slots 2 and 1, at xids 2 and 1, to slots 9 and 10 at xid 22; on the encrypted ones from slots 5 and 1 to 12 and 13 at xid 25. macOS's own commit after them moved block 0 alone, three slots on, and left block 1 where russet had put it, as it does on the images it formats.

### Crash states at 1.82 TiB

`opfuzz crash-map --image` grew the main free queue of macOS 27's blank plain image to 113 nodes, so that each checkpoint's map took two blocks, then judged every crash state of a create and its fsync: 1,452 states over two commits, each writing both pool bitmap blocks. 1,430 read as the state before their commit, 9 as the one after and 13 as either; none failed. A second run with the writer's later copy fixes (below) wrote the same 200-state macOS sample byte for byte. Both releases checked that sample with `fsck_apfs -n -W`, a read-only mount and a walk: each accepted 194 states as the earlier or the later state of their commit and rejected none. The other six are the hazards the writer shares with macOS: three torn checkpoint superblocks and three commits cut before their flush that leave an older map broken, all of which mount as before.

The writer never copies the image: a crash state is an overlay of pages over the sparse file (`crash::Image`).

### What a 2 TB container costs each operation

The committed main bitmap has one bit per block, 61 MB on this container. Every operation copies the open transaction, a prepared transaction kept its own copy, and sealing built the next bitmap from a further copy. An unlink seals its transaction to check that its commit fits, so it paid all three: 300 unlinks of files from before the mount took 7.5 s on spider. The transaction now shares the committed bitmap and builds the next one only when its checkpoint is published, and the same 300 unlinks take 0.28 s. Creates and writes were already fast: 300 of each in 0.13 s.
