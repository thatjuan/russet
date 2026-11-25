use std::collections::BTreeSet;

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
        let zones = bytes
            .get(ZONES_OFFSET..zones_end)
            .ok_or(Error::Corrupt("allocation zones"))?;
        if bytes.len() != container.block_size() as usize
            || head.flags.get() != 1
            || tail.version.get() != 1
            || main.cab_count.get() != 0
            || main.cib_count.get() != 1
            || head.ip_bm_size_in_blocks.get() != 1
            || zones.iter().any(|&b| b != 0)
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
                "expected one chunk-info block, a one-block pool bitmap, and no zones or secondary device",
            ));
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
        let prefix = tail.struct_size.get() as usize;
        if prefix < zones_end {
            return Err(Error::Corrupt("space manager structure size"));
        }
        let mut arrays = [
            (layout.bitmap_xid, 8),
            (layout.slot, 2),
            (layout.links, links_bytes),
            (layout.cib, 8),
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

    pub fn update_space_manager(
        &self,
        bytes: &mut [u8],
        xid: u64,
        free: u64,
        cib: u64,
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
        put(bytes, self.cib, &cib.to_le_bytes())
    }
}

struct Chunk {
    info: ChunkInfo,
    bitmap: AlignedBuf,
    start: u64,
    blocks: u64,
}

impl Chunk {
    fn recount(&self) -> Result<u64, Error> {
        self.blocks
            .checked_sub(count_set(&self.bitmap, self.blocks)?)
            .ok_or(Error::Corrupt("chunk bitmap count"))
    }
}

pub(super) struct Main {
    pub free: Runs,
    pub committed: Bitmap,
    cib_addr: u64,
    cib: AlignedBuf,
    chunks: Vec<Chunk>,
}

