//! The release order of one recorded session, proved over its whole log and so for every
//! crash state drawn from it (#82): each block a transaction writes is free and unqueued
//! in the checkpoint before it, which is durable by then, so the checkpoint that freed
//! the block is too; each block leaves the main queue no earlier than two transactions
//! after the one that freed it (F+2); and the starting checkpoint's metadata is neither
//! written nor released during the session. File data a transaction retires may be
//! reused from F+2 (#168).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use russet_core::check::{Allocation, allocation};
use russet_core::{Container, MemDevice, VolumeKey, gpt};

use crate::device::{Log, Op};

/// What `release_order` found in one log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseReport {
    /// Checkpoints the log published.
    pub commits: u64,
    /// Blocks that left the main queue.
    pub released: u64,
    /// Blocks written that a checkpoint of the session had queued: released and reused.
    pub reused: u64,
    /// Each breach of the order, in words.
    pub breaches: Vec<String>,
}

impl ReleaseReport {
    pub fn combine(mut self, other: Self) -> Self {
        self.commits = self.commits.saturating_add(other.commits);
        self.released = self.released.saturating_add(other.released);
        self.reused = self.reused.saturating_add(other.reused);
        self.breaches.extend(other.breaches);
        self
    }
}

/// Replays `log` on `start_image` and checks every checkpoint it publishes, found by
/// opening the container after each flush, against the one before it. `keys` unlock
/// encrypted volumes, whose trees the metadata includes.
pub fn release_order(
    log: &Log,
    start_image: &[u8],
    keys: &[(usize, VolumeKey)],
) -> Result<ReleaseReport, String> {
    let device = Arc::new(MemDevice::new(start_image));
    let base = gpt::apfs_partition_range(device.as_ref())
        .map_err(|e| e.to_string())?
        .map_or(0, |range| range.start);
    let open = || -> Result<(u64, u64, Allocation), String> {
        let container = Container::open(device.clone()).map_err(|e| e.to_string())?;
        let allocation = allocation(&container, keys).ok_or("the space manager cannot be read")?;
        Ok((
            container.xid(),
            u64::from(container.block_size()),
            allocation,
        ))
    };
    let (mut xid, block_size, mut before) = open()?;
    let pinned = Runs::new(&before.metadata);
    let mut report = ReleaseReport::default();
    // Every block a checkpoint of the session has queued, with the xid that freed it.
    let mut freed: BTreeMap<u64, u64> = BTreeMap::new();
    note_queued(&mut freed, &before);
    let mut written = BTreeSet::new();
    for op in &log.ops {
        op.apply(device.as_ref()).map_err(|e| e.to_string())?;
        match op {
            Op::Write { offset, data } => {
                let Some(first) = offset.saturating_sub(base).checked_div(block_size) else {
                    return Err("a block size of zero".into());
                };
                let count = (data.len() as u64).div_ceil(block_size);
                written.extend(first..first.saturating_add(count));
            }
            Op::Flush => {
                let (now, _, after) = open()?;
                if now == xid {
                    continue;
                }
                report.commits = report.commits.saturating_add(1);
                check_writes(&mut report, now, xid, &before, &pinned, &freed, &written);
                check_releases(&mut report, now, &before, &after, &pinned);
                note_queued(&mut freed, &after);
                written.clear();
                (xid, before) = (now, after);
            }
            Op::Synced { .. } => {}
        }
    }
    // Writes after the last checkpoint, as a crash would leave them, keep to it too.
    check_writes(
        &mut report,
        xid.saturating_add(1),
        xid,
        &before,
        &pinned,
        &freed,
        &written,
    );
    Ok(report)
}

/// Each block `writer` wrote must be free and unqueued in the durable checkpoint `xid`,
/// and none may hold the starting checkpoint's metadata.
fn check_writes(
    report: &mut ReleaseReport,
    writer: u64,
    xid: u64,
    before: &Allocation,
    pinned: &Runs,
    freed: &BTreeMap<u64, u64>,
    written: &BTreeSet<u64>,
) {
    let fixed = Runs::new(&before.fixed);
    let allocated = Runs::new(&before.allocated);
    let queued = Runs::queued(&before.queued);
    for &block in written.iter().filter(|&&b| !fixed.contains(b)) {
        let mut breach = |why: String| {
            report
                .breaches
                .push(format!("transaction {writer} wrote block {block}, {why}"));
        };
        if allocated.contains(block) {
            breach(format!("which checkpoint {xid} allocates"));
        } else if queued.contains(block) {
            breach(format!("which checkpoint {xid} still queues"));
        }
        if pinned.contains(block) {
            breach("which holds the starting checkpoint's metadata".into());
        }
        if freed.contains_key(&block) {
            report.reused = report.reused.saturating_add(1);
        }
    }
}

