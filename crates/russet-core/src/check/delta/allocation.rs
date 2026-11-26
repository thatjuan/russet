use std::collections::BTreeSet;

use zerocopy::IntoBytes;

use crate::Container;
use crate::ondisk::ObjHeader;
use crate::ondisk::parse;
use crate::ondisk::spaceman::{
    CI_COUNT_MASK, ChunkInfo, TYPE_CHUNK_INFO_BLOCK, TYPE_CIB_ADDR_BLOCK,
};

use super::checkpoint::Slots;
use super::{Findings, Invariant, MainQueueRelease, Runs, count};
use crate::check::{intersect, merge, space, subtract};

pub(super) struct Allocation {
    pub ordinary: Runs,
    pub retired: Runs,
    released: Runs,
}

impl Allocation {
    pub fn read(
        old: &Container,
        new: &Container,
        slots: &Slots,
        writes: &Runs,
        release: MainQueueRelease<'_>,
        findings: &mut Findings,
    ) -> Option<Self> {
        let mut before_fixed = Vec::new();
        let mut after_fixed = Vec::new();
        let previous = space::read_space(old, findings, &mut before_fixed, false)?;
        let candidate = space::read_space(new, findings, &mut after_fixed, false)?;
        let fixed = |r: &crate::check::Ref| (r.start, r.len);
        if !before_fixed
            .iter()
            .map(fixed)
            .eq(after_fixed.iter().map(fixed))
        {
            findings.add(
                Invariant::Allocation,
                None,
                None,
                "candidate changed the container's fixed areas".into(),
            );
            return None;
        }
        // macOS may leave a queue past its node limit, but the writer keeps to it.
        for msg in &candidate.over_limit {
            findings.add(Invariant::Queues, None, None, format!("candidate's {msg}"));
        }
        if previous.zones != candidate.zones {
            findings.add(
                Invariant::Allocation,
                None,
                None,
                "candidate changed the allocation-zone table".into(),
            );
        }
        let ring_writes = merge(
            slots
                .data
                .iter()
                .chain(&slots.descriptors)
                .filter(|&&b| b != slots.superblock)
                .map(|&b| (b, 1)),
        );
        let pool_used = candidate
            .pool
            .live
            .difference(&previous.pool.live)
            .copied()
            .collect::<BTreeSet<_>>();
        let pool_writes = merge(
            pool_used
                .iter()
                .copied()
                .chain(candidate.pool.bitmap.iter().copied())
                .map(|b| (b, 1)),
        );
        let ordinary = subtract(
            writes,
            &merge(ring_writes.iter().chain(&pool_writes).copied()),
        );
        if !intersect(&ordinary, &merge(before_fixed.iter().map(fixed))).is_empty() {
            findings.add(
                Invariant::Allocation,
                None,
                None,
                "ordinary writes intersect a fixed area".into(),
            );
        }
        if !subtract(&ring_writes, writes).is_empty()
            || !subtract(&pool_writes, writes).is_empty()
            || !intersect(writes, &[(slots.superblock, 1)]).is_empty()
        {
            findings.add(Invariant::Allocation, None, None,
                "writes must cover the candidate map, ephemeral objects and new pool blocks before publishing the superblock".into());
        }
        check_pool(
            old,
            new,
            &previous.pool,
            &candidate.pool,
            &pool_used,
            findings,
        );

        let new_entries = candidate.main_queue.iter().filter(|e| e.xid == new.xid());
        let retired = merge(new_entries.map(|e| (e.start, e.len)));
        let eligible = |entry: &space::QueueEntry| {
            new.xid().saturating_sub(entry.xid) >= 2
                && entry.start.checked_add(entry.len).is_some_and(|end| {
                    let range = entry.start..end;
                    match release {
                        MainQueueRelease::Disabled => false,
                        MainQueueRelease::Session {
                            start_xid,
                            initially_free,
                        } => entry.xid > start_xid && initially_free(range),
                        MainQueueRelease::Mount { eligible } => eligible(entry.xid, range),
                    }
                })
        };
        let mut remaining = candidate
            .main_queue
            .iter()
            .filter(|e| e.xid != new.xid())
            .peekable();
        let mut released = Vec::new();
        let mut kept_eligible = false;
        let mut valid = true;
        for entry in &previous.main_queue {
            let eligible = eligible(entry);
            if remaining.next_if_eq(&entry).is_some() {
                valid &= !eligible || matches!(release, MainQueueRelease::Mount { .. });
                kept_eligible |= eligible;
            } else {
                let allowed = eligible && !kept_eligible;
                valid &= allowed;
                if allowed {
                    released.push((entry.start, entry.len));
                }
            }
        }
        let released = merge(released);
        if !valid
            || remaining.next().is_some()
            || candidate.main_queue.iter().any(|e| {
                e.len == 0
                    || e.start
                        .checked_add(e.len)
                        .is_none_or(|end| end > new.block_count())
            })
            || !intersect(&retired, &released).is_empty()
        {
            findings.add(
                Invariant::Queues,
                None,
                None,
                "main free queue differs from the expected releases and new entries".into(),
            );
        }

        let allocation = Self {
            ordinary,
            retired,
            released,
        };
        check_chunks(old, new, &previous, &candidate, &allocation, findings);
        Some(allocation)
    }
}

