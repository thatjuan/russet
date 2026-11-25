# Does macOS accept a create-only transaction written by us?

Yes, on macOS 27.2.1 (26B131) and on macOS 26.6.2 (25G83), once three rules this experiment found are kept. A commit built the way [WRITE-DESIGN.md](../WRITE-DESIGN.md) describes passes `fsck_apfs -n -W -l`, mounts, and lets macOS create, change and delete files on top of it. macOS keeps our files and releases every free-queue entry we left. That holds with our split point, with 200 commits that release nothing, with or without our `apfs_modified_by` stamp, and with block 0 left stale. Both releases gave the same results for every variant.

The program and scripts are in [harness/experiments/acceptance/](../../harness/experiments/acceptance/), and the results in its `results/` folder:

- `main-mac.txt` and `.json` hold the passing run on macOS 27.
- `russet-macos27-first-run.txt` holds the first run in the macOS 27 VM, which found the rules below.
- `russet-macos26.txt` and `.json` hold the run on macOS 26, in its VM.

## Method

`accept` is a throwaway program and is not the writer. It reads a copy of `fixtures/out/plain-ci.img` with `russet-core` and builds each commit in memory. It then writes the commit through russet-write's guard over russet-core's `FileDevice::open_rw`: new blocks, flush, superblock, flush, block 0. The guard refuses any write to a block the committed checkpoint allocates, apart from the ring slots and pool blocks the commit is meant to write.

A commit inserts the records into the catalog leaves they belong in and writes each changed node to a free block. It updates the tree info in the root and remaps the nodes in the volume's object map, copying that map's path. It updates the parent directory's child count and times, and the volume's counters, `apfs_modified_by` and the two copies of the xid past the documented fields. It writes a new volume superblock, remaps it in the container's object map (path copied), and queues every replaced block on the main free queue. It takes a new chunk bitmap and chunk-info block from internal-pool blocks freed two or more transactions earlier, and queues the old pair on the pool queue. It advances the pool bitmap ring and rewrites every ephemeral object, the free-queue trees included, into the next data-ring slots. Then it writes the map and the superblock into the next descriptor slots.

| Variant | Commits |
|---|---|
| `base` | One: an empty file `russet-accept` in the root directory. The root directory's leaf was full, so this commit split it. |
| `noblock0` | `base`, leaving block 0 as it was |
| `nostamp` | `base`, leaving `apfs_modified_by` as it was |
| `many` | 200, each one empty file in the root; no main-queue entry is ever released, and the queue reaches 2,112 blocks in 313 entries over 4 of its 6 nodes |
| `split` | One: a directory `split` and 38 empty files in it, which splits the catalog's last leaf |
| `single` | `split`, then a second commit removing all but one of the files whose inodes are in the new last leaf, leaving it one record |
| `empty` | The same, removing all of them, leaving the leaf with no records |
| `emptied` | As `empty`, but the emptied leaf is taken out of the tree: its index entry removed, its mapping removed, its block freed and the tree's node count lowered |
| `events` | `base` on an image that macOS had mounted and written once, so that it has a `.fseventsd` log; `events-control` is the same image without our commit |