/// Each block that left the main queue in checkpoint `now` must have been freed by
/// transaction `now - 2` or earlier, and must not hold the starting checkpoint's metadata.
fn check_releases(
    report: &mut ReleaseReport,
    now: u64,
    before: &Allocation,
    after: &Allocation,
    pinned: &Runs,
) {
    let still = Runs::queued(&after.queued);
    for &(freed_in, start, len) in &before.queued {
        for block in (start..start.saturating_add(len)).filter(|&b| !still.contains(b)) {
            report.released = report.released.saturating_add(1);
            if now < freed_in.saturating_add(2) {
                report.breaches.push(format!(
                    "transaction {now} released block {block}, which transaction {freed_in} freed"
                ));
            }
            if pinned.contains(block) {
                report.breaches.push(format!(
                    "transaction {now} released block {block} of the starting checkpoint's metadata"
                ));
            }
        }
    }
}

fn note_queued(freed: &mut BTreeMap<u64, u64>, allocation: &Allocation) {
    for &(xid, start, len) in &allocation.queued {
        freed.extend((start..start.saturating_add(len)).map(|b| (b, xid)));
    }
}

/// Disjoint runs of blocks, for membership tests: each run's end by its first block.
struct Runs(BTreeMap<u64, u64>);

impl Runs {
    fn new(runs: &[(u64, u64)]) -> Self {
        Self(
            runs.iter()
                .map(|&(start, len)| (start, start.saturating_add(len)))
                .collect(),
        )
    }

    fn queued(entries: &[(u64, u64, u64)]) -> Self {
        Self(
            entries
                .iter()
                .map(|&(_, start, len)| (start, start.saturating_add(len)))
                .collect(),
        )
    }

    fn contains(&self, block: u64) -> bool {
        self.0
            .range(..=block)
            .next_back()
            .is_some_and(|(_, &end)| block < end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A checkpoint that allocates 100..110, queues 200..202 freed in transaction 10, has
    /// its fixed areas at 0..4 and its metadata at 100..102.
    fn checkpoint() -> Allocation {
        Allocation {
            allocated: vec![(0, 4), (100, 10), (200, 2)],
            queued: vec![(10, 200, 2)],
            fixed: vec![(0, 4)],
            metadata: vec![(100, 2)],
        }
    }

    fn writes(blocks: &[u64]) -> Vec<String> {
        let before = checkpoint();
        let pinned = Runs::new(&before.metadata);
        let mut report = ReleaseReport::default();
        let written = blocks.iter().copied().collect();
        check_writes(
            &mut report,
            12,
            11,
            &before,
            &pinned,
            &BTreeMap::new(),
            &written,
        );
        report.breaches
    }

    #[test]
    fn a_transaction_writes_only_free_unqueued_blocks_and_the_fixed_areas() {
        assert!(writes(&[1, 2, 150, 202]).is_empty());
        assert_eq!(
            writes(&[105]),
            ["transaction 12 wrote block 105, which checkpoint 11 allocates"]
        );
        assert_eq!(
            writes(&[201]),
            ["transaction 12 wrote block 201, which checkpoint 11 allocates"]
        );
        let mut unqueued_but_marked = checkpoint();
        unqueued_but_marked.allocated.pop();
        let pinned = Runs::new(&[]);
        let mut report = ReleaseReport::default();
        check_writes(
            &mut report,
            12,
            11,
            &unqueued_but_marked,
            &pinned,
            &BTreeMap::new(),
            &BTreeSet::from([200]),
        );
        assert_eq!(
            report.breaches,
            ["transaction 12 wrote block 200, which checkpoint 11 still queues"]
        );
    }

    #[test]
    fn the_starting_checkpoints_metadata_stays_pinned() {
        let breaches = writes(&[101]);
        assert_eq!(
            breaches.last().map(String::as_str),
            Some("transaction 12 wrote block 101, which holds the starting checkpoint's metadata")
        );
        let mut before = checkpoint();
        before.queued.push((11, 100, 1));
        let mut report = ReleaseReport::default();
        check_releases(
            &mut report,
            14,
            &before,
            &checkpoint(),
            &Runs::new(&before.metadata),
        );
        assert_eq!(
            report.breaches,
            ["transaction 14 released block 100 of the starting checkpoint's metadata"]
        );
    }

    #[test]
    fn a_block_leaves_the_queue_from_f_plus_two() {
        let before = checkpoint();
        let after = Allocation {
            queued: Vec::new(),
            ..checkpoint()
        };
        let released = |now| {
            let mut report = ReleaseReport::default();
            check_releases(&mut report, now, &before, &after, &Runs::new(&[]));
            report
        };
        assert_eq!(
            released(11).breaches,
            [
                "transaction 11 released block 200, which transaction 10 freed",
                "transaction 11 released block 201, which transaction 10 freed",
            ]
        );
        let report = released(12);
        assert!(report.breaches.is_empty());
        assert_eq!(report.released, 2);
    }
}
