//! The space manager of the checkpoint: its chunk-info blocks and chunk bitmaps, their
//! counts (invariant 3), the internal pool, and both free queues (invariant 8). It yields
//! the allocated runs and the main queue's entries for the reconciliation in `mod.rs`,
//! and adds the container's fixed areas to the refs.

use std::collections::BTreeSet;

use zerocopy::FromBytes;

use crate::Container;
use crate::checksum;
use crate::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK, TYPE_MASK};
use crate::ondisk::parse;
use crate::ondisk::snapshot::{SFQ_MAIN, SpacemanFreeQueue, SpacemanHead};
use crate::ondisk::spaceman::{
    AllocationZones, CI_COUNT_MASK, ChunkInfo, ChunkInfoBlock, CibAddrBlock, FreeQueueKey, SFQ_IP,
    SPACEMAN_TAIL_OFFSET, SpacemanTail, TYPE_CHUNK_INFO_BLOCK, TYPE_CIB_ADDR_BLOCK,
    TYPE_SPACEMAN_FREE_QUEUE, ZONES_LEN, ZONES_OFFSET,
};
use crate::ondisk::superblock::XP_NONCONTIGUOUS;

use super::trees::{Storage, Tree};
use super::{Findings, Invariant, Owner, Ref, merge};

/// One free-queue entry: blocks freed in transaction `xid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct QueueEntry {
    pub xid: u64,
    pub start: u64,
    pub len: u64,
}

/// What the reconciliation needs from the space manager.
pub(crate) struct Space {
    /// Allocated runs of the main device, from the chunk bitmaps.
    pub allocated: Vec<(u64, u64)>,
    pub main_queue: Vec<QueueEntry>,
    /// Whether any allocation-zone record is set, which the writer does not support.
    pub zones_set: bool,
    /// Each free queue whose tree has more nodes than its `sfq_tree_node_limit`, said in
    /// words. macOS writes such queues (docs/format/free-queues.md), so the full check only
    /// notes them; the writer's candidate must stay within the limit.
    pub over_limit: Vec<String>,
    pub(super) chunks: Vec<ChunkInfo>,
    pub(super) free_count: u64,
    pub(super) pool: Pool,
}

pub(super) struct Pool {
    pub live: BTreeSet<u64>,
    pub queue: Vec<QueueEntry>,
    pub bitmap: u64,
    pub next_bitmap: u64,
    pub free: u64,
}

fn fixed(what: &'static str) -> Owner {
    Owner {
        what,
        volume: None,
        id: 0,
    }
}

/// Reads and checks the space manager. `None` when it cannot be read at all.
pub(crate) fn read(
    container: &Container,
    findings: &mut Findings,
    refs: &mut Vec<Ref>,
) -> Option<Space> {
    read_space(container, findings, refs, true)
}

