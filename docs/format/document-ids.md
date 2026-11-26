# Document ids

macOS gives files and directories document ids. An editor can use a file's id to find it again after saving through a replacing rename. The id is an inode field, and the volume keeps an index from each id back to its inode. The reference describes the field and the `UF_TRACKED` flag (pp. 58, 110). The index and its changes come from captures on macOS 27.2.1 and 26.6.2, using plain and one-key encrypted volumes. [Initial captures](https://github.com/thatjuan/russet/issues/186), [encrypted volumes](https://github.com/thatjuan/russet/issues/195), [directory, linked and open cases](https://github.com/thatjuan/russet/issues/196).

## On the inode

`chflags UF_TRACKED` on a file without an id ([docid-set](census/docid-set.md)) does three things:

- It sets `UF_TRACKED` (0x40) in the inode's `bsd_flags`.
- It adds an `INO_EXT_TYPE_DOCUMENT_ID` field (type 3) with flags 0x22, which holds the id as a little-endian `u32`. The field sorts before the name field.
- It takes the id from the volume superblock's `next_doc_id` and adds one to that counter.

A fresh volume's `next_doc_id` is 3, so its first id is 3 and the second is 4 ([docid-two](census/docid-two.md)).

## The index

The volume superblock's `doc_id_tree_oid`, at offset 1072, past the end of the structure the reference gives, holds the virtual object id of the index's root. It is 0 until the first id is assigned. [docid-set](census/docid-set.md) shows that first assignment creating the tree, with one more block in `alloc_count` and a new mapping in the volume's object map. The index stays when its last entry goes: after [docid-unlink](census/docid-unlink.md) the root is an empty leaf, still mapped.

The index is a B-tree of fixed-size records, mapped through the volume's object map like the catalog:

| Part | Value |
|---|---|
| Node object type | 0x2 (B-tree root), virtual |
| Node subtype | 0x22 |
| `btn_flags` of the root leaf | 0x7: root, leaf, fixed-size records |
| `btree_info` flags | 0x40, the reference's `BTREE_KV_NONALIGNED`; not physical |
| Node size | 4096 |
| Key | 4 bytes: the document id, little-endian `u32` |
| Value | 8 bytes: the inode's object id, little-endian `u64` |
| Table of contents of the root leaf | 1008 bytes, 252 entries |

Keys sort as unsigned numbers. A 4096-byte root leaf has 4000 bytes after its header and footer, room for 250 records of 4 + 8 bytes with a 4-byte table entry each. macOS gives it a table of 252 entries, 250 rounded up to a multiple of four. The object maps' tables follow the same rule (111 rounded to 112, 142 to 144), as does a free queue's before it grows.

A removed record goes to the node's free lists, as in other fixed-size trees: after [docid-unlink](census/docid-unlink.md) the key free list holds 4 bytes and the value free list 8.

On an encrypted volume the index is encrypted as the catalog is ([enc-docid-set](census/enc-docid-set.md)). Each node is ciphertext on disk, decrypted with the volume key and a tweak from its block address, and its object-map value carries `OMAP_VAL_ENCRYPTED` (0x4). Its records, and what each operation does to them, are the same as on a plain volume.

Each inode with a document-id field has exactly one record, its id mapped to it, and no record names an inode without that id. Every id in the index is below `next_doc_id`.

## The superblock tail

The fields between 1056 and 1080, all past the reference's structure, are:

| Offset | Size | Value |
|---|---|---|
| 1056 | 8 | A copy of the superblock's xid, rewritten with every superblock whether or not the index changed (see also the [container-layer note](../../research/notes/write/02-container-layer.md)) |
| 1064 | 4 | 16 on every volume seen |
| 1068 | 4 | 2 on every volume seen |
| 1072 | 8 | `doc_id_tree_oid` |

## What each operation does

A replacing rename can move a document id to the inode that takes over the name. The same rules apply to files and directories. In the table, source `S` is renamed over target `T`.

| Case | Census | Result |
|---|---|---|
| `T` has an id, `S` has none | [docid-rename-over](census/docid-rename-over.md) | `S` takes `T`'s id and `UF_TRACKED`, and its record repoints from `T` to `S`. `T` goes as in an unlink. |
| As above, `T` linked elsewhere too | [docid-rename-linked](census/docid-rename-linked.md) | The same transfer. `T` survives by its other name, without the field or `UF_TRACKED`. |
| As above, `T` held open across the rename | [docid-rename-open](census/docid-rename-open.md) | The same transfer. Once closed, `T` is gone. |
| `S` has an id, `T` has none | [docid-rename-source](census/docid-rename-source.md) | `S` keeps its id. The index does not change. |
| Both have ids | [docid-rename-both](census/docid-rename-both.md) | `S` keeps its id. `T`'s record goes with `T`. |
| Both have ids and `T` has another hard link | [docid-rename-both-linked](census/docid-rename-both-linked.md) | Both inodes keep their ids and `UF_TRACKED`. The index stays unchanged. |
| Tracked directory moves to an unused name | [docid-rename-dir-within](census/docid-rename-dir-within.md) | The directory keeps its id and `UF_TRACKED`. The index stays unchanged. |
| Tracked `S` replaces an untracked directory | [docid-rename-dir](census/docid-rename-dir.md) | `S` keeps its id and `UF_TRACKED`. The index stays unchanged. |
| Untracked `S` replaces a tracked directory | [docid-rename-dir-over](census/docid-rename-dir-over.md) | `S` takes `T`'s id and `UF_TRACKED`. The index record repoints to `S`. |
| Both directories are tracked | [docid-rename-dir-both](census/docid-rename-dir-both.md) | `S` keeps its id and `UF_TRACKED`. `T`'s record goes with `T`. |
| `renamex_np` with `RENAME_SWAP`, `T` has an id | [docid-swap](census/docid-swap.md) | The id stays with the name: the inode now at `T`'s name takes it and `UF_TRACKED`, and the other loses both. |
| `NSFileManager replaceItemAtURL` | [docid-replace](census/docid-replace.md) | As a plain rename over `T`. Foundation also copies `T`'s user attributes onto `S` first. |

Unlinking one name of a tracked file leaves its id, `UF_TRACKED` and index record in place while another name exists. Unlinking its last name removes the index record. If the file is still open, it loses both its id and `UF_TRACKED` when it moves to inode 3, the private directory. The descriptor can still read its data until the last close removes the inode. [Linked unlink](census/docid-unlink-linked.md), [open unlink](census/docid-unlink-open.md), [closed unlink](census/docid-unlink.md).

Replacing a directory or a last-link file also changes the private directory's modification and change times and advances its `write_generation_counter` by two. [Tracked directory replacement](census/docid-rename-dir-over.md), [rename-over](census/rename-over.md).

## How russet uses this

The checker walks the index and checks it against the catalog as described above. The writer preserves, transfers and removes ids under the rules in the table, on plain and one-key encrypted volumes. Only macOS assigns ids. The writer clears a replaced open file's id when it moves to the private directory, just as in the open-unlink capture. The open-replacement capture recorded the state after the last close. [Remaining rename and unlink cases](https://github.com/thatjuan/russet/issues/196).
