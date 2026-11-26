# Document ids

macOS gives a file a document id so that apps can find a document again after an editor saves it by writing a new file and renaming it over the old one. The id is a field of the inode, and the volume keeps an index from each id back to its inode. The reference describes the field and the `UF_TRACKED` flag (pp. 58, 110) but not the index, nor what a rename does to either. This page describes both from the census captures of [#186](https://github.com/thatjuan/russet/issues/186), taken under macOS 27.2.1 and 26.6.2 on plain volumes and, for [#195](https://github.com/thatjuan/russet/issues/195), on one-key volumes encrypted when created. The two releases wrote the same records and fields in every capture.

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

A rename that replaces a file moves the id to whichever inode keeps the name. The cases, with source `S` renamed over target `T`:

| Case | Census | Result |
|---|---|---|
| `T` has an id, `S` has none | [docid-rename-over](census/docid-rename-over.md) | `S` takes `T`'s id and `UF_TRACKED`, and its record repoints from `T` to `S`. `T` goes as in an unlink. |
| As above, `T` linked elsewhere too | [docid-rename-linked](census/docid-rename-linked.md) | The same transfer. `T` survives by its other name, without the field or `UF_TRACKED`. |
| As above, `T` held open across the rename | [docid-rename-open](census/docid-rename-open.md) | The same transfer. Once closed, `T` is gone. |
| `S` has an id, `T` has none | [docid-rename-source](census/docid-rename-source.md) | `S` keeps its id. The index does not change. |
| Both have ids | [docid-rename-both](census/docid-rename-both.md) | `S` keeps its id. `T`'s record goes with `T`. |
| `renamex_np` with `RENAME_SWAP`, `T` has an id | [docid-swap](census/docid-swap.md) | The id stays with the name: the inode now at `T`'s name takes it and `UF_TRACKED`, and the other loses both. |
| `NSFileManager replaceItemAtURL` | [docid-replace](census/docid-replace.md) | As a plain rename over `T`. Foundation also copies `T`'s user attributes onto `S` first. |

Unlinking a tracked file's last name removes its record with the inode ([docid-unlink](census/docid-unlink.md)). Every rename over a file in these captures also changed the private directory (inode 3): its times, and `write_generation_counter` up by 2, as in the plain [rename-over](census/rename-over.md) census.

## Not captured

- A directory with an id, renamed or replacing one.
- Ids on both files when the target survives by another link.
- Unlinking one name of a tracked file that has others, or unlinking a tracked file while it is held open.

## How russet uses this

The checker walks the index and checks it against the catalog as described above. The writer never assigns an id. It moves one across a replacing rename, and drops the record when the inode goes. A file unlinked or replaced while open gives up its id when it moves to the private directory, so that only the live file holds it. That order was a choice: the open-target capture saw only the end state. Renames of directories with ids, and a target with an id surviving by another link while the source has its own, are refused with `EOPNOTSUPP` ([#196](https://github.com/thatjuan/russet/issues/196)).
