//! One transaction's allocation over a committed space manager.
//!
//! Placement consumes the allocator to get the bitmap and sealed objects. This module
//! reads the device and stages changes in memory. The commit layer places ephemeral
//! objects, writes the blocks, and makes the new allocation durable.

mod pool;
mod queue;
mod ranges;
mod space;
mod zones;

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use russet_core::Container;
use russet_core::device::AlignedBuf;
use russet_core::ondisk::snapshot::{SFQ_MAIN, SpacemanHead};
use russet_core::ondisk::spaceman::{SFQ_IP, SPACEMAN_TAIL_OFFSET, SpacemanTail};
use russet_core::ondisk::{ObjHeader, parse};

use crate::device::Bitmap;
use pool::Pool;
use queue::{Queue, QueueSource};
use ranges::Runs;
pub use space::SealedBitmap;
pub(crate) use space::{MAX_TESTED_BLOCKS, supported_pool_bitmap, valid_cib_count};
use space::{Main, SpaceLayout, fixed_areas};
use zones::Zones;
pub(crate) use zones::main_zones;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Read(#[from] russet_core::Error),
    #[error(transparent)]
    Tree(#[from] crate::btree::Error),
    #[error("unsupported space manager: {0}")]
    Unsupported(&'static str),
    #[error("invalid allocation: {0}")]
    Corrupt(&'static str),
    #[error("no contiguous run of {blocks} free blocks remains")]
    NoSpace { blocks: u64 },
    #[error("allocation would leave {remaining} free blocks below the floor of {floor}")]
    FreeSpaceFloor { remaining: u64, floor: u64 },
    #[error(
        "main free queue would have {nodes} nodes near its limit of {limit}; mount on macOS to release queued blocks"
    )]
    MainQueueLimit { nodes: u64, limit: u16 },
    #[error("the internal pool has no free block or entry old enough to reuse")]
    PoolExhausted,
    #[error("the pool free queue would have {nodes} nodes above its limit of {limit}")]
    PoolQueueLimit { nodes: u64, limit: u16 },
    #[error("allocation counts {allocated} allocated blocks but accounts for {accounted}")]
    Accounting { allocated: u64, accounted: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub start: u64,
    pub blocks: u64,
}

impl Extent {
    pub fn range(self) -> Option<Range<u64>> {
        (self.blocks != 0).then_some(self.start..self.start.checked_add(self.blocks)?)
    }
}

/// The portions of the allocation identity the transaction changes. Volume
/// superblocks and fixed areas are accounted for by the allocator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocationCounts {
    /// Sum of `apfs_fs_alloc_count` across the container's volumes.
    pub volume_blocks: u64,
    /// The container's object map object and all of its B-tree nodes.
    pub container_omap_blocks: u64,
}

/// A staged block with a physical destination in the internal pool or bitmap ring.
#[derive(Debug)]
pub struct PoolWrite {
    pub block: u64,
    pub bytes: AlignedBuf,
}

/// An object awaiting a data-ring slot and a checkpoint mapping.
#[derive(Debug)]
pub struct Ephemeral {
    pub oid: u64,
    pub type_and_flags: u32,
    pub subtype: u32,
    pub bytes: AlignedBuf,
}

#[derive(Debug)]
pub struct Sealed {
    /// These exact destinations may be opened to the guard for this commit.
    pub pool_writes: Vec<PoolWrite>,
    pub(crate) pool_destinations: Vec<u64>,
    /// The space manager and every live node of both free queues, checksummed.
    pub ephemeral: Vec<Ephemeral>,
    /// Queue nodes detached from the new checkpoint. Their old ring slots stay intact.
    pub retired_queue_nodes: Vec<u64>,
    /// The guard takes this bitmap after the new checkpoint is durable.
    pub bitmap: SealedBitmap,
    /// Clear blocks, excluding all queued blocks.
    pub free_blocks: u64,
    pub next_oid: u64,
}

/// The fewest entries a free-queue leaf holds once a split has made it, the newest leaf
/// aside: half of the 144 its table has room for, less a margin for entries with values,
/// where it split at its midpoint. A queue growing at its end fills each leaf instead.
const QUEUE_LEAF_FLOOR: u64 = 64;
/// `queue_room`'s answer, with the pending retirements (blocks and runs) it was for.
type RoomAnswer = ((u64, u64), Option<u64>);
/// Below this many entries of quick room, `queue_room` counts the exact room instead.
const QUEUE_EXACT_BELOW: u64 = 4096;

/// The free blocks a writable mount keeps in step A: 64 MiB or 2% of the container,
/// whichever is larger. The allocator refuses to go below it, and eligibility refuses a
/// mount that starts below it.
pub fn free_space_floor(container: &Container) -> u64 {
    let reserve = (64 * 1024 * 1024u64).div_ceil(u64::from(container.block_size()));
    reserve.max(container.block_count().div_ceil(50))
}

/// What a session may release from the main queue once it is two transactions old:
/// blocks free or queued at mount, and file data the session's committed transactions
/// retired (#168). Other blocks reachable from the starting checkpoint, its metadata,
/// stay pinned. Rollback stays exact: every write saves a block's original bytes
/// before it first changes (`rollback::Journal`).
#[derive(Clone)]
pub(crate) struct SessionAllocation {
    start_xid: u64,
    reusable: Runs,
    initially_queued: Runs,
}

impl SessionAllocation {
    pub fn eligible(&self, xid: u64, range: &Range<u64>) -> bool {
        if xid <= self.start_xid {
            self.initially_queued.covers(range)
        } else {
            self.reusable.covers(range)
        }
    }

    /// The release policy to install after the transaction commits.
    pub fn with_retired_data(&self, data: &[Extent]) -> Result<Self, Error> {
        let mut next = self.clone();
        for extent in data {
            let range = extent
                .range()
                .ok_or(Error::Corrupt("invalid retired data run"))?;
            // A block may already be eligible from mount or an earlier retirement.
            let known: Vec<_> = next.reusable.intersections(range.clone()).collect();
            let mut start = range.start;
            for seen in known
                .into_iter()
                .chain(std::iter::once(range.end..range.end))
            {
                if start < seen.start {
                    next.reusable.insert(start..seen.start)?;
                }
                start = start.max(seen.end);
            }
        }
        Ok(next)
    }

    /// Queue records are released whole, so separate session allocations and retired
    /// data, `data` the transaction's own, from blocks that belonged to the initial
    /// checkpoint even when they touch.
    fn split_retirements(&self, runs: &Runs, data: &Runs) -> Vec<Range<u64>> {
        let mut pieces = Vec::new();
        for range in runs.iter() {
            let mut eligible: Vec<_> = [&self.reusable, data]
                .into_iter()
                .flat_map(|set| set.intersections(range.clone()))
                .collect();
            eligible.sort_unstable_by_key(|r| r.start);
            let mut cursor = range.start;
            let mut pending = cursor..cursor;
            for run in eligible {
                if run.start > pending.end {
                    if !pending.is_empty() {
                        pieces.push(pending.clone());
                        cursor = pending.end;
                    }
                    pieces.push(cursor..run.start);
                    pending = run;
                } else {
                    pending.end = pending.end.max(run.end);
                }
            }
            if !pending.is_empty() {
                cursor = pending.end;
                pieces.push(pending);
            }
            if cursor < range.end {
                pieces.push(cursor..range.end);
            }
        }
        pieces
    }
}

/// A container-wide allocator owned by the transaction. One mutable owner serializes
/// reservations and frees for all volumes. Dropping it discards its staged changes.
#[derive(Clone)]
pub struct Allocator {
    xid: u64,
    first_oid: u64,
    floor: u64,
    layout: SpaceLayout,
    zones: Zones,
    chunk_geometry: ChunkGeometry,
    sm: AlignedBuf,
    main: Main,
    pool: Pool,
    queue_source: QueueSource,
    main_queue: Queue,
    queued_main: Runs,
    session: Option<Arc<SessionAllocation>>,
    released: Runs,
    fixed: Runs,
    fixed_and_superblocks: u64,
    counts: AllocationCounts,
    taken: Runs,
    retired: Runs,
    /// The file data among `retired`.
    retired_data: Runs,
    free_count: u64,
    pending_checked: bool,
    /// `queue_room`'s last answer, and the pending retirements it was for.
    room: std::cell::Cell<Option<RoomAnswer>>,
}

impl Allocator {
    /// Uses the step A floor, `free_space_floor`.
    pub fn load(container: &Container) -> Result<Self, Error> {
        Self::load_with_floor(container, free_space_floor(container))
    }

    /// Takes the free-space floor in blocks. This also lets small test images exercise
    /// allocation below the production reserve. Load the allocator after taking the
    /// writer's exclusive hold on the container.
    pub fn load_with_floor(container: &Container, floor: u64) -> Result<Self, Error> {
        Self::load_for_session(container, floor, None)
    }

    pub(crate) fn load_for_session(
        container: &Container,
        floor: u64,
        session: Option<Arc<SessionAllocation>>,
    ) -> Result<Self, Error> {
        let nx = container.superblock();
        let xid = nx.next_xid.get();
        let first_oid = nx.next_oid.get();
        if xid <= container.xid() || first_oid == 0 {
            return Err(Error::Corrupt("next checkpoint xid or object identifier"));
        }
        let (addr, sm) = container.space_manager_object()?;
        let head = *parse::<SpacemanHead>(&sm, "space manager", addr)?;
        let tail = *parse::<SpacemanTail>(
            sm.get(SPACEMAN_TAIL_OFFSET..)
                .ok_or(Error::Corrupt("space manager tail"))?,
            "space manager tail",
            addr,
        )?;
        let layout = SpaceLayout::new(container, &sm, &head, &tail)?;
        let zones = Zones::load(&sm, container.block_count())?;
        let (main, live_pool) = Main::load(container, &sm, &head, &layout)?;
        let free_count = main.free.total()?;
        let (fixed, fixed_and_superblocks, counts) = fixed_areas(container, &head)?;
        let queue_source = QueueSource::new(container)?;
        let main_ref = *head
            .free_queues
            .get(SFQ_MAIN)
            .ok_or(Error::Corrupt("main queue"))?;
        let pool_ref = *head
            .free_queues
            .get(SFQ_IP)
            .ok_or(Error::Corrupt("pool queue"))?;
        if pool_ref.tree_oid.get() != 0 && pool_ref.tree_oid == main_ref.tree_oid {
            return Err(Error::Corrupt("the two free queues share a root"));
        }
        let mut main_queue = queue_source.load(main_ref)?;
        let queued_main = main_queue.runs(container.block_count())?;
        for range in fixed.iter() {
            if main.free.overlaps(&range) || queued_main.overlaps(&range) {
                return Err(Error::Corrupt(
                    "a fixed area is clear or queued in the main bitmap",
                ));
            }
        }
        for range in queued_main.iter() {
            if main.free.overlaps(&range) {
                return Err(Error::Corrupt(
                    "a main free-queue block is clear in the bitmap",
                ));
            }
        }
        let ip_queue = queue_source.load(pool_ref)?;
        let pool = Pool::load(container, &sm, &head, &tail, ip_queue, live_pool)?;
        check_accounting(
            container.block_count(),
            free_count,
            main_queue.blocks()?,
            fixed_and_superblocks,
            counts,
        )?;
        let chunk_geometry = ChunkGeometry {
            blocks_per_chunk: u64::from(head.blocks_per_chunk.get()),
            chunks_per_cib: u64::from(head.chunks_per_cib.get()),
        };
        let released = if let Some(session) = &session {
            let mut budget = chunk_geometry.budget(pool.available_at(xid)?)?;
            if let Some(first) = main.free.iter().next() {
                budget.include(first.start..add(first.start, 1)?);
            }
            main_queue.release_session(xid, session, |range| budget.include(range))?
        } else {
            Runs::default()
        };
        Ok(Self {
            xid,
            first_oid,
            floor,
            layout,
            zones,
            chunk_geometry,
            sm,
            main,
            pool,
            queue_source,
            main_queue,
            queued_main,
            session,
            released,
            fixed,
            fixed_and_superblocks,
            counts,
            taken: Runs::default(),
            retired: Runs::default(),
            retired_data: Runs::default(),
            free_count,
            pending_checked: false,
            room: std::cell::Cell::new(None),
        })
    }

    pub(crate) fn session_allocation(&self, start_xid: u64) -> Result<SessionAllocation, Error> {
        let mut reusable = self.main.free.clone();
        for range in self.queued_main.iter() {
            reusable.insert(range)?;
        }
        Ok(SessionAllocation {
            start_xid,
            reusable,
            initially_queued: self.queued_main.clone(),
        })
    }

    /// The next transaction identifier supplied by the committed superblock.
    pub fn xid(&self) -> u64 {
        self.xid
    }

    /// Starting values for the caller's accounting of candidate metadata and data.
    pub fn committed_counts(&self) -> AllocationCounts {
        self.counts
    }

    pub fn committed_bitmap(&self) -> &Bitmap {
        &self.main.committed
    }

    /// The committed bitmap, shared rather than copied.
    pub(crate) fn shared_committed_bitmap(&self) -> Arc<Bitmap> {
        Arc::clone(&self.main.committed)
    }

    #[cfg(test)]
    pub(crate) fn queued_at_mount(&self, block: u64) -> bool {
        self.queued_main.contains(block)
    }

    pub(crate) fn owns_pending(&self, range: &Range<u64>) -> bool {
        self.taken
            .intersections(range.clone())
            .any(|owned| owned == *range)
    }

    pub fn free_blocks(&self) -> u64 {
        self.free_count
    }

    /// Free space as `statfs` reports it, including both committed and staged main
    /// queue entries. Only `free_blocks` can be allocated or counted above the floor.
    pub fn available(&self) -> u64 {
        self.free_count
            .saturating_add(self.main_queue.block_count)
            .saturating_add(self.released.block_count())
            .saturating_add(self.retired.block_count())
    }

    /// Reserves one contiguous run, searching the matching zone before general space.
    /// Try forward from the hint within each search, then wrap to first fit.
    /// A caller that knows the size of a metadata batch can reserve it in one call.
    pub fn alloc(&mut self, blocks: u64, hint: Option<u64>) -> Result<Extent, Error> {
        if blocks == 0 {
            return Err(Error::Corrupt("zero-length allocation"));
        }
        self.check_queue_room()?;
        let remaining = self
            .free_count
            .checked_sub(blocks)
            .ok_or(Error::NoSpace { blocks })?;
        if remaining < self.floor {
            return Err(Error::FreeSpaceFloor {
                remaining,
                floor: self.floor,
            });
        }
        let free = &self.main.free;
        let range = self
            .zones
            .preferred(free, blocks, hint)
            .or_else(|| self.zones.general(free, blocks, hint, false))
            .ok_or(Error::NoSpace { blocks })?;
        self.taken.insert(range.clone())?;
        self.main.free.remove(range.clone())?;
        self.free_count = remaining;
        Ok(Extent {
            start: range.start,
            blocks,
        })
    }

    /// Reserve the new parts of one write together. Space failures leave the
    /// pending allocation unchanged, including when a request spans several holes.
    pub(crate) fn alloc_scattered(
        &mut self,
        needs: &[u64],
        mut hint: Option<u64>,
        headroom: impl FnOnce(usize) -> u64,
    ) -> Result<Vec<Vec<Extent>>, Error> {
        let blocks = needs.iter().copied().try_fold(0u64, add)?;
        self.check_queue_room()?;
        let remaining = self
            .free_count
            .checked_sub(blocks)
            .ok_or(Error::NoSpace { blocks })?;
        if remaining < self.floor {
            return Err(Error::FreeSpaceFloor {
                remaining,
                floor: self.floor,
            });
        }
        let mut free = self.main.free.clone();
        let mut result = Vec::with_capacity(needs.len());
        let mut pieces = 0usize;
        for &need in needs {
            let mut left = need;
            let mut group = Vec::new();
            while left != 0 {
                // If the whole request does not fit its zone, every fragment uses
                // general space, even when a remainder is small enough for a zone.
                let preferred = if left == need {
                    self.zones.preferred(&free, need, hint)
                } else {
                    None
                };
                let range = preferred
                    .or_else(|| self.zones.general(&free, left, hint, true))
                    .ok_or(Error::NoSpace { blocks })?;
                let len = range.end.saturating_sub(range.start);
                group.push(Extent {
                    start: range.start,
                    blocks: len,
                });
                left = left.saturating_sub(len);
                pieces = pieces.saturating_add(1);
                hint = Some(range.end);
                free.remove(range)?;
            }
            result.push(group);
        }
        let floor = self.floor.saturating_add(headroom(pieces));
        if remaining < floor {
            return Err(Error::FreeSpaceFloor { remaining, floor });
        }
        for extent in result.iter().flatten() {
            self.taken.insert(
                extent
                    .range()
                    .ok_or(Error::Corrupt("data reservation range"))?,
            )?;
        }
        self.main.free = free;
        self.free_count = remaining;
        Ok(result)
    }

    /// Queues a run under this transaction's xid. Neighbouring runs freed by the same
    /// transaction coalesce, and their allocation bits stay set.
    pub fn free_later(&mut self, extent: Extent) -> Result<(), Error> {
        let range = self.retirable(extent)?;
        self.retired.insert(range)?;
        self.pending_checked = false;
        Ok(())
    }

    fn retirable(&self, extent: Extent) -> Result<Range<u64>, Error> {
        let range = extent
            .range()
            .filter(|r| r.end <= self.main.committed.len())
            .ok_or(Error::Corrupt("free extent outside the container"))?;
        if self.fixed.overlaps(&range)
            || self.queued_main.overlaps(&range)
            || self.main.free.overlaps(&range)
        {
            return Err(Error::Corrupt(
                "free extent includes a fixed, queued or clear block",
            ));
        }
        Ok(range)
    }

    /// Drops unpublished reservations and queues retired committed data together.
    pub(crate) fn update_file_extents(
        &mut self,
        release: &[Extent],
        retire: &[Extent],
    ) -> Result<(), Error> {
        let retired = if retire.is_empty() {
            None
        } else {
            let mut candidate = self.retired.clone();
            let mut data = self.retired_data.clone();
            for &extent in retire {
                let range = self.retirable(extent)?;
                candidate.insert(range.clone())?;
                data.insert(range)?;
            }
            Some((candidate, data))
        };
        if !release.is_empty() {
            let mut taken = self.taken.clone();
            let mut free = self.main.free.clone();
            let mut count = self.free_count;
            for &extent in release {
                let range = extent
                    .range()
                    .ok_or(Error::Corrupt("empty data reservation to release"))?;
                taken.remove(range.clone())?;
                free.insert(range)?;
                count = add(count, extent.blocks)?;
            }
            self.taken = taken;
            self.main.free = free;
            self.free_count = count;
        }
        if let Some((retired, data)) = retired {
            self.retired = retired;
            self.retired_data = data;
            self.pending_checked = false;
        }
        Ok(())
    }

    /// The main free queue's tree after this transaction's retirements and `extra`
    /// more one-block runs that coalesce with nothing: its node count and its node
    /// limit. A queue is refused one node below its limit (`Queue::check_main_limit`).
    /// It rehearses the append on a copy of the committed queue and changes nothing; the
    /// tests check `AppendEdge`'s counts against it.
    #[cfg(test)]
    pub(crate) fn project_main_queue(&self, extra: u64) -> Result<(u64, u16), Error> {
        let mut candidate = self.main_queue_for_append()?;
        let mut runs = self.retired.clone();
        // Past the container's end and two apart: their keys sort after every real
        // block of this xid, where the real ones go too, and they never merge.
        let base = add(self.main.committed.len(), 1)?;
        for i in 0..extra {
            let start = add(
                base,
                i.checked_mul(2).ok_or(Error::Corrupt("queue projection"))?,
            )?;
            runs.insert(start..add(start, 1)?)?;
        }
        candidate.append_main(
            self.xid,
            &runs,
            &self.queue_source,
            self.session.as_deref().map(|s| (s, &self.retired_data)),
        )?;
        Ok((candidate.nodes(), candidate.reference.tree_node_limit.get()))
    }

    #[cfg(test)]
    fn main_queue_for_append(&self) -> Result<Queue, Error> {
        Ok(self.main_queue.clone())
    }

    /// The main queue's `AppendEdge` after this transaction's retirements, which `seal`
    /// appends after every committed entry since they carry the newest xid; `None` when
    /// the queue has no tree and nothing to append, so no nodes.
    fn pending_edge(&self) -> Result<Option<crate::btree::AppendEdge>, Error> {
        let pieces: Vec<Range<u64>> = match self.session.as_deref() {
            Some(session) => session.split_retirements(&self.retired, &self.retired_data),
            None => self.retired.iter().collect(),
        };
        if pieces.is_empty() && !self.main_queue.has_tree() {
            return Ok(None);
        }
        let mut edge = self.main_queue.append_edge(&self.queue_source)?;
        for range in pieces {
            let blocks = range.end.saturating_sub(range.start);
            edge.push(
                size_of::<russet_core::ondisk::spaceman::FreeQueueKey>(),
                (blocks != 1).then_some(size_of::<u64>()),
            )?;
        }
        Ok(Some(edge))
    }

    /// The exact room `queue_room` answers near the queue's limit: one-block entries
    /// appended past this transaction's, one at a time, until the next would bring the
    /// tree within a node of its limit. It counts nodes on the tree's right edge
    /// (`AppendEdge`), without copying the queue.
    fn exact_queue_room(&self, limit: u64) -> Result<Option<u64>, Error> {
        let (start, mut edge) = match self.pending_edge()? {
            Some(edge) => (edge.nodes(), edge),
            None => (0, self.main_queue.append_edge(&self.queue_source)?),
        };
        if start.saturating_add(1) >= limit {
            return Ok(None);
        }
        // A node holds at most a few hundred entries, so this bounds the count.
        let most = limit.saturating_mul(256);
        let mut room = 0u64;
        while room < most {
            edge.push(
                size_of::<russet_core::ondisk::spaceman::FreeQueueKey>(),
                None,
            )?;
            if edge.nodes().saturating_add(1) >= limit {
                break;
            }
            room = room.saturating_add(1);
        }
        Ok(Some(room))
    }

    /// How many more one-block entries the main free queue takes, beyond this
    /// transaction's retirements, before its bound refuses the commit; `None` when it
    /// takes none. Far from the limit a quick bound answers: every new leaf but the
    /// newest holds at least `QUEUE_LEAF_FLOOR` entries, and new leaves may need a new
    /// root. Near it, `exact_queue_room` counts the exact room on the tree's right
    /// edge. The answer is kept until the pending retirements change.
    pub(crate) fn queue_room(&self) -> Result<Option<u64>, Error> {
        let key = (
            self.retired.block_count(),
            self.retired.iter().count() as u64,
        );
        if let Some((k, room)) = self.room.get()
            && k == key
        {
            return Ok(room);
        }
        let limit = u64::from(self.main_queue.reference.tree_node_limit.get());
        // Nodes allowed: limit - 2, after the committed ones and a new root.
        let spare = limit
            .saturating_sub(2)
            .saturating_sub(self.main_queue.nodes())
            .saturating_sub(1);
        let pending_runs = self.session.as_ref().map_or(key.1, |session| {
            session
                .split_retirements(&self.retired, &self.retired_data)
                .len() as u64
        });
        let quick = spare
            .saturating_mul(QUEUE_LEAF_FLOOR)
            .saturating_sub(pending_runs);
        let room = if quick > QUEUE_EXACT_BELOW {
            Some(quick)
        } else {
            self.exact_queue_room(limit)?
        };
        self.room.set(Some((key, room)));
        Ok(room)
    }

    /// The main free queue's node limit and its nodes after planned releases.
    pub(crate) fn main_queue_shape(&self) -> (u16, u64) {
        (
            self.main_queue.reference.tree_node_limit.get(),
            self.main_queue.nodes(),
        )
    }

    /// The nodes of the main free queue's tree as committed.
    #[cfg(test)]
    pub(crate) fn main_queue_nodes(&self) -> u64 {
        self.main_queue.nodes()
    }

    /// The free blocks this transaction may still take before the floor.
    pub(crate) fn above_floor(&self) -> u64 {
        self.free_count.saturating_sub(self.floor)
    }

    fn check_queue_room(&mut self) -> Result<(), Error> {
        if self.pending_checked {
            return Ok(());
        }
        self.main_queue.check_main_limit()?;
        if !self.retired.is_empty() {
            // The coalesced retirements, counted exactly before admitting another
            // allocation.
            let nodes = self.pending_edge()?.map_or(0, |edge| edge.nodes());
            let limit = self.main_queue.reference.tree_node_limit.get();
            if add(nodes, 1)? >= u64::from(limit) {
                return Err(Error::MainQueueLimit { nodes, limit });
            }
        }
        self.pending_checked = true;
        Ok(())
    }

    /// Produces the candidate allocation. The transaction supplies the counters it
    /// will write and the first object identifier still unused after staging its own
    /// objects. Sealing never writes the device or advances the caller's identifier.
    pub fn seal(mut self, counts: AllocationCounts, mut next_oid: u64) -> Result<Sealed, Error> {
        if next_oid < self.first_oid {
            return Err(Error::Corrupt("next object identifier moved backwards"));
        }
        if self.free_count < self.floor {
            return Err(Error::FreeSpaceFloor {
                remaining: self.free_count,
                floor: self.floor,
            });
        }
        if let Some(session) = &self.session {
            let mut budget = self
                .chunk_geometry
                .budget(self.pool.available_at(self.xid)?)?;
            for range in self.taken.iter() {
                if !budget.include(range) {
                    return Err(Error::PoolExhausted);
                }
            }
            self.main_queue = self.queue_source.load(self.main_queue.reference)?;
            self.released = self
                .main_queue
                .release_session(self.xid, session, |range| budget.include(range))?;
        }
        self.main_queue.append_main(
            self.xid,
            &self.retired,
            &self.queue_source,
            self.session.as_deref().map(|s| (s, &self.retired_data)),
        )?;
        self.main_queue.check_main_limit()?;
        // Keep these blocks unavailable to allocations and the guard until the
        // checkpoint that clears their bits has been published and flushed.
        let free_count = add(self.free_count, self.released.block_count())?;
        check_accounting(
            self.main.committed.len(),
            free_count,
            self.main_queue.blocks()?,
            self.fixed_and_superblocks,
            counts,
        )?;
        let space::SealedMain {
            moved_cibs,
            bitmap,
            mut writes,
            retired,
        } = self.main.seal(
            self.xid,
            free_count,
            &self.taken,
            &self.released,
            &mut self.pool,
        )?;
        self.pool.retire(self.xid, &retired, &self.queue_source)?;
        self.pool.queue.check_pool_limit()?;
        self.pool
            .rotate(self.xid, &mut self.sm, &self.layout, &mut writes)?;
        let mut objects = Vec::new();
        let mut ids = BTreeSet::new();
        let mut retired_queue_nodes = Vec::new();
        for queue in [&mut self.pool.queue, &mut self.main_queue] {
            retired_queue_nodes.extend(queue.removed_nodes());
            for object in queue.encode(self.xid, &mut next_oid, &self.queue_source)? {
                if !ids.insert(object.oid) {
                    return Err(Error::Corrupt("the free queues share a node"));
                }
                objects.push(object);
            }
        }
        self.layout.update_space_manager(
            &mut self.sm,
            self.xid,
            free_count,
            &moved_cibs,
            &self.pool.queue,
            &self.main_queue,
        )?;
        objects.insert(0, ephemeral(self.sm)?);
        Ok(Sealed {
            pool_destinations: writes.iter().map(|write| write.block).collect(),
            pool_writes: writes,
            ephemeral: objects,
            retired_queue_nodes,
            bitmap,
            free_blocks: free_count,
            next_oid,
        })
    }
}

#[derive(Clone, Copy)]
struct ChunkGeometry {
    blocks_per_chunk: u64,
    chunks_per_cib: u64,
}

impl ChunkGeometry {
    fn budget(self, remaining: u64) -> Result<ChunkBudget, Error> {
        if self.blocks_per_chunk == 0 || self.chunks_per_cib == 0 {
            return Err(Error::Corrupt("zero chunk geometry"));
        }
        Ok(ChunkBudget {
            geometry: self,
            chunks: BTreeSet::new(),
            cibs: BTreeSet::new(),
            remaining,
        })
    }
}

/// One pool block for each changed bitmap and one for each changed chunk-info block.
/// Admissions stop at the first eligible whole extent that would exceed that budget.
struct ChunkBudget {
    geometry: ChunkGeometry,
    chunks: BTreeSet<u64>,
    cibs: BTreeSet<u64>,
    remaining: u64,
}

impl ChunkBudget {
    fn include(&mut self, range: Range<u64>) -> bool {
        let start = range
            .start
            .checked_div(self.geometry.blocks_per_chunk)
            .unwrap_or_default();
        let end = range
            .end
            .saturating_sub(1)
            .checked_div(self.geometry.blocks_per_chunk)
            .unwrap_or_default();
        for chunk in start..=end {
            let cib = chunk
                .checked_div(self.geometry.chunks_per_cib)
                .unwrap_or_default();
            let cost = u64::from(self.chunks.insert(chunk))
                .saturating_add(u64::from(self.cibs.insert(cib)));
            let Some(remaining) = self.remaining.checked_sub(cost) else {
                return false;
            };
            self.remaining = remaining;
        }
        true
    }
}

fn check_accounting(
    total: u64,
    free: u64,
    queued: u64,
    fixed: u64,
    counts: AllocationCounts,
) -> Result<(), Error> {
    let allocated = total
        .checked_sub(free)
        .ok_or(Error::Corrupt("free blocks exceed container"))?;
    let accounted = [
        fixed,
        queued,
        counts.volume_blocks,
        counts.container_omap_blocks,
    ]
    .into_iter()
    .try_fold(0u64, add)?;
    if allocated != accounted {
        return Err(Error::Accounting {
            allocated,
            accounted,
        });
    }
    Ok(())
}

fn add(a: u64, b: u64) -> Result<u64, Error> {
    a.checked_add(b)
        .ok_or(Error::Corrupt("allocation count overflow"))
}

fn stamp(bytes: &mut [u8]) -> Result<(), Error> {
    let (head, rest) = bytes
        .split_first_chunk_mut::<8>()
        .ok_or(Error::Corrupt("short object checksum"))?;
    *head = russet_core::checksum::fletcher64(rest).to_le_bytes();
    Ok(())
}

fn ephemeral(mut bytes: AlignedBuf) -> Result<Ephemeral, Error> {
    stamp(&mut bytes)?;
    let header = parse::<ObjHeader>(&bytes, "sealed ephemeral", 0)?;
    Ok(Ephemeral {
        oid: header.oid.get(),
        type_and_flags: header.type_and_flags.get(),
        subtype: header.subtype.get(),
        bytes,
    })
}

#[cfg(test)]
mod tests;