fn check_pool(
    old: &Container,
    new: &Container,
    before: &space::Pool,
    after: &space::Pool,
    taken: &BTreeSet<u64>,
    findings: &mut Findings,
) {
    if after.bitmap != before.next_bitmap {
        findings.add(
            Invariant::Allocation,
            after.bitmap.first().copied(),
            None,
            "pool bitmap blocks are outside their next slots".into(),
        );
    }
    let queued_now = merge(
        after
            .queue
            .iter()
            .filter(|e| e.xid == new.xid())
            .map(|e| (e.start, e.len)),
    );
    let obsolete = merge(before.live.difference(&after.live).map(|&b| (b, 1)));
    let kept = after
        .queue
        .iter()
        .filter(|e| e.xid != new.xid())
        .collect::<Vec<_>>();
    let released = before.queue.len().saturating_sub(kept.len());
    if queued_now != obsolete || !before.queue.iter().skip(released).eq(kept) {
        findings.add(
            Invariant::Queues,
            None,
            None,
            "pool queue did not retain its suffix or queue precisely the retired pool blocks"
                .into(),
        );
    }
    let mut available = before.free;
    for entry in before.queue.iter().take(released) {
        if new.xid().saturating_sub(entry.xid) < 2 || taken.len() as u64 <= available {
            findings.add(
                Invariant::Queues,
                Some(entry.start),
                None,
                "pool extent was released before it was eligible or needed".into(),
            );
        }
        available = available.saturating_add(entry.len);
    }
    if taken.len() as u64 > available {
        findings.add(
            Invariant::Allocation,
            None,
            None,
            "pool writes exceed the free and eligible released blocks".into(),
        );
    }
    let unchanged = merge(before.live.intersection(&after.live).map(|&b| (b, 1)));
    let kept_blocks = merge(
        after
            .queue
            .iter()
            .filter(|e| e.xid <= old.xid())
            .map(|e| (e.start, e.len)),
    );
    if taken.iter().any(|&b| {
        !intersect(&[(b, 1)], &unchanged).is_empty()
            || !intersect(&[(b, 1)], &kept_blocks).is_empty()
    }) {
        findings.add(
            Invariant::Allocation,
            None,
            None,
            "pool writes include a block still in use or queued".into(),
        );
    }
}