pub(super) fn read_space(
    container: &Container,
    findings: &mut Findings,
    refs: &mut Vec<Ref>,
    read_bitmaps: bool,
) -> Option<Space> {
    let sb = container.superblock();
    let area = |base: u64, blocks: u32| (base, u64::from(blocks & !XP_NONCONTIGUOUS));
    let (desc, data) = (
        area(sb.xp_desc_base.get(), sb.xp_desc_blocks.get()),
        area(sb.xp_data_base.get(), sb.xp_data_blocks.get()),
    );
    refs.push(Ref {
        start: 0,
        len: 1,
        owner: fixed("block 0"),
    });
    refs.push(Ref {
        start: desc.0,
        len: desc.1,
        owner: fixed("checkpoint descriptor area"),
    });
    refs.push(Ref {
        start: data.0,
        len: data.1,
        owner: fixed("checkpoint data area"),
    });

    let (sm_addr, buf) = match container.space_manager_object() {
        Ok(found) => found,
        Err(err) => {
            findings.add(
                Invariant::Objects,
                None,
                Some(sb.spaceman_oid.get()),
                format!("space manager: {err}"),
            );
            return None;
        }
    };
    let head = parse::<SpacemanHead>(&buf, "space manager", sm_addr).ok()?;
    let tail = buf
        .get(SPACEMAN_TAIL_OFFSET..)
        .and_then(|b| SpacemanTail::ref_from_prefix(b).ok())
        .map(|(t, _)| *t)?;
    let header = &head.header;
    if header.oid.get() != sb.spaceman_oid.get() || header.xid.get() > container.xid() {
        let msg = format!(
            "space manager carries identifier {:#x} and xid {}",
            header.oid.get(),
            header.xid.get()
        );
        findings.add(
            Invariant::Objects,
            Some(sm_addr),
            Some(header.oid.get()),
            msg,
        );
    }
    if head.block_size.get() != container.block_size() {
        findings.add(
            Invariant::Counts,
            Some(sm_addr),
            None,
            "space manager block size differs from the container's".into(),
        );
    }

    let (ip_base, ip_blocks) = (head.ip_base.get(), head.ip_block_count.get());
    let (ip_bm_base, ip_bm_blocks) = (
        head.ip_bm_base.get(),
        u64::from(head.ip_bm_block_count.get()),
    );
    refs.push(Ref {
        start: ip_base,
        len: ip_blocks,
        owner: fixed("internal pool"),
    });
    refs.push(Ref {
        start: ip_bm_base,
        len: ip_bm_blocks,
        owner: fixed("internal-pool bitmap ring"),
    });

    let mut pool_used = BTreeSet::new();
    let (chunks, allocated) = chunks(
        container,
        head,
        &buf,
        findings,
        &mut pool_used,
        read_bitmaps,
    );

    // The internal pool's bitmap: the slot in use, named by a u16 in the space manager.
    let slot = buf
        .get(tail.ip_bitmap_offset.get() as usize..)
        .and_then(|b| b.first_chunk::<2>())
        .map(|b| u64::from(u16::from_le_bytes(*b)));
    // The bitmap is `ip_bm_size_in_blocks` blocks from that slot, one bit per pool
    // block; on containers above about 1.3 TiB it is more than one block
    // (docs/format/space-manager-scale.md).
    let bm_size = u64::from(head.ip_bm_size_in_blocks.get());
    if (!read_bitmaps && bm_size != 1)
        || ip_blocks
            > bm_size
                .saturating_mul(u64::from(container.block_size()))
                .saturating_mul(8)
        || ip_base
            .checked_add(ip_blocks)
            .is_none_or(|end| end > container.block_count())
        || ip_bm_base
            .checked_add(ip_bm_blocks)
            .is_none_or(|end| end > container.block_count())
    {
        findings.add(
            Invariant::Counts,
            Some(sm_addr),
            None,
            "invalid pool or pool bitmap geometry".into(),
        );
        return None;
    }
    let mut pool_bits = BTreeSet::new();
    match slot.filter(|&s| s.saturating_add(bm_size) <= ip_bm_blocks && bm_size != 0) {
        Some(slot) => {
            let len = usize::try_from(bm_size.saturating_mul(u64::from(container.block_size())))
                .unwrap_or(0);
            match container.blocks().read(
                ip_bm_base.saturating_add(slot),
                len,
                "internal-pool bitmap",
            ) {
                Ok(bm) => pool_bits.extend(
                    (0..ip_blocks.min((bm.len() as u64).saturating_mul(8)))
                        .filter(|&i| bit(&bm, i))
                        .map(|i| ip_base.saturating_add(i)),
                ),
                Err(err) => findings.add(
                    Invariant::Objects,
                    None,
                    None,
                    format!("internal-pool bitmap: {err}"),
                ),
            }
        }
        None => findings.add(
            Invariant::Counts,
            Some(sm_addr),
            None,
            "internal-pool bitmap slot out of range".into(),
        ),
    }

    let mut over_limit = Vec::new();
    let pool_queue = queue(
        container,
        head,
        SFQ_IP,
        "internal-pool free queue",
        findings,
        &mut over_limit,
    );
    let main_queue = queue(
        container,
        head,
        SFQ_MAIN,
        "main free queue",
        findings,
        &mut over_limit,
    );
    let tier2 = head.free_queues.get(2).map_or(0, |q| q.count.get());
    if tier2 != 0 {
        findings.add(
            Invariant::Queues,
            Some(sm_addr),
            None,
            format!("the tier-2 free queue holds {tier2} blocks on a container without one"),
        );
    }

    // The pool's bitmap marks the blocks in use and those on its queue, and nothing else.
    let pool_range = ip_base..ip_base.saturating_add(ip_blocks);
    for e in &pool_queue {
        if !pool_range.contains(&e.start)
            || !pool_range.contains(&e.start.saturating_add(e.len).saturating_sub(1))
        {
            findings.add(
                Invariant::Queues,
                Some(e.start),
                None,
                "internal-pool free-queue entry outside the pool".into(),
            );
        }
    }
    let queued: BTreeSet<u64> = pool_queue
        .iter()
        .flat_map(|e| {
            e.start.max(pool_range.start)..e.start.saturating_add(e.len).min(pool_range.end)
        })
        .collect();
    for &block in pool_used.intersection(&queued) {
        findings.add(
            Invariant::Queues,
            Some(block),
            None,
            "a pool block in use is also on the pool's free queue".into(),
        );
    }
    for &block in &pool_used {
        if !pool_range.contains(&block) {
            findings.add(
                Invariant::Allocation,
                Some(block),
                None,
                "a chunk-info or bitmap block lies outside the internal pool".into(),
            );
        } else if !pool_bits.contains(&block) {
            findings.add(
                Invariant::Counts,
                Some(block),
                None,
                "a pool block in use is clear in the pool's bitmap".into(),
            );
        }
    }
    for &block in queued.difference(&pool_bits) {
        findings.add(
            Invariant::Queues,
            Some(block),
            None,
            "a block on the pool's free queue is clear in the pool's bitmap".into(),
        );
    }
    for &block in pool_bits
        .difference(&pool_used)
        .filter(|b| !queued.contains(b))
    {
        findings.add(
            Invariant::Counts,
            Some(block),
            None,
            "a pool block is set in the pool's bitmap but neither in use nor queued".into(),
        );
    }

    let zones_set = buf
        .get(ZONES_OFFSET..ZONES_OFFSET.saturating_add(ZONES_LEN))
        .is_some_and(|z| z.iter().any(|&b| b != 0));
    if head.flags.get() & 1 != 0 && tail.version.get() == 1 {
        let valid = AllocationZones::read(&buf)
            .ok_or_else(|| "missing allocation-zone table".to_owned())
            .and_then(|zones| {
                zones.validate(head.devices.each_ref().map(|dev| dev.block_count.get()))
            });
        if let Err(why) = valid {
            findings.add(Invariant::Allocation, Some(sm_addr), None, why);
        }
    }
    Some(Space {
        allocated,
        main_queue,
        zones_set,
        over_limit,
        chunks,
        free_count: head.devices.first()?.free_count.get(),
        pool: Pool {
            live: pool_used,
            queue: pool_queue,
            bitmap: ip_bm_base.saturating_add(slot.unwrap_or_default()),
            next_bitmap: ip_bm_base.saturating_add(u64::from(tail.ip_bm_free_head.get())),
            free: ip_blocks.saturating_sub(pool_bits.len() as u64),
        },
    })
}

