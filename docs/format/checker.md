# The invariant checker

`russet_core::check::full` walks all metadata of a container and reports every broken invariant of the table in section 4 of [research/notes/write/06-verification-risk.md](../../research/notes/write/06-verification-risk.md). `russet check <device>` prints its report and exits 1 on any finding. This page lists what each invariant checks, records that the checker finds nothing on what macOS wrote, and compares its findings on damaged images with `fsck_apfs -n` on macOS 27.2.1 (26B131) and 26.6.2 (25G83).

## The invariants

| # | Name | What is checked |
|---|---|---|
| 1 | objects | Every object reached (B-tree nodes, object maps, superblocks, space manager, chunk-info and address blocks) has a valid checksum, an xid from 1 to the checkpoint's, the right type and storage, the right subtype, and its own identifier. |
| 2 | allocation | The blocks referenced (fixed areas, object maps and their nodes, volume superblocks, keybags, every mapped object, every tree node, every physical extent) are allocated in the chunk bitmaps, each referenced once. Every allocated block is referenced or on the main free queue. Every file extent lies in physical extents, and each block of a physical extent is used by as many streams as its reference count says. |
| 3 | counts | The space manager's block, chunk and chunk-info block counts match the container. Each chunk's free count matches its bitmap, and the space manager's free count is their sum. The internal pool's bitmap marks exactly the chunk-info, address and bitmap blocks in use and the pool queue's entries. Each volume's `apfs_fs_alloc_count` equals the blocks charged to it: its object map and nodes, its mapped objects, its tree nodes and its physical extents. |
| 4 | mappings | Every virtual identifier reached has one live mapping, to a block carrying that identifier. Encrypted volumes map encrypted objects and plain ones none. Every mapping is reached. |
| 5 | trees | Keys increase within each node. Each node's first key equals its parent's key for it, and its last is below the parent's next key. No node below the root is empty. Levels decrease by one, and the tree info's record and node counts match the walk. |
| 6 | names | Each directory entry names an inode of its type, in a directory. The stored hash matches the name under the volume's rules, and no two names in a directory are equal under them. Child counts and link counts match the entries. Each inode's parent and name field match an entry that names it. Sibling ids, links and maps agree with the entries. |
| 7 | streams | A data stream's extents do not overlap and add up to its allocated size, which is at least its size. The one exception is the stream of an inode with no links that only its private entry names: macOS deletes a large file over several commits, removing extents from the end and leaving the size as it was ([large-delete.md](large-delete.md)). Extents and attributes belong to an inode. A stream-id record exists for every file data stream with extents (an attribute's stream has none, per the census), and counts the inodes sharing it. Attribute flags are one of stream or embedded, among the bits macOS sets. An inode without a resource fork has `INODE_NO_RSRC_FORK` (0x8000). `next_obj_id` is above every identifier in use. The volume's file, directory, symlink and other-object counts match the catalog. |
| 8 | queues | Free-queue entries add up to the queue's count, start at its oldest xid, are not newer than the checkpoint, and do not overlap. A queue whose tree has more nodes than its node limit is a note, not a finding, since macOS writes such queues ([large-delete.md](large-delete.md#the-small-volume)); the delta check still holds the writer's candidate to the limit. Main-queue blocks are allocated and referenced by nothing; pool-queue blocks lie in the pool and are set in its bitmap. |
| 9 | crypto | On an encrypted volume, every extent with data has flag 0x01 and a non-zero `crypto_id`, and no hole has the flag ([encrypted-extents.md](encrypted-extents.md)). On a plain volume, no extent has either. |

A volume without its key is checked as far as its plaintext structures go: superblock, object map, extent-reference tree and allocation. The report notes that its catalog was not checked. The checker also notes, and does not check:
- allocation-zone records that are not zero, which macOS left zero everywhere ([space-manager-scale.md](space-manager-scale.md));
- a volume's encryption-rolling state, integrity metadata, file-extent tree or extended snapshot metadata.

A volume with snapshots is walked, but allocation is not reconciled, since the checker does not yet read what snapshots keep.

## Rules the fixtures settled

Four rules came from what macOS wrote, not from the reference:

- **Physical-extent reference counts.** A physical extent is a run of blocks with one reference count, and every block in it is used by that many streams. A clone's shared run counts 2. A run of count 1 can hold the blocks of two small files written side by side, so the count is per block, not per file extent. One file extent can also span several physical extents.
- **Root and private directory.** They are named by entries "root" and "private-dir" in pseudo-directory 1.
- **Directory counts.** The volume's directory count leaves out both of them.
- **Address blocks.** A chunk-info address block has type 0x06. Chunk bitmaps are 0x08 and are read without a header.

Three more came from what `fsck_apfs` rejected in the acceptance experiment ([acceptance.md](acceptance.md)), on hand-built commits that the checker had passed (issue 103):

- **Index keys.** An index entry's key equals its child's first key. Keys within the parent's bounds are not enough: `fsck_apfs` says "minkey is less than index 0 (should be equal)".
- **Empty nodes.** Only a root may hold no entries. A leaf below it with none is "invalid btn_nkeys (0)".
- **`INODE_NO_RSRC_FORK`.** Every inode without a `com.apple.ResourceFork` attribute has internal flag 0x8000, directories included; `fsck_apfs` asks to set it, and `-W` makes that a failure.