Every variant passes `russet check` (#54) before it goes to macOS. `guest.sh` then attaches it and runs `fsck_apfs`. It mounts the volume read-write and lists it, then writes on it from macOS: a 64 KiB file, an append to `russet-accept`, the deletion of `files/size-4097`, and 40 small files each with `F_FULLFSYNC`, so that macOS makes more commits than the 33 after which it releases main-queue entries ([free-queues.md](free-queues.md)). After the unmount it runs `fsck_apfs` again. `analyze.py` then runs `russet check` on the image macOS left, reads it with a read-only `russet mount`, and follows the main-queue entries our commits made.

## Results on macOS 27

On main-mac, as its user and without sudo (`host.sh`), 2026-11-25:

| Variant | `fsck_apfs` before | Mounted, our files listed | `fsck_apfs` after macOS wrote | Our main-queue blocks after |
|---|---|---|---|---|
| `base` | OK | yes | OK | 12 queued, all released |
| `noblock0` | OK | yes | OK | 12, all released |
| `nostamp` | OK | yes | OK | 12, all released |
| `many` | OK | yes | OK | 2,100, all released; the queue is one node again |
| `split` | OK | yes, 38 files in `split` | OK | 13, all released |
| `single` | OK | yes, 20 files | OK | 23, all released |
| `empty` | **corrupt**: `btn: invalid btn_nkeys (0), given btn_flags (0x2)`; `fsroot tree is invalid` | yes, 19 files | OK | 24, all released |
| `emptied` | OK | yes, 19 files | OK | 24, all released |
| `events` | OK | yes | OK | 12, all released |

In every variant, macOS's append reached our file: a read-only `russet mount` of the image macOS left reads `russet-accept` as "written by macOS". `russet check` reports no findings on any image macOS left, `empty` included: macOS mounted the volume with the empty leaf, wrote to it, and left a tree that both checkers accept. macOS's own commits after ours took the main queue from our xids to theirs. In each variant every block we had queued was released within the 43 or so commits macOS made, consistent with the 33-transaction rule.

## Results on macOS 26

In `russet-macos26`, under the harness lock (`run.sh russet-macos26`), 2026-11-25:

| Variant | `fsck_apfs` before | Mounted, our files listed | `fsck_apfs` after macOS wrote | Our main-queue blocks after |
|---|---|---|---|---|
| `base` | OK | yes | OK | 12 queued, all released |
| `noblock0` | OK | yes | OK | 12, all released |
| `nostamp` | OK | yes | OK | 12, all released |
| `many` | OK | yes | OK | 2,100, all released; the queue is one node again |
| `split` | OK | yes, 38 files in `split` | OK | 13, all released |
| `single` | OK | yes, 20 files | OK | 23, all released |
| `empty` | **corrupt**, as on macOS 27 | yes, 19 files | OK | 24, all released |
| `emptied` | OK | yes, 19 files | OK | 24, all released |
| `events` | OK | yes | OK | 12, all released |

The table is the same as macOS 27's, row for row. macOS's append reached `russet-accept` in every variant that has it, `russet check` reports no findings on any image macOS 26 left, and every block we queued was released. On `events`, Spotlight, with indexing turned on for the volume, found both `russet-accept` and the file macOS created. The volume's `.fseventsd` held macOS's two new log files, and fseventsd logged only the same `NO-UUID-UNKNOWN-DEVICE` lines as for `events-control`, with no gap or rescan.

## What `fsck_apfs` rejected, and the rules that follow

The first run, in the macOS 27 VM, found two more defects that `russet check` had passed (issue 103):

1. **An index key must equal its child's first key.** The object map is a physical tree whose leaves are indexed by their first key. When the first mapping of a leaf was replaced by the same object under the new xid, the parent kept the old key, which is lower. `fsck_apfs`: `btn: invalid key order: minkey is less than index 0 (should be equal)`, then `Object map is invalid`. Keys within the bounds the parent sets are not enough. A writer keeps every index entry's key equal to its child's first key, in every tree, after every insert, replacement and removal.
2. **Every new inode needs `INODE_NO_RSRC_FORK` (0x8000) in `internal_flags`.** This covers directories as well as files. `fsck_apfs`: `inode (id N): need to set internal_flags 0x8000`, which `-W` counts as a failure. macOS repairs it on any inode it rewrites, so the warning vanished for files macOS touched and stayed for the rest.
3. **A leaf may not be empty.** A leaf with one record passes (`single`); a leaf with none fails (`empty`). A writer that removes the last record of a leaf takes the leaf out of the tree as `emptied` does: it removes the leaf's index entry, its object-map mapping and its block, and lowers the tree's node count. Removing the parent's last entry was not tried, and a writer should refuse it until it has been.

With these three kept, every variant above except `empty` passes before and after macOS writes.

## The design points this settles

- **Split points**: a byte-midpoint split of a full catalog leaf is accepted, at the root directory's leaf (`base`) and at the last leaf (`split`).
- **The unreleased main queue**: accepted, at 2,112 blocks in a 4-node tree after 200 commits. macOS releases the entries itself on its next mount, by its 33-transaction rule. A writer that grows the queue past one node must write the queue's nodes as ephemeral objects in the checkpoint, as `accept` does.
- **The identity stamp**: `russet (0.1.0)` in `apfs_modified_by[0]`, with the history shifted, is accepted. Leaving the field unchanged is accepted too, so `fsck_apfs` does not require a stamp; the design keeps it for identification.
- **Empty leaves**: not accepted. The design's interim rule, never removing the last record of a leaf, is safe, and so is removing the emptied leaf.
- **Block 0 at unmount**: a commit that leaves block 0 stale passes `fsck_apfs` and mounts (`noblock0`), so the design's choice to rewrite block 0 only at unmount is accepted. Mount takes the newest checkpoint.
- **The event log**: no gap or rescan was logged. The VM run on macOS 27, before the VMs became unusable, mounted `events` without complaint. fseventsd's log showed only `NO-UUID-UNKNOWN-DEVICE` lines, the same as `events-control`, which has no commit of ours. Spotlight, with indexing turned on for the volume, found `russet-accept`. That run's raw output was removed by a later run's cleanup before it was committed; the summary here is from its analysis. The macOS 26 run found the same, and its output is in `results/russet-macos26.txt`. On main-mac the volume got no `.fseventsd` and Spotlight was not tested, since turning indexing on needs root. Finder was not tested: the harness has no GUI session, and an AppleEvent to it only times out.
- Also accepted without comment: our nodes' table-of-contents sizes (Apple's steps of eight entries), empty free lists, the two xid copies in the volume superblock's undocumented tail set to the new xid, `nx_counters[0]` raised by the objects written, ghost entries for one-block free-queue extents, and our choice of pool blocks and data-ring slots.

