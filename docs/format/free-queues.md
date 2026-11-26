# When macOS releases free-queue entries

A block freed in transaction F goes on one of the space manager's two free queues under xid F and keeps its bit in the chunk bitmap; it becomes allocatable only when an entry is removed from the queue and the bit cleared, which this page calls a release. This page gives the release rule macOS 27.2.1 (26B131) and macOS 26.6.2 (25G83) follow for each queue, what bounds the queues, and what that means for a writer. It answers question 2 of the container-layer note ([research/notes/write/02-container-layer.md](../../research/notes/write/02-container-layer.md)). Both releases gave the same results, except that only macOS 27 was seen releasing a main-queue entry one transaction after it was queued.

The scripts are in [harness/experiments/free-queues/](../../harness/experiments/free-queues/), their summaries in its `results/` folder, one pair of files per VM and workload.

## Method

Each workload formats a raw image with `newfs_apfs` (one plain volume, container at byte 0), mounts it read-write, runs, and clones the backing file after every commit it asks for. Every step ends with `F_FULLFSYNC`, on the file written or on the volume's root directory after a delete. `analyze.py` reads every clone with `probe spaceman --ranges` and follows each queued block from copy to copy.

| Workload | Image | Steps | Clones |
|---|---|---|---|
| `small-churn` | 40 MiB, 6-block internal pool, main-queue node limit 3 | create a 1 MiB file, then delete it; 200 times | after every step |
| `pool-churn` | 1.2 GiB, 33-block pool, node limit 136 | the same | after every step |
| `slow-churn` | 1.2 GiB | the same, 40 times, sleeping 0.5 s after each step | after every step |
| `full-churn` | 40 MiB | fill to 95% with one file, shrink it by 256 KiB until a 1 MiB file fits, then churn 200 times | after every step |
| `small-create` | 40 MiB | create 2,000 files of 16 bytes | after every 5th |
| `pool-create` | 1.2 GiB | the same | after every 10th |

A step usually makes one commit. Where it made more, the clones skip commits, and a release is then known only to have happened between two xids; the tables give such ages as ranges.

## What never varied

- Every queued block keeps its bitmap bit, in every clone of every run: no block on a queue was ever allocatable.
- `sm_dev[SD_MAIN].sm_free_count` equals the number of clear bits in the chunk bitmaps, always.
- statfs reports the free count plus the blocks on the main queue: a free block in statfs may still be queued.
- Releases are oldest first. An entry is never released in the transaction that queued it.
- The reaper did nothing: `nr_next_reap_id` 1, `nr_completed_id` 0, flags `NR_BHM_FLAG`, no reap list. Deleting a 1 MiB file, or 2,000 creations, gives it no work.

## The internal-pool queue

The pool holds the chunk-info blocks and chunk bitmaps; each commit writes a new pair and queues the pair it replaced. Entries leave this queue only when the commit needs pool blocks and none is free, oldest entry first.

| Pool | Age at release (release xid − queued xid) | Largest `sfq_count` |
|---|---|---|
| 6 blocks (40 MiB) | 2, in every commit where it could be measured | 4 |
| 33 blocks (1.2 GiB) | 15, with and without pauses | 30 |

As a rule a program can test: in the commit with xid X, the pool queue releases its oldest entries, as many as the commit's new chunk-info and bitmap blocks need beyond the pool's free blocks; a released entry's xid is at most X − 2. With six blocks there are three pairs, so the age is always 2; it is the pool's size that sets it, and no rule against F+1 was seen.

## The main queue

Everything else freed goes on the main queue: old copies of tree nodes, object maps and volume superblocks, and the data of deleted files. Three things release it.