Under these rules the checker still finds nothing on the fixtures (every volume, the encrypted ones unlocked), on the acceptance images and on three census images still on spider. The other images in the table below were checked before the rules were added and are no longer kept.

## What macOS wrote: no findings

| Images | Count | Findings |
|---|---|---|
| The seven fixtures, every volume of `multi`, encrypted ones unlocked | 9 volumes | none |
| Experiment 1 (#48), commit order: a copy after each of thirty commits, plain and traced, macOS 27 and 26 | 136 | none |
| Experiment 5 (#51), scale: 1 GiB to 8 TiB, two chunk-info blocks at 20 GiB, two address blocks and 521 chunk-info blocks at 8 TiB, a 4 GiB fill to `ENOSPC` | 27 | none |
| The census (#58): each operation's before and after state, macOS 27 and 26 | 84 | none |
| The benchmark images on spider, 600,242 files, plain and unlocked encrypted | 2 | none |
| Experiment 2 (#55), acceptance: each variant's image as macOS left it, after macOS mounted and wrote on it, macOS 27 | 10 | none |

A full check of the 600,242-file benchmark image took 1.45 s from a cold page cache and 0.86 s warm on spider's NVMe, in 410 MB, plain or encrypted (release build, 2026-11-24).

## Damaged images against `fsck_apfs`

`harness/damage.sh` makes a damaged copy of `plain-cs` for each fault of `harness/damage` (`damage list`). Each fault changes one thing and repairs every checksum it disturbs. It runs `russet check` on each copy on spider, and `fsck_apfs -n -W -l` through `harness/guest/fsck-image.sh` in both VMs. The two releases reported the same errors for every image; macOS 26 also prints that the container was last mounted by a newer APFS.

| Fault | Built for | `russet check` | `fsck_apfs` (27 and 26) |
|---|---|---|---|
| none (`clean`) | | no findings | OK |
| `future-xid`: a catalog leaf's xid 5 past the checkpoint's | 1 | 1: node xid 12 outside 1..=7 | invalid `o_xid`; fsroot tree invalid |
| `leaked-block`: a free block marked allocated, free counts lowered to match | 2 | 2: allocated but referenced by nothing | overallocation detected; fails |
| `doubly-referenced`: a file extent moved onto another file's block | 2 | 2: two physical extents whose counts do not match their users | extentref and fsroot reference counts differ; `apfs_fs_alloc_count` invalid; orphan physical extent |
| `wrong-count`: a chunk's free count one too high | 3 | 3: the chunk's count against its bitmap, and the space manager's against the chunks | `ci_free_count` invalid; spaceman free count differs from the sum |
| `dangling-mapping`: a catalog node mapped to another node | 4 | 4: node carries another identifier; then the walk's losses (2, 5, 6, 7) | invalid `o_oid`; fsroot tree invalid |
| `swapped-keys`: two catalog records swapped in their leaf | 5 | 5: keys out of order | invalid key order; orphan attribute |
| `wrong-hash`: a directory entry's lowest hash bit flipped | 6 | 6: stored hash differs from the name's | invalid hash of name |
| `wrong-child-count`: a directory's child count one too high | 6 | 6: counts 4 children, holds 3 | directory valence check fails |
| `wrong-allocated-size`: a file's allocated size one block too large | 7 | 7: allocated size differs from its extents | `alloced_size` does not match |
| `queued-clear-bit`: a main-queue block marked free, free counts raised to match | 8 | 8: on the main free queue but free in the bitmap | **OK** |
| `crypto-flag`: the encryption flag on a plain volume's extent | 9 | 9: plaintext extent with the crypto flag | crypto flag set on unencrypted volume |
| `index-key-below`: a catalog index entry's key lowered below its child's first key, still above the previous child's keys | 5 | 5: first key differs from its parent's key | invalid key order: minkey is less than index 0 (should be equal); fsroot tree invalid |
| `no-rsrc-fork-flag`: `INODE_NO_RSRC_FORK` cleared on `files/size-1` | 7 | 7: no resource fork and no `INODE_NO_RSRC_FORK` | need to set internal_flags 0x8000; fails under `-W` |
| `empty-leaf`: the catalog's last leaf emptied | 5 | 5: a node below the root with no entries; then the lost records (5, 6, 7) | invalid btn_nkeys (0); key count differs; fsroot tree invalid |

Each fault is flagged with the invariant it was built for, as `harness/damage`'s test also checks. `fsck_apfs` agrees on thirteen of the fourteen. The last three faults were checked with `fsck_apfs` on macOS 27 on main-mac, while VMPal could not start the VMs, and on macOS 26 in its VM once it could. Both releases reported the same errors for them. On `queued-clear-bit`, `fsck_apfs` reports the container OK on both releases: it does not check that a block on the main free queue is still marked allocated. A writer that cleared such a bit would hand the block out while checkpoint F still references it. So `fsck_apfs` passing is not enough evidence for the writer's freeing, and the checker's invariant 8 is needed.

Two further differences:
- On `doubly-referenced`, `fsck_apfs` also reports the volume's allocation count, which it recounts from file extents. The checker charges physical extents to the volume, and reports the same damage as reference counts instead.
- On `swapped-keys`, macOS 27 calls the volume's issues minor and repairable, and macOS 26 calls them corruption.