pub(super) struct SealedMain {
    pub cib: u64,
    pub bitmap: Bitmap,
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
        let size = container.block_size() as usize;
        let per_chunk = u64::from(head.blocks_per_chunk.get());
        if blocks == 0
            || per_chunk == 0
            || per_chunk > u64::from(container.block_size()).saturating_mul(8)
            || main.block_count.get() != blocks
            || main.chunk_count.get() != blocks.div_ceil(per_chunk)
            || main.chunk_count.get() > u64::from(head.chunks_per_cib.get())
        {
            return Err(Error::Corrupt("main-device or chunk geometry"));
        }
        let pool = head.ip_base.get()..add(head.ip_base.get(), head.ip_block_count.get())?;
        if pool.end > blocks {
            return Err(Error::Corrupt("internal pool outside the container"));
        }
        let mut live_pool = BTreeSet::new();
        let cib_addr = u64::from_le_bytes(field(sm, layout.cib)?);
        if !pool.contains(&cib_addr) {
            return Err(Error::Corrupt("chunk-info block outside the internal pool"));
        }
        live_pool.insert(cib_addr);
        let cib = container
            .blocks()
            .read_object(cib_addr, "chunk-info block")?;
        let (header, entries) = ChunkInfoBlock::ref_from_prefix(&cib)
            .map_err(|_| Error::Corrupt("chunk-info block header"))?;
        if header.header.kind() != TYPE_CHUNK_INFO_BLOCK
            || header.header.type_and_flags.get() & OBJ_STORAGE_MASK != OBJ_PHYSICAL
            || header.header.oid.get() != cib_addr
            || header.header.xid.get() == 0
            || header.header.xid.get() > container.xid()
            || header.index.get() != 0
            || u64::from(header.chunk_info_count.get()) != main.chunk_count.get()
        {
            return Err(Error::Corrupt("chunk-info block identity or count"));
        }
        let (infos, _) = <[ChunkInfo]>::ref_from_prefix_with_elems(
            entries,
            header.chunk_info_count.get() as usize,
        )
        .map_err(|_| Error::Corrupt("chunk-info block entries"))?;
        let mut free = Runs::default();
        let mut committed = Bitmap::new(blocks);
        let mut chunks = Vec::with_capacity(infos.len());
        let mut start = 0;
        for info in infos {
            let len = per_chunk.min(blocks.saturating_sub(start));
            let end = add(start, len)?;
            if info.addr.get() != start
                || u64::from(info.block_count.get() & CI_COUNT_MASK) != len
                || info.xid.get() > container.xid()
            {
                return Err(Error::Corrupt("chunk range or xid"));
            }
            let at = info.bitmap_addr.get();
            let bitmap = if at == 0 {
                AlignedBuf::zeroed(size)
            } else {
                if !pool.contains(&at) || !live_pool.insert(at) {
                    return Err(Error::Corrupt("chunk bitmap outside the pool or shared"));
                }
                container.blocks().read(at, size, "chunk bitmap")?
            };
            let chunk = Chunk {
                info: *info,
                bitmap,
                start,
                blocks: len,
            };
            if chunk.recount()? != u64::from(info.free_count.get() & CI_COUNT_MASK) {
                return Err(Error::Corrupt("chunk free count disagrees with its bitmap"));
            }
            if at == 0 {
                free.insert(start..end)?;
            } else {
                let mut free_start = None;
                for block in start..end {
                    if get_bit(&chunk.bitmap, block.saturating_sub(start)) {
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
            }
            chunks.push(chunk);
            start = end;
        }
        if start != blocks || free.total()? != main.free_count.get() {
            return Err(Error::Corrupt(
                "main free count disagrees with the chunk bitmaps",
            ));
        }
        Ok((
            Self {
                free,
                committed,
                cib_addr,
                cib,
                chunks,
            },
            live_pool,
        ))
    }

    pub fn seal(
        self,
        xid: u64,
        expected: u64,
        taken: &Runs,
        pool: &mut Pool,
    ) -> Result<SealedMain, Error> {
        let Self {
            free,
            mut committed,
            mut cib_addr,
            mut cib,
            chunks,
        } = self;
        let mut retired = Runs::default();
        let mut writes = Vec::new();
        let mut total = 0;
        let mut entries = cib
            .get_mut(size_of::<ChunkInfoBlock>()..)
            .ok_or(Error::Corrupt("chunk-info block entries"))?;
        for mut chunk in chunks {
            let (ci, rest) = ChunkInfo::mut_from_prefix(entries)
                .map_err(|_| Error::Corrupt("chunk-info entry"))?;
            entries = rest;
            let mut added = 0;
            for range in taken.intersections(chunk.start..add(chunk.start, chunk.blocks)?) {
                added = add(added, range.end.saturating_sub(range.start))?;
                for block in range {
                    let index = block.saturating_sub(chunk.start);
                    if committed.get(block) || get_bit(&chunk.bitmap, index) {
                        return Err(Error::Corrupt("allocation overwrites a committed block"));
                    }
                    set_bit(&mut chunk.bitmap, index, true)?;
                    committed.set(block);
                }
            }
            let recounted = chunk.recount()?;
            let original = u64::from(chunk.info.free_count.get() & CI_COUNT_MASK);
            if original.checked_sub(added) != Some(recounted) {
                return Err(Error::Corrupt(
                    "changed chunk bitmap disagrees with the reserved blocks",
                ));
            }
            total = add(total, recounted)?;
            if added != 0 {
                let bitmap_addr = pool.take(xid)?;
                let old = chunk.info.bitmap_addr.get();
                if old != 0 {
                    retired.insert(old..add(old, 1)?)?;
                }
                let count = u32::try_from(recounted)
                    .ok()
                    .filter(|n| *n <= CI_COUNT_MASK)
                    .ok_or(Error::Corrupt("chunk free count field overflow"))?;
                ci.free_count = ((ci.free_count.get() & !CI_COUNT_MASK) | count).into();
                ci.bitmap_addr = bitmap_addr.into();
                ci.xid = xid.into();
                writes.push(PoolWrite {
                    block: bitmap_addr,
                    bytes: chunk.bitmap,
                });
            }
        }
        if total != expected || free.total()? != expected {
            return Err(Error::Corrupt(
                "sealed bitmaps disagree with the transaction's free count",
            ));
        }
        if !writes.is_empty() {
            retired.insert(cib_addr..add(cib_addr, 1)?)?;
            cib_addr = pool.take(xid)?;
            let (header, _) = ChunkInfoBlock::mut_from_prefix(&mut cib)
                .map_err(|_| Error::Corrupt("chunk-info block header"))?;
            header.header.oid = cib_addr.into();
            header.header.xid = xid.into();
            stamp(&mut cib)?;
            writes.push(PoolWrite {
                block: cib_addr,
                bytes: cib,
            });
        }
        Ok(SealedMain {
            cib: cib_addr,
            bitmap: committed,
            writes,
            retired,
        })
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