1. **Age.** In the commit with xid X, every entry with xid ≤ X − 33 is released. On the 1.2 GiB container, which never came near its other limits, every main-queue block was released exactly 33 transactions after it was queued: 49,419 blocks in `pool-churn`, all of them at age 33. The age is counted in transactions: `slow-churn`, with half-second pauses, released at age 33 too, after 18 s where `pool-churn` took 2 s. The create-only runs agree: every release lay in a range that includes 33, and none was older.
2. **Size.** On 40 MiB, the queue never held more than 546 blocks. Once it held more than about 500, macOS released all of it but the newest transactions: everything up to X − 1 or X − 2 on macOS 27 (once directly after a commit took it from 283 to 546 blocks), up to X − 2 or X − 3 on macOS 26. `small-churn` ran in cycles of about five transactions that end in such a release. The 1.2 GiB container held up to 4,583 blocks without one, so the bound grows with the container; 5% of the container (512 blocks on 40 MiB) fits both, as a guess.
3. **Pressure.** When an allocation cannot be met from free blocks, macOS commits until enough of the queue has been released. In `full-churn`, every 1 MiB create on the nearly full volume took four transactions where the other runs took one, and the 263 blocks freed by the previous delete were back in use within them.

The earliest release seen is F+1, on macOS 27 only: a block freed by transaction F became allocatable in F+1. That is safe once F is durable, since checkpoint F does not reference the block and a crash during F+1 falls back to F. macOS 26 was never seen releasing earlier than F+2.

macOS refuses an allocation that would leave too few free blocks for itself. On the full 40 MiB volume a 1 MiB write failed with `ENOSPC` while statfs showed 576 free blocks and succeeded with 640, so it keeps between 321 and 384 blocks back (1.25 to 1.5 MiB) on this container.

## What bounds the queues

Each queue is a B-tree whose nodes are ephemeral objects: they are listed in the checkpoint map and rewritten in the data ring at every commit. When `pool-create`'s main queue grew to an index node and four leaves, the checkpoint held eight ephemeral objects where it usually holds four. `sfq_tree_node_limit` caps that number of nodes, and with it how much of the data ring the checkpoint can use; the reference ties `nx_ephemeral_info` to it on small containers.

| | 40 MiB | 1.2 GiB |
|---|---|---|
| Pool-queue node limit | 1 | 1 |
| Main-queue node limit | 3 | 136 (the fixture `multi`, also 1.2 GiB, has 139) |
| Most main-queue nodes seen | 1 | 5 |
| Most entries in one leaf | 179 | 167, before the root split |

macOS never came near either limit: its release rules keep the main queue to a few hundred entries, because the old copies it queues in one transaction are blocks it wrote side by side in an earlier one, and an entry is an extent. In the create-only runs a commit added about one entry, of about seven blocks. What macOS does at the node limit was therefore not observed here.