/// Reads the main device's chunk-info blocks and chunk bitmaps, checks every count, and
/// returns the allocated runs. The blocks they live in are added to `pool_used`.
fn chunks(
    container: &Container,
    head: &SpacemanHead,
    buf: &[u8],
    findings: &mut Findings,
    pool_used: &mut BTreeSet<u64>,
    read_bitmaps: bool,
) -> (Vec<ChunkInfo>, Vec<(u64, u64)>) {
    let [dev, _] = &head.devices;
    let total = container.block_count();
    let per_chunk = u64::from(head.blocks_per_chunk.get());
    if dev.block_count.get() != total {
        let msg = format!(
            "the space manager counts {} blocks, the container {total}",
            dev.block_count.get()
        );
        findings.add(Invariant::Counts, None, None, msg);
    }
    let expected_chunks = total
        .checked_div(per_chunk)
        .unwrap_or(0)
        .saturating_add(u64::from(
            !total.checked_rem(per_chunk).is_some_and(|r| r == 0),
        ));
    if dev.chunk_count.get() != expected_chunks {
        let msg = format!(
            "the space manager counts {} chunks, {expected_chunks} cover the container",
            dev.chunk_count.get()
        );
        findings.add(Invariant::Counts, None, None, msg);
    }

    // Chunk-info block addresses: listed in the space manager, or in address blocks it lists.
    let listed = |count: u32| -> Vec<u64> {
        let at = dev.addr_offset.get() as usize;
        buf.get(at..)
            .unwrap_or_default()
            .as_chunks::<8>()
            .0
            .iter()
            .take(count as usize)
            .map(|b| u64::from_le_bytes(*b))
            .collect()
    };
    let mut cibs = Vec::new();
    if dev.cab_count.get() == 0 {
        cibs = listed(dev.cib_count.get());
    } else {
        for (i, cab) in listed(dev.cab_count.get()).into_iter().enumerate() {
            pool_used.insert(cab);
            let Some(block) = object(
                container,
                cab,
                TYPE_CIB_ADDR_BLOCK,
                "chunk-info address block",
                findings,
            ) else {
                continue;
            };
            let Ok((head, rest)) = CibAddrBlock::ref_from_prefix(&block) else {
                continue;
            };
            if head.index.get() as usize != i {
                findings.add(
                    Invariant::Counts,
                    Some(cab),
                    None,
                    format!("address block {i} carries index {}", head.index.get()),
                );
            }
            cibs.extend(
                rest.as_chunks::<8>()
                    .0
                    .iter()
                    .take(head.cib_count.get() as usize)
                    .map(|b| u64::from_le_bytes(*b)),
            );
        }
    }
    if cibs.len() as u64 != u64::from(dev.cib_count.get()) {
        let msg = format!(
            "the space manager counts {} chunk-info blocks, {} are listed",
            dev.cib_count.get(),
            cibs.len()
        );
        findings.add(Invariant::Counts, None, None, msg);
    }

    let mut allocated = Vec::new();
    let mut chunk_infos = Vec::new();
    let (mut chunk_index, mut free_total) = (0u64, 0u64);
    for (i, cib) in cibs.into_iter().enumerate() {
        pool_used.insert(cib);
        let Some(block) = object(
            container,
            cib,
            TYPE_CHUNK_INFO_BLOCK,
            "chunk-info block",
            findings,
        ) else {
            chunk_index = chunk_index.saturating_add(u64::from(head.chunks_per_cib.get()));
            continue;
        };
        let Ok((cib_head, rest)) = ChunkInfoBlock::ref_from_prefix(&block) else {
            continue;
        };
        if cib_head.index.get() as usize != i {
            findings.add(
                Invariant::Counts,
                Some(cib),
                None,
                format!(
                    "chunk-info block {i} carries index {}",
                    cib_head.index.get()
                ),
            );
        }
        let count = cib_head.chunk_info_count.get() as usize;
        let Ok((infos, _)) = <[ChunkInfo]>::ref_from_prefix_with_elems(rest, count) else {
            findings.add(
                Invariant::Counts,
                Some(cib),
                None,
                format!("chunk-info block lists {count} chunks, more than it holds"),
            );
            continue;
        };
        for info in infos {
            if !read_bitmaps {
                chunk_infos.push(*info);
            }
            let start = chunk_index.saturating_mul(per_chunk);
            let len = per_chunk.min(total.saturating_sub(start));
            let (blocks, free) = (
                info.block_count.get() & CI_COUNT_MASK,
                info.free_count.get() & CI_COUNT_MASK,
            );
            if info.addr.get() != start || u64::from(blocks) != len {
                let msg = format!(
                    "chunk {chunk_index} covers {}+{blocks}, expected {start}+{len}",
                    info.addr.get()
                );
                findings.add(Invariant::Counts, Some(cib), None, msg);
            }
            let bitmap = info.bitmap_addr.get();
            let set = if bitmap == 0 {
                0
            } else {
                pool_used.insert(bitmap);
                if read_bitmaps {
                    match container.blocks().read(
                        bitmap,
                        container.block_size() as usize,
                        "chunk bitmap",
                    ) {
                        Ok(bm) => runs(&bm, u64::from(blocks), info.addr.get(), &mut allocated),
                        Err(err) => {
                            findings.add(
                                Invariant::Objects,
                                Some(bitmap),
                                None,
                                format!("chunk bitmap: {err}"),
                            );
                            0
                        }
                    }
                } else {
                    0
                }
            };
            if (read_bitmaps || bitmap == 0)
                && u64::from(free) != u64::from(blocks).saturating_sub(set)
            {
                let msg = format!(
                    "chunk {chunk_index} counts {free} free blocks, its bitmap leaves {}",
                    u64::from(blocks).saturating_sub(set)
                );
                findings.add(Invariant::Counts, Some(cib), None, msg);
            }
            free_total = free_total.saturating_add(u64::from(free));
            chunk_index = chunk_index.saturating_add(1);
        }
    }
    if chunk_index != dev.chunk_count.get() {
        let msg = format!(
            "the chunk-info blocks describe {chunk_index} chunks, the space manager counts {}",
            dev.chunk_count.get()
        );
        findings.add(Invariant::Counts, None, None, msg);
    }
    if free_total != dev.free_count.get() {
        let msg = format!(
            "the space manager counts {} free blocks, the chunks {free_total}",
            dev.free_count.get()
        );
        findings.add(Invariant::Counts, None, None, msg);
    }
    (chunk_infos, merge(allocated))
}