## Adjustments the writer must make

1. Keep each index key equal to its child's first key in every tree (catalog, object maps, free queues).
2. Set `INODE_NO_RSRC_FORK` on every new inode that has no resource fork, directories included.
3. Never leave an empty leaf: keep the last record, or take the emptied leaf out of the tree, its mapping and block with it.
4. Rewrite the root node of a tree whenever its tree info changes, since record and node counts are checked. Every insert and removal changes them.
5. Have `russet check` enforce rules 1 to 3 (issue 103), since the pre-commit check relies on it and it passed all three.

WRITE-DESIGN.md's step A stands otherwise; these points go to #56 with the rest of the experiments' changes.

## Crash states on spider

`accept <image> base <write-log>` records the `base` transaction on a copy of `plain-ci`, with an `fsync` return marker after the superblock flush and before the block-0 write. The workload creates `russet-accept` with mode `0644`, then syncs it. The fixture's manifest supplies the expected tree and contents. The test reads raw owner and group IDs from the original fixture where macOS displayed the mounting user's IDs for owner or group 99.

| Recorded log | States | Before | After | Failures |
|---|---:|---:|---:|---:|
| Original | 416 | 395 | 21 | 0 |
| Superblock moved before the first flush | 414 | 341 | 22 | 51 |
| Superblock flush removed, `fsync` return kept | 425 | 394 | 25 | 6 |

The first reordered-write failure opened a checkpoint with a corrupt B-tree node checksum. All six failures without the superblock flush opened the old tree after `fsync` had returned, with `russet-accept` missing.

On spider's Ryzen 9 9955HX, the release-mode runner judged 10,400 states from repeated sweeps of the original `plain-ci` log in 31.91 seconds, or 326 states per second. Every state was materialized and checked, including the full file and attribute hashes.

Run both sweeps on spider from the repository root.

```sh
cargo test --release -p russet-accept acceptance_crashes -- --ignored --nocapture
cargo test --release -p russet-accept crash_judging_rate -- --ignored --nocapture
```

## macOS 26, and the harness on the way

The macOS 26 pass waited for VMPal on main-mac, which stopped finishing VM operations. After a forced stop of `russet-macos27` at 02:03 UTC, that VM stayed in "starting", and VMPal then gave up on reverting `russet-macos26` after 10 minutes, twice. Once VMPal was restarted, `russet-macos26` booted, but its VMPal Tools no longer connected. The harness now starts and stops the VMs over SSH, without the Tools (pull request 112), and the pass then ran in the VM.

The macOS 27 pass ran on main-mac itself instead. `host.sh` runs `guest.sh` there as the machine's user, without sudo, in a run folder under `/Volumes/ExtendedStorage/development/russet-harness/` that it deletes at the end. It attaches only its own images, with `-noautofsck`, and detaches them in a trap. diskarbitrationd on main-mac refuses a mount point inside ExtendedStorage (status `0xF8DA000A`), so `guest.sh` falls back to the volume's default place under `/Volumes`. During this experiment, the VM's shutdown hung twice after the `events` step. That step had turned Spotlight indexing on for a mounted image and sent Finder an AppleEvent, so `guest.sh` no longer asks Finder and turns indexing off before unmounting.
