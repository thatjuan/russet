# Empty B-tree parents

What macOS 27.2.1 and 26.6.2 do with B-tree nodes that a large delete empties, from two captures on each release made on 2026-11-25 with `harness/experiments/empty-parent/run.sh`. Step C refused a removal that would empty a leaf's parent until this evidence existed ([WRITE-DESIGN.md](../WRITE-DESIGN.md#names-inodes-and-counts), issue #162).

## Method

`harness/guest/empty-parent.sh` makes a fresh 100 MiB raw image, formats it with `newfs_apfs`, and copies the image after each read-write session: a mount, the step, an unmount. `fsck_apfs -n -W` passed every copy on both releases. `probe trees` (`harness/probe`) lists each copy's catalog, extent-reference tree and object map node by node, and `analyze.py` sets the states side by side. Its output is in [results/](../../harness/experiments/empty-parent/results/).

| Image | Session | Catalog on macOS 26.6.2 | Catalog on macOS 27.2.1 |
|---|---|---|---|
| `base` | `c/` with 20,000 empty files, made in name order | 3 levels: the root, 10 index nodes, 1,044 leaves; 40,010 records | 3 levels: 8 index nodes, 1,025 leaves; 40,047 records |
| `index` | the first 10,000 files deleted | 3 levels: 6 index nodes, 499 leaves; 20,010 records | 3 levels: 5 index nodes, 496 leaves; 20,047 records |
| `root` | the other 10,000 deleted | 1 level: the root alone, a leaf; 10 records | the same; 47 records |
| `pair` | on a second image, `k/` with 1,000 files, then `c/` with 20,000 | 3 levels: 9 index nodes, 1,014 leaves; 42,012 records | the same |
| `single` | every file of `c/` deleted | 2 levels: the root over 47 leaves; 2,012 records | the same |

The files are empty, so each holds an inode record and a directory entry and nothing else. Their inodes are numbered in the order they were made, and the inode records sort by number, so deleting files in that order empties whole leaves of inode records. The directory entries sort by name hash and scatter across their own leaves.

On macOS 27 the first image also held 9 files with data that macOS wrote for itself before `base` was copied; they stayed to the end, as 37 more catalog records and 12 extent references. A first run on macOS 27 without them gave macOS 26's shapes and counts exactly, at every step. The object map had 12 nodes in `base` on both releases.

## What macOS does

- A leaf a delete empties goes, with its index entry, its object-map mapping and its block. So does an index node left without children: from `base` to `index` the catalog lost 4 of its 10 index nodes on macOS 26 and 3 of 8 on macOS 27, and from `pair` to `single` all 9 on both. No state kept an object-map mapping for a catalog node that had gone, and in every state the root footer's node and record counts equal the nodes and records found in the tree.
- Every index entry's key is its child's first key, in every state.
- macOS also merges leaves that a delete leaves sparse. From `base` to `index` 545 leaves went on macOS 26 and 529 on macOS 27, and 98 and 72 surviving leaves gained records, which only a merge or a move of records does. Nothing was merged from `pair` to `single`, where the surviving leaves of `k/` were untouched; 46 of the 47 kept their blocks.
- The catalog root takes the place of a lone child. In `single` the root kept its identifier, 0x404 (oid 1028), and went from level 2 to level 1: it now holds the 47 entries of its former child, which is gone, and points at the leaves directly. In `root` it went from level 2 to level 0 and holds the remaining records itself. Each time the volume's root tree identifier stays the same.
- The object map's root keeps a lone child. Its tree is physical, and after both large deletes it had two levels: a root with one entry over a single leaf, holding one mapping after `root` and 48 after `single`. `fsck_apfs` accepted that shape.
- The extent-reference tree never left one level, since the files held no data.

## What russet does

`MutTree::remove` in `crates/russet-write/src/btree/tree.rs` follows the points above that a checker can see, and does not merge.

- A node a removal empties is detached, then each ancestor that detaching leaves empty, up to the root. Each detached node's block is retired and, in the catalog, its object-map mapping removed. The root footer's counts drop by the records and nodes removed.
- Separators are repaired on the path, as for any removal: when a node's first key changes, so does its entry in the parent.
- In the catalog, a root left with one child takes that child's level and entries while they fit in the root, and the child is detached. The root keeps its identifier.
- In the object maps and the extent-reference tree, a root keeps a lone child, as macOS's object map does.
- An emptied root becomes an empty leaf, the shape of an empty tree.
- Sparse leaves stay as they are. macOS and `fsck_apfs` accept them ([acceptance.md](acceptance.md)).