fn check_chunks(
    old: &Container,
    new: &Container,
    before: &space::Space,
    after: &space::Space,
    allocation: &Allocation,
    findings: &mut Findings,
) {
    let mut gained = Vec::new();
    let mut lost = Vec::new();
    let mut unallocated_retirements = Vec::new();
    if before.chunks.len() != after.chunks.len() {
        findings.add(
            Invariant::Counts,
            None,
            None,
            "number of chunks changed".into(),
        );
    }
    for (was, now) in before.chunks.iter().zip(&after.chunks) {
        let range = [(
            now.addr.get(),
            u64::from(now.block_count.get() & CI_COUNT_MASK),
        )];
        let retires_here = intersect(&allocation.retired, &range);
        if was.as_bytes() == now.as_bytes() && retires_here.is_empty() {
            continue;
        }
        if was.addr != now.addr
            || was.block_count != now.block_count
            || (was.as_bytes() != now.as_bytes()
                && (now.xid.get() != new.xid() || was.bitmap_addr == now.bitmap_addr))
        {
            findings.add(
                Invariant::Counts,
                Some(now.addr.get()),
                None,
                "changed chunk has invalid geometry, xid or bitmap address".into(),
            );
        }
        let was = bitmap(old, was, findings);
        let now = bitmap(new, now, findings);
        unallocated_retirements.extend(subtract(&retires_here, &was));
        gained.extend(subtract(&now, &was));
        lost.extend(subtract(&was, &now));
    }
    if merge(gained) != allocation.ordinary
        || merge(lost) != allocation.released
        || before
            .free_count
            .checked_sub(count(&allocation.ordinary))
            .and_then(|free| free.checked_add(count(&allocation.released)))
            != Some(after.free_count)
    {
        findings.add(
            Invariant::Allocation,
            None,
            None,
            "bitmap changes disagree with ordinary writes or eligible main-queue releases".into(),
        );
    }
    if let Some((addr, _)) = unallocated_retirements.first() {
        findings.add(
            Invariant::Queues,
            Some(*addr),
            None,
            "newly queued block was free in the committed bitmap".into(),
        );
    }
    let bitmaps = after
        .chunks
        .iter()
        .map(|c| c.bitmap_addr.get())
        .collect::<BTreeSet<_>>();
    for addr in after
        .pool
        .live
        .difference(&before.pool.live)
        .filter(|b| !bitmaps.contains(b))
    {
        let object = new
            .blocks()
            .read_object(*addr, "new chunk-info object")
            .ok();
        let header = object
            .as_ref()
            .and_then(|b| parse::<ObjHeader>(b, "", *addr).ok());
        if header.is_none_or(|h| {
            h.xid.get() != new.xid()
                || !matches!(h.kind(), TYPE_CHUNK_INFO_BLOCK | TYPE_CIB_ADDR_BLOCK)
        }) {
            findings.add(
                Invariant::Objects,
                Some(*addr),
                None,
                "new chunk-info object has the wrong xid or type".into(),
            );
        }
    }
}

fn bitmap(container: &Container, chunk: &ChunkInfo, findings: &mut Findings) -> Runs {
    let addr = chunk.bitmap_addr.get();
    let blocks = u64::from(chunk.block_count.get() & CI_COUNT_MASK);
    let mut allocated = Vec::new();
    let mut set = 0;
    if addr != 0 {
        match container
            .blocks()
            .read(addr, container.block_size() as usize, "chunk bitmap")
        {
            Ok(bytes) if blocks <= (bytes.len() as u64).saturating_mul(8) => {
                set = space::runs(&bytes, blocks, chunk.addr.get(), &mut allocated);
            }
            Ok(_) => findings.add(
                Invariant::Counts,
                Some(addr),
                None,
                "chunk bitmap too small".into(),
            ),
            Err(err) => findings.add(
                Invariant::Objects,
                Some(addr),
                None,
                format!("chunk bitmap: {err}"),
            ),
        }
    }
    if blocks.checked_sub(set) != Some(u64::from(chunk.free_count.get() & CI_COUNT_MASK)) {
        findings.add(
            Invariant::Counts,
            Some(addr),
            None,
            "chunk free count disagrees with its bitmap".into(),
        );
    }
    allocated
}
