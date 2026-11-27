use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use russet_core::Container;
use russet_core::btree::Node;
use russet_core::crypto::keybag::Keybag;
use russet_core::device::AlignedBuf;
use russet_core::ondisk::keybag::{TAG_VOLUME_UNLOCK_RECORDS, TYPE_CONTAINER_KEYBAG};
use russet_core::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK};
use russet_core::ondisk::snapshot::{SFQ_MAIN, SpacemanHead};
use russet_core::ondisk::spaceman::{
    CI_COUNT_MASK, ChunkInfo, ChunkInfoBlock, SFQ_IP, SpacemanTail, TYPE_CHUNK_INFO_BLOCK,
    ZONES_LEN, ZONES_OFFSET,
};
use russet_core::ondisk::superblock::XP_NONCONTIGUOUS;
use russet_core::ondisk::volume::FS_UNENCRYPTED;
use russet_core::ondisk::{OmapPhys, Prange, parse};
use zerocopy::{FromBytes, IntoBytes};

use crate::device::Bitmap;

use super::pool::Pool;
use super::queue::{OBJ_EPHEMERAL, Queue};
use super::ranges::{Runs, count_set, get_bit, set_bit};
use super::{AllocationCounts, Error, PoolWrite, add, stamp};

pub(crate) fn valid_cib_count(head: &SpacemanHead) -> bool {
    let [main, _] = &head.devices;
    let per_cib = u64::from(head.chunks_per_cib.get());
    per_cib != 0
        && main.cib_count.get() != 0
        && u64::from(main.cib_count.get()) == main.chunk_count.get().div_ceil(per_cib)
}

/// The largest container the writer has been tested on: the 2 TB one of #205, whose
/// space manager macOS 27 and 26 lay out with a two-block pool bitmap. Larger
/// containers share that layout up to the first address block, between 2 and 2.9 TiB,
/// but stay refused until a container of their size has been through the same tests.
pub(crate) const MAX_TESTED_BLOCKS: u64 = 488_370_192;

pub(crate) fn supported_pool_bitmap(head: &SpacemanHead) -> bool {
    matches!(head.ip_bm_size_in_blocks.get(), 1 | 2)
}

#[derive(Clone)]
pub(super) struct SpaceLayout {
    pub bitmap_xid: usize,
    pub slot: usize,
    pub links: usize,
    pub cib: usize,
}

impl SpaceLayout {
    pub fn new(
        container: &Container,
        bytes: &[u8],
        head: &SpacemanHead,
        tail: &SpacemanTail,
    ) -> Result<Self, Error> {
        let nx = container.superblock();
        let [main, tier2] = &head.devices;
        let zones_end = ZONES_OFFSET.saturating_add(ZONES_LEN);
        if bytes.len() != container.block_size() as usize
            || head.flags.get() != 1
            || tail.version.get() != 1
            || main.cab_count.get() != 0
            || container.block_count() > MAX_TESTED_BLOCKS
            || !supported_pool_bitmap(head)
            || tier2.block_count.get() != 0
            || tier2.chunk_count.get() != 0
            || tier2.cib_count.get() != 0
            || tier2.cab_count.get() != 0
            || tier2.free_count.get() != 0
            || head
                .free_queues
                .last()
                .is_some_and(|q| q.as_bytes().iter().any(|&b| b != 0))
            || (nx.xp_desc_blocks.get() | nx.xp_data_blocks.get()) & XP_NONCONTIGUOUS != 0
            || nx.blocked_out.block_count.get() != 0
            || nx.efi_jumpstart.get() != 0
        {
            return Err(Error::Unsupported(
                "expected a tested container size, directly listed chunk-info blocks, a one- or two-block pool bitmap, and no secondary device",
            ));
        }
        if !valid_cib_count(head) {
            return Err(Error::Corrupt("chunk-info block count"));
        }
        let oid = head.header.oid.get();
        if oid != nx.spaceman_oid.get()
            || head.header.xid.get() != container.xid()
            || head.header.type_and_flags.get() & OBJ_STORAGE_MASK != OBJ_EPHEMERAL
            || head.block_size.get() != container.block_size()
        {
            return Err(Error::Corrupt(
                "space manager header disagrees with the checkpoint",
            ));
        }
        let layout = Self {
            bitmap_xid: tail.ip_bm_xid_offset.get() as usize,
            slot: tail.ip_bitmap_offset.get() as usize,
            links: tail.ip_bm_free_next_offset.get() as usize,
            cib: main.addr_offset.get() as usize,
        };
        let links_bytes = (head.ip_bm_block_count.get() as usize)
            .checked_mul(2)
            .ok_or(Error::Corrupt("pool ring links length"))?;
        let cib_bytes = (main.cib_count.get() as usize)
            .checked_mul(size_of::<u64>())
            .ok_or(Error::Corrupt("chunk-info address array length"))?;
        let prefix = tail.struct_size.get() as usize;
        if prefix < zones_end {
            return Err(Error::Corrupt("space manager structure size"));
        }
        let bitmap_blocks = head.ip_bm_size_in_blocks.get() as usize;
        let mut arrays = [
            (
                layout.bitmap_xid,
                bitmap_blocks.saturating_mul(size_of::<u64>()),
            ),
            (layout.slot, bitmap_blocks.saturating_mul(size_of::<u16>())),
            (layout.links, links_bytes),
            (layout.cib, cib_bytes),
        ];
        arrays.sort_unstable();
        let mut end = prefix;
        for (start, len) in arrays {
            if start < end {
                return Err(Error::Corrupt("overlapping space manager fields"));
            }
            end = start
                .checked_add(len)
                .filter(|&n| n <= bytes.len())
                .ok_or(Error::Corrupt("space manager array outside the object"))?;
        }
        Ok(layout)
    }