/// Reads and verifies a physical object of `kind` at `addr`.
fn object(
    container: &Container,
    addr: u64,
    kind: u32,
    what: &str,
    findings: &mut Findings,
) -> Option<crate::device::AlignedBuf> {
    let block =
        match container
            .blocks()
            .read(addr, container.block_size() as usize, "space manager block")
        {
            Ok(block) => block,
            Err(err) => {
                findings.add(
                    Invariant::Objects,
                    Some(addr),
                    None,
                    format!("{what}: {err}"),
                );
                return None;
            }
        };
    let header = parse::<crate::ondisk::ObjHeader>(&block, "object header", addr).ok()?;
    let type_and_flags = header.type_and_flags.get();
    if !checksum::verify(&block)
        || type_and_flags & TYPE_MASK != kind
        || type_and_flags & OBJ_STORAGE_MASK != OBJ_PHYSICAL
        || header.oid.get() != addr
        || header.xid.get() == 0
        || header.xid.get() > container.xid()
    {
        let msg = format!(
            "{what}: bad checksum, type {type_and_flags:#x}, identifier {:#x} or xid {}",
            header.oid.get(),
            header.xid.get()
        );
        findings.add(Invariant::Objects, Some(addr), None, msg);
        return None;
    }
    Some(block)
}