The [large-delete capture](large-delete.md#the-small-volume) did reach it. On a 128 MiB container whose main queue has a node limit of 8, deleting a fragmented file of about 6,300 extents grew the main queue's tree past the limit for several commits, and the tree fell back to the limit or below after the last batch. Over two runs on each release it reached 11 and 14 nodes on macOS 27, and 13 and 11 on macOS 26. `fixtures/out/queue-past-limit-27` and `queue-past-limit-26` keep the checkpoints with 14 and 11 nodes. `fsck_apfs -n -W` passed every one of those checkpoints. The limit is therefore not a bound macOS holds every checkpoint to.

A leaf holds about 144 entries with values (16-byte key, 8-byte value, 4-byte table entry, 4,040 usable bytes) and up to 202 when every entry is one block long and has no value. A tree within its node limit L holds about (L − 1) × 144 entries with a value each.

## How full the main queue's nodes are

macOS fills a queue node before it starts the next. The [large-delete](large-delete.md) and [checkpoint-map](commit.md#checkpoints-with-more-than-one-map-block) captures of #177 record every main-queue node's keys in each checkpoint, in key order (`results/*-queue-nodes.json` of [harness/experiments/checkpoint-map/](../../harness/experiments/checkpoint-map/) and [harness/experiments/large-delete/](../../harness/experiments/large-delete/)):

A leaf has 4,040 bytes for its entries: 28 for an entry with a value (key, value and table entry), 20 for a ghost, so 144 entries with values or 202 ghosts. Taking every leaf but the two oldest and the newest, in every checkpoint with more than ten leaves:

| | Leaves | Bytes used, median | At least 95% full | Under 10% full |
|---|---|---|---|---|
| macOS 26.6.2, the 2 GiB fragmented delete (entries with values, 32 KiB each) | 1,119 | 99% | 73% | 10% |
| macOS 27.2.1, 35,000 one-block deletes (ghosts, with some entries with values) | 6,131 | 93% | 47% | 9% |

The nearly empty leaves hold one or two keys and sit between full ones, which is what splitting off an entry that lands at the end of a full leaf gives; the rest of the shortfall is the oldest entries thinning out as macOS releases the queue from its front. Index nodes fill the same way: an index node of the 4 GiB container held 142 of the 144 children it has room for. A writer that split an append-only queue at its midpoints would leave every leaf about half full.

The writer does the same where its queues grow, at the end of the tree: when an entry added after every other one overflows the last node of its level, the node keeps its entries and a new node starts with the new entry. Elsewhere, and in every other tree, a full node still splits at its midpoint. Before #177 the writer split free-queue nodes at the midpoint too, and a delete that queued 60,700 entries needed 862 nodes, past the 4.5 GiB container's limit of 512; packed, it takes 431.

## How long a writer that never releases the main queue lasts

A create-only commit frees the replaced copies of a catalog leaf, the volume's object-map root and object map, the volume superblock, the container's object-map root and object map, and the extent-reference root: seven blocks. Written side by side, as macOS writes them, they form one entry; scattered, seven.

| | 40 MiB (limit 3) | 1.2 GiB (limit 136) |
|---|---|---|
| Entries before the limit | about 288 | about 19,400 |
| Commits at one entry each | about 288 | about 19,400 |
| Commits at seven entries each | about 41 | about 2,770 |
| Commits if the tree must stay one node (no splitting in the writer) | 140 to 180, or 20 to 25 at seven each | the same |
| Space queued by then, at seven blocks a commit | about 8 MiB, a fifth of the container | about 530 MiB at 19,400 commits |

On 40 MiB the free-space floor stops such a writer first: 288 commits queue 2,016 blocks, and macOS's own reserve is 384.

## What changes in WRITE-DESIGN.md "Allocation"

- Confirmed: a queued block keeps its bit and is never handed out; old copies go on the main queue under the transaction's xid; releases go oldest first; the accounting identity (`sm_free_count` equals the clear bits) holds.
- The pool rule stands as written, with its reason corrected: release the oldest pool entries when the commit needs pool blocks, never one younger than X − 2 in commit X. macOS's F+2 on a six-block pool comes from the pool's size; nothing forbids F+1, and a larger pool reuses later (F+15 with 33 blocks).
- "The writer never releases a main-queue entry" holds a session to a few hundred commits on a small container, and leaves entries far older than any macOS keeps (33 transactions). The bound to refuse at is the node limit, with a leaf taken as 144 entries, and the free-space floor. A writer that splits queue trees must add their nodes to the checkpoint as ephemeral objects.
- A writer may instead release main-queue entries as macOS does. F+2 is the earliest both releases were seen to use, and the safe choice for a writer. One constraint seemed to come from `russet rollback`: a block that the pre-mount checkpoint references, freed during the session, would have to stay queued until the session ends, or rollback would restore a checkpoint whose blocks were reused. The rollback journal removes it, since it saves every block's original bytes before the session first writes it. Entries queued before the mount, blocks both allocated and freed within the session, and, since #168, file data the session retires may be released from F+2 on; the pre-mount checkpoint's metadata stays queued.
- The free-space floor should count macOS's own reserve (about 1.5 MiB on 40 MiB) and treat statfs's free figure as including queued blocks.
- The reaper stays idle under creates and deletes of files, so step C's freeing does not need it.

## What remains open

- What the node limit bounds, since macOS passed it by up to six nodes during a large delete and `fsck_apfs` accepted that.
- The size bound of rule 2 as a formula: two container sizes bound it (between 283 and 546 blocks on 40 MiB, above 4,583 on 1.2 GiB). A churn run on containers of 100 MiB to 1 GiB would fit it.
- Whether macOS accepts a queue that holds entries older than 33 transactions, as a never-releasing writer leaves it, and how fast it releases them: experiment 2 (issue 55) answers that by having macOS mount after our commits.