    fn cib_offset(&self, index: usize) -> Result<usize, Error> {
        index
            .checked_mul(size_of::<u64>())
            .and_then(|offset| self.cib.checked_add(offset))
            .ok_or(Error::Corrupt("chunk-info address offset"))
    }

    pub fn update_space_manager(
        &self,
        bytes: &mut [u8],
        xid: u64,
        free: u64,
        moved_cibs: &[(usize, u64)],
        pool: &Queue,
        main: &Queue,
    ) -> Result<(), Error> {
        let (head, _) = SpacemanHead::mut_from_prefix(bytes)
            .map_err(|_| Error::Corrupt("space manager head"))?;
        let [main_dev, _] = &mut head.devices;
        head.header.xid = xid.into();
        main_dev.free_count = free.into();
        for (i, queue) in [(SFQ_IP, pool), (SFQ_MAIN, main)] {
            let fq = head
                .free_queues
                .get_mut(i)
                .ok_or(Error::Corrupt("space manager free queue"))?;
            fq.tree_oid = queue.reference.tree_oid;
            fq.count = queue.blocks()?.into();
            fq.oldest_xid = queue.oldest().into();
        }
        for &(index, address) in moved_cibs {
            put(bytes, self.cib_offset(index)?, &address.to_le_bytes())?;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Chunk {
    bitmap: Option<AlignedBuf>,
    start: u64,
    blocks: u64,
}

impl Chunk {
    fn load(
        container: &Container,
        info: &ChunkInfo,
        start: u64,
        blocks: u64,
        pool: &Range<u64>,
        live_pool: &mut BTreeSet<u64>,
    ) -> Result<Self, Error> {
        if info.addr.get() != start
            || u64::from(info.block_count.get() & CI_COUNT_MASK) != blocks
            || info.xid.get() > container.xid()
        {
            return Err(Error::Corrupt("chunk range or xid"));
        }
        let address = info.bitmap_addr.get();
        let (bitmap, used) = if address == 0 {
            (None, 0)
        } else {
            if !pool.contains(&address) || !live_pool.insert(address) {
                return Err(Error::Corrupt("chunk bitmap outside the pool or shared"));
            }
            let bitmap = container.blocks().read(
                address,
                container.block_size() as usize,
                "chunk bitmap",
            )?;
            let used = count_set(&bitmap, blocks)?;
            (Some(bitmap), used)
        };
        if blocks.checked_sub(used) != Some(u64::from(info.free_count.get() & CI_COUNT_MASK)) {
            return Err(Error::Corrupt("chunk free count disagrees with its bitmap"));
        }
        Ok(Self {
            bitmap,
            start,
            blocks,
        })
    }

    fn collect_free(&self, free: &mut Runs, committed: &mut Bitmap) -> Result<(), Error> {
        let end = add(self.start, self.blocks)?;
        let Some(bitmap) = &self.bitmap else {
            return free.insert(self.start..end);
        };
        let mut free_start = None;
        for block in self.start..end {
            if get_bit(bitmap, block.saturating_sub(self.start)) {
                committed.set(block);
                if let Some(begin) = free_start.take() {
                    free.insert(begin..block)?;
                }
            } else {
                free_start.get_or_insert(block);
            }
        }
        if let Some(begin) = free_start {
            free.insert(begin..end)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Cib {
    address: u64,
    bytes: AlignedBuf,
    chunks: Vec<Chunk>,
}

#[derive(Clone)]
pub(super) struct Main {
    pub free: Runs,
    /// Shared by the copies of an open transaction, which change it only when sealed:
    /// at 2 TB it is 61 MB, and every operation copies the transaction.
    pub committed: Arc<Bitmap>,
    cibs: Vec<Cib>,
}

pub(super) struct SealedMain {
    pub moved_cibs: Vec<(usize, u64)>,
    pub bitmap: SealedBitmap,
    pub writes: Vec<PoolWrite>,
    pub retired: Runs,
}

impl Main {
    pub fn load(
        container: &Container,
        sm: &[u8],
        head: &SpacemanHead,
        layout: &SpaceLayout,
    ) -> Result<(Self, BTreeSet<u64>), Error> {
        let [main, _] = &head.devices;
        let blocks = container.block_count();
        let per_chunk = u64::from(head.blocks_per_chunk.get());
        let per_cib = u64::from(head.chunks_per_cib.get());
        let cib_capacity = (container.block_size() as usize)
            .saturating_sub(size_of::<ChunkInfoBlock>())
            .checked_div(size_of::<ChunkInfo>())
            .unwrap_or_default();
        let chunk_count = main.chunk_count.get();
        if blocks == 0
            || per_chunk == 0
            || per_chunk > u64::from(container.block_size()).saturating_mul(8)
            || per_cib > cib_capacity as u64
            || main.block_count.get() != blocks
            || chunk_count != blocks.div_ceil(per_chunk)
        {
            return Err(Error::Corrupt("main-device or chunk geometry"));
        }
        let pool = head.ip_base.get()..add(head.ip_base.get(), head.ip_block_count.get())?;
        if pool.end > blocks {
            return Err(Error::Corrupt("internal pool outside the container"));
        }

        let cib_count = main.cib_count.get() as usize;
        let mut live_pool = BTreeSet::new();
        let mut cibs = Vec::with_capacity(cib_count);
        let mut free = Runs::default();
        let mut committed = Bitmap::new(blocks);
        let mut start = 0;
        let mut remaining = chunk_count;
        for index in 0..cib_count {
            let address = u64::from_le_bytes(field(sm, layout.cib_offset(index)?)?);
            if !pool.contains(&address) || !live_pool.insert(address) {
                return Err(Error::Corrupt(
                    "chunk-info block outside the pool or shared",
                ));
            }
            let bytes = container
                .blocks()
                .read_object(address, "chunk-info block")?;
            let (header, entries) = ChunkInfoBlock::ref_from_prefix(&bytes)
                .map_err(|_| Error::Corrupt("chunk-info block header"))?;
            let count = u64::from(header.chunk_info_count.get());
            if header.header.kind() != TYPE_CHUNK_INFO_BLOCK
                || header.header.type_and_flags.get() & OBJ_STORAGE_MASK != OBJ_PHYSICAL
                || header.header.oid.get() != address
                || header.header.xid.get() == 0
                || header.header.xid.get() > container.xid()
                || header.index.get() as usize != index
                || count != remaining.min(per_cib)
            {
                return Err(Error::Corrupt("chunk-info block identity or count"));
            }
            let (infos, _) = <[ChunkInfo]>::ref_from_prefix_with_elems(entries, count as usize)
                .map_err(|_| Error::Corrupt("chunk-info block entries"))?;
            let mut chunks = Vec::with_capacity(infos.len());
            for info in infos {
                let len = per_chunk.min(blocks.saturating_sub(start));
                let chunk = Chunk::load(container, info, start, len, &pool, &mut live_pool)?;
                chunk.collect_free(&mut free, &mut committed)?;
                chunks.push(chunk);
                start = add(start, len)?;
            }
            remaining = remaining.saturating_sub(count);
            cibs.push(Cib {
                address,
                bytes,
                chunks,
            });
        }
        if start != blocks || free.total()? != main.free_count.get() {
            return Err(Error::Corrupt(
                "main free count disagrees with the chunk bitmaps",
            ));
        }
        Ok((
            Self {
                free,
                committed: Arc::new(committed),
                cibs,
            },
            live_pool,
        ))
    }

    pub fn seal(
        self,
        xid: u64,
        expected: u64,
        taken: &Runs,
        released: &Runs,
        pool: &mut Pool,
    ) -> Result<SealedMain, Error> {
        let Self {
            mut free,
            committed,
            cibs,
        } = self;
        for range in released.iter() {
            free.insert(range)?;
        }
        let mut retired = Runs::default();
        let mut writes = Vec::new();
        let mut moved_cibs = Vec::new();
        let mut total = 0;
        for (
            index,
            Cib {
                address,
                mut bytes,
                chunks,
            },
        ) in cibs.into_iter().enumerate()
        {
            let size = bytes.len();
            let (header, entries) = ChunkInfoBlock::mut_from_prefix(&mut bytes)
                .map_err(|_| Error::Corrupt("chunk-info block header"))?;
            let (infos, _) = <[ChunkInfo]>::mut_from_prefix_with_elems(entries, chunks.len())
                .map_err(|_| Error::Corrupt("chunk-info block entries"))?;
            let before = writes.len();
            for (chunk, info) in chunks.into_iter().zip(infos) {
                let range = chunk.start..add(chunk.start, chunk.blocks)?;
                let original = u64::from(info.free_count.get() & CI_COUNT_MASK);
                if !taken.overlaps(&range) && !released.overlaps(&range) {
                    total = add(total, original)?;
                    continue;
                }
                let mut bitmap = chunk.bitmap.unwrap_or_else(|| AlignedBuf::zeroed(size));
                let mut added = 0;
                for run in taken.intersections(range.clone()) {
                    added = add(added, run.end.saturating_sub(run.start))?;
                    for block in run {
                        let bit = block.saturating_sub(chunk.start);
                        if committed.get(block) || get_bit(&bitmap, bit) {
                            return Err(Error::Corrupt("allocation overwrites a committed block"));
                        }
                        set_bit(&mut bitmap, bit, true)?;
                    }
                }
                let mut removed = 0;
                for run in released.intersections(range) {
                    removed = add(removed, run.end.saturating_sub(run.start))?;
                    for block in run {
                        let bit = block.saturating_sub(chunk.start);
                        if !committed.get(block) || !get_bit(&bitmap, bit) {
                            return Err(Error::Corrupt("main queue releases a clear block"));
                        }
                        set_bit(&mut bitmap, bit, false)?;
                    }
                }
                let used = count_set(&bitmap, chunk.blocks)?;
                let recounted = chunk
                    .blocks
                    .checked_sub(used)
                    .ok_or(Error::Corrupt("chunk bitmap count"))?;
                if Some(recounted)
                    != original
                        .checked_sub(added)
                        .and_then(|n| n.checked_add(removed))
                {
                    return Err(Error::Corrupt(
                        "changed chunk bitmap disagrees with the reserved blocks",
                    ));
                }
                let count = u32::try_from(recounted)
                    .ok()
                    .filter(|n| *n <= CI_COUNT_MASK)
                    .ok_or(Error::Corrupt("chunk free count field overflow"))?;
                total = add(total, u64::from(count))?;
                let bitmap_address = pool.take(xid)?;
                let old = info.bitmap_addr.get();
                if old != 0 {
                    retired.insert(old..add(old, 1)?)?;
                }
                info.free_count = ((info.free_count.get() & !CI_COUNT_MASK) | count).into();
                info.bitmap_addr = bitmap_address.into();
                info.xid = xid.into();
                writes.push(PoolWrite {
                    block: bitmap_address,
                    bytes: bitmap,
                });
            }
            if writes.len() != before {
                retired.insert(address..add(address, 1)?)?;
                let address = pool.take(xid)?;
                header.header.oid = address.into();
                header.header.xid = xid.into();
                stamp(&mut bytes)?;
                writes.push(PoolWrite {
                    block: address,
                    bytes,
                });
                moved_cibs.push((index, address));
            }
        }
        if total != expected || free.total()? != expected {
            return Err(Error::Corrupt(
                "sealed bitmaps disagree with the transaction's free count",
            ));
        }
        Ok(SealedMain {
            moved_cibs,
            bitmap: SealedBitmap {
                committed,
                taken: taken.clone(),
                released: released.clone(),
            },
            writes,
            retired,
        })
    }
}

/// The main bitmap a sealed transaction leaves: the committed one with the taken blocks
/// set and the released ones cleared. Seal checks every changed bit against its chunk;
/// the bitmap itself is built only for the guard, once the checkpoint is durable, so a
/// commit rehearsed and dropped, such as an unlink's, copies none of it.
#[derive(Clone, Debug)]
pub struct SealedBitmap {
    committed: Arc<Bitmap>,
    taken: Runs,
    released: Runs,
}

impl SealedBitmap {
    /// Whether `block` is allocated after the transaction.
    pub fn get(&self, block: u64) -> bool {
        self.taken.contains(block) || (!self.released.contains(block) && self.committed.get(block))
    }

    pub fn build(self) -> Bitmap {
        let mut bitmap = Arc::unwrap_or_clone(self.committed);
        for range in self.taken.iter() {
            bitmap.set_range(range);
        }
        for block in self.released.iter().flatten() {
            bitmap.clear(block);
        }
        bitmap
    }
}

/// The on-disk identity includes fixed areas and the uncharged volume superblocks
/// in addition to the volume allocation counts and the container object map.
pub(super) fn fixed_areas(
    container: &Container,
    sm: &SpacemanHead,
) -> Result<(Runs, u64, AllocationCounts), Error> {
    let nx = container.superblock();
    let mut fixed = Runs::default();
    let mut insert = |start, len| -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        let end = add(start, len)?;
        if end > container.block_count() {
            return Err(Error::Corrupt("fixed area outside the container"));
        }
        fixed.insert(start..end)
    };
    insert(0, 1)?;
    insert(nx.xp_desc_base.get(), u64::from(nx.xp_desc_blocks.get()))?;
    insert(nx.xp_data_base.get(), u64::from(nx.xp_data_blocks.get()))?;
    insert(sm.ip_base.get(), sm.ip_block_count.get())?;
    insert(sm.ip_bm_base.get(), u64::from(sm.ip_bm_block_count.get()))?;
    let locker = container.keylocker();
    insert(locker.start.get(), locker.block_count.get())?;
    let volumes = container.volume_superblocks()?;
    let mut volume_blocks = 0;
    let bag = (locker.block_count.get() != 0)
        .then(|| {
            Keybag::read(
                container.blocks(),
                locker,
                &container.uuid(),
                TYPE_CONTAINER_KEYBAG,
            )
        })
        .transpose()?;
    for (_, volume) in &volumes {
        volume_blocks = add(volume_blocks, volume.alloc_count.get())?;
        if volume.fs_flags.get() & FS_UNENCRYPTED == 0 {
            let bytes = bag
                .as_ref()
                .and_then(|b| b.get(&volume.uuid, TAG_VOLUME_UNLOCK_RECORDS))
                .ok_or(Error::Corrupt("encrypted volume lacks its keybag location"))?;
            let range = parse::<Prange>(bytes, "volume keybag location", locker.start.get())?;
            insert(range.start.get(), range.block_count.get())?;
        }
    }
    let fixed_and_superblocks = add(fixed.total()?, volumes.len() as u64)?;

    let addr = nx.omap_oid.get();
    let bytes = container
        .blocks()
        .read_object(addr, "container object map")?;
    let omap = parse::<OmapPhys>(&bytes, "container object map", addr)?;
    let addr = omap.tree_oid.get();
    let bytes = container
        .blocks()
        .read_object(addr, "container object-map root")?;
    let root = Node::decode(addr, bytes, None)?;
    let nodes = root
        .info()
        .ok_or(Error::Corrupt("container object-map root footer"))?
        .node_count
        .get();
    let container_omap_blocks = add(nodes, 1)?;
    Ok((
        fixed,
        fixed_and_superblocks,
        AllocationCounts {
            volume_blocks,
            container_omap_blocks,
        },
    ))
}

pub(super) fn field<const N: usize>(bytes: &[u8], start: usize) -> Result<[u8; N], Error> {
    bytes
        .get(start..)
        .and_then(|b| b.first_chunk())
        .copied()
        .ok_or(Error::Corrupt("space manager field outside the object"))
}

pub(super) fn put(bytes: &mut [u8], start: usize, data: &[u8]) -> Result<(), Error> {
    let end = start
        .checked_add(data.len())
        .ok_or(Error::Corrupt("space manager field offset"))?;
    bytes
        .get_mut(start..end)
        .ok_or(Error::Corrupt("space manager field outside the object"))?
        .copy_from_slice(data);
    Ok(())
}