/// Walks free queue `q` and checks its count and oldest xid. A tree with more nodes than
/// its limit is described in `over_limit`.
fn queue(
    container: &Container,
    head: &SpacemanHead,
    q: usize,
    what: &str,
    findings: &mut Findings,
    over_limit: &mut Vec<String>,
) -> Vec<QueueEntry> {
    let mut entries = Vec::new();
    let Some(fq): Option<&SpacemanFreeQueue> = head.free_queues.get(q) else {
        return entries;
    };
    let root = fq.tree_oid.get();
    if root != 0 {
        let mappings = container.checkpoint_mappings();
        // The root is ephemeral; other nodes are found in the checkpoint's mappings too.
        let resolve = |oid: u64| {
            Some(
                mappings
                    .iter()
                    .find(|m| m.oid.get() == oid)
                    .map_or(oid, |m| m.paddr.get()),
            )
        };
        let cmp = |a: &[u8], b: &[u8]| {
            let k = |k: &[u8]| {
                parse::<FreeQueueKey>(k, "", 0)
                    .ok()
                    .map(|k| (k.xid.get(), k.paddr.get()))
            };
            k(a).cmp(&k(b))
        };
        let tree = Tree {
            what: what.to_owned(),
            blocks: container.blocks(),
            resolve: &resolve,
            cmp: &cmp,
            storage: Storage::Ephemeral,
            subtype: TYPE_SPACEMAN_FREE_QUEUE,
            max_xid: container.xid(),
        };
        let walked = tree.walk(root, findings, |key, val, at, findings| {
            let Ok(key) = parse::<FreeQueueKey>(key, "", at) else {
                return;
            };
            let len = match val.first_chunk::<8>() {
                Some(b) => u64::from_le_bytes(*b),
                None if val.is_empty() => 1,
                None => {
                    findings.add(
                        Invariant::Queues,
                        Some(at),
                        None,
                        format!("{what}: entry with a short value"),
                    );
                    return;
                }
            };
            entries.push(QueueEntry {
                xid: key.xid.get(),
                start: key.paddr.get(),
                len,
            });
        });
        let limit = u64::from(fq.tree_node_limit.get());
        if limit != 0 && walked.nodes.len() as u64 > limit {
            over_limit.push(format!(
                "{what} has {} nodes, more than its limit of {limit}",
                walked.nodes.len()
            ));
        }
    }
    let blocks: u64 = entries.iter().map(|e| e.len).fold(0, u64::saturating_add);
    if blocks != fq.count.get() {
        let msg = format!(
            "{what} counts {} blocks, its entries hold {blocks}",
            fq.count.get()
        );
        findings.add(Invariant::Queues, None, Some(root), msg);
    }
    let cp = container.xid();
    for e in entries.iter().filter(|e| e.xid > cp || e.xid == 0) {
        findings.add(
            Invariant::Queues,
            Some(e.start),
            None,
            format!("{what}: entry freed at xid {}, outside 1..={cp}", e.xid),
        );
    }
    if let Some(oldest) = entries.iter().map(|e| e.xid).min()
        && oldest != fq.oldest_xid.get()
    {
        let msg = format!(
            "{what} names {} as its oldest xid; its oldest entry is from {oldest}",
            fq.oldest_xid.get()
        );
        findings.add(Invariant::Queues, None, Some(root), msg);
    }
    // Entries of one queue do not overlap.
    let runs: Vec<(u64, u64)> = entries.iter().map(|e| (e.start, e.len)).collect();
    let total: u64 = runs.iter().map(|r| r.1).fold(0, u64::saturating_add);
    let merged: u64 = merge(runs.iter().copied())
        .iter()
        .map(|r| r.1)
        .fold(0, u64::saturating_add);
    if merged != total {
        findings.add(
            Invariant::Queues,
            None,
            Some(root),
            format!("{what}: entries overlap"),
        );
    }
    entries
}

fn bit(bm: &[u8], i: u64) -> bool {
    usize::try_from(i / 8)
        .ok()
        .and_then(|byte| bm.get(byte))
        .is_some_and(|b| b & (1 << (i % 8)) != 0)
}

/// Appends the set runs among the first `n` bits of `bm` to `out`, as block runs from
/// `base`, and returns how many bits are set.
pub(super) fn runs(bm: &[u8], n: u64, base: u64, out: &mut Vec<(u64, u64)>) -> u64 {
    let mut set = 0u64;
    let mut run: Option<u64> = None;
    let mut i = 0u64;
    while i < n {
        // Whole bytes of one value are skipped at once.
        let byte = usize::try_from(i / 8)
            .ok()
            .and_then(|b| bm.get(b))
            .copied()
            .unwrap_or(0);
        let step = if i.is_multiple_of(8) && n.saturating_sub(i) >= 8 && (byte == 0 || byte == 0xff)
        {
            8
        } else {
            1
        };
        let on = if step == 8 { byte == 0xff } else { bit(bm, i) };
        match (on, run) {
            (true, None) => run = Some(i),
            (false, Some(s)) => {
                out.push((base.saturating_add(s), i.saturating_sub(s)));
                run = None;
            }
            _ => {}
        }
        if on {
            set = set.saturating_add(step);
        }
        i = i.saturating_add(step);
    }
    if let Some(s) = run {
        out.push((base.saturating_add(s), n.saturating_sub(s)));
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_runs() {
        let bm = [0b1000_0110u8, 0xff, 0x00, 0x01];
        let mut out = Vec::new();
        assert_eq!(runs(&bm, 32, 100, &mut out), 12);
        assert_eq!(out, [(101, 2), (107, 9), (124, 1)]);
    }
}
