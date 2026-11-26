use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rayon::prelude::*;
use russet_core::{BlockDevice, MemDevice, VolumeKey};
use russet_model::{Errno, Model, Op};

use super::judge::Promise;
use super::states::Scratch;
use super::{CrashPoint, Judge, Verdict, states};
use crate::device::{Log, Op as DeviceOp, RecordingDevice};

#[derive(Debug)]
pub struct Failure {
    pub index: usize,
    pub point: CrashPoint,
    pub verdict: Verdict,
}

#[derive(Debug, Default)]
pub struct RunReport {
    pub before: usize,
    pub after: usize,
    pub both: usize,
    pub failed: usize,
    pub lost_sync: usize,
    /// States in which a forbidden marker, written as plaintext, was found.
    pub plaintext: usize,
    /// The earliest failure in generator order, independent of worker scheduling.
    pub first_failure: Option<Failure>,
}

impl RunReport {
    pub fn total(&self) -> usize {
        self.before
            .saturating_add(self.after)
            .saturating_add(self.both)
            .saturating_add(self.failed)
    }

    fn record(&mut self, index: usize, point: &CrashPoint, verdict: Verdict) {
        match verdict {
            Verdict::Before => self.before = self.before.saturating_add(1),
            Verdict::After => self.after = self.after.saturating_add(1),
            Verdict::Both => self.both = self.both.saturating_add(1),
            verdict => {
                self.failed = self.failed.saturating_add(1);
                if matches!(verdict, Verdict::LostSync { .. }) {
                    self.lost_sync = self.lost_sync.saturating_add(1);
                }
                if matches!(verdict, Verdict::Plaintext { .. }) {
                    self.plaintext = self.plaintext.saturating_add(1);
                }
                if self.first_failure.as_ref().is_none_or(|f| index < f.index) {
                    self.first_failure = Some(Failure {
                        index,
                        point: point.clone(),
                        verdict,
                    });
                }
            }
        }
    }

    fn combine(mut self, other: Self) -> Self {
        self.before = self.before.saturating_add(other.before);
        self.after = self.after.saturating_add(other.after);
        self.both = self.both.saturating_add(other.both);
        self.failed = self.failed.saturating_add(other.failed);
        self.lost_sync = self.lost_sync.saturating_add(other.lost_sync);
        self.plaintext = self.plaintext.saturating_add(other.plaintext);
        if let Some(first) = other.first_failure
            && self
                .first_failure
                .as_ref()
                .is_none_or(|f| first.index < f.index)
        {
            self.first_failure = Some(first);
        }
        self
    }
}

/// Executes one candidate commit's workload on a recording copy of the initial image.
/// The adapter reports each operation's actual result and calls `mark_synced` at each
/// successful fsync return using its zero-based workload position. The caller supplies
/// one log and model pair per commit when a larger workload spans transactions.
pub fn run(
    start_image: &[u8],
    before: &Model,
    workload: &[Op],
    keys: &[(usize, VolumeKey)],
    execute: impl FnOnce(
        Arc<RecordingDevice<MemDevice>>,
        &[Op],
    ) -> Result<Vec<Result<(), Errno>>, String>,
) -> Result<(Log, RunReport), String> {
    let model = Workload::new(before, workload)?;
    let recording = Arc::new(RecordingDevice::new(MemDevice::new(start_image)));
    let results = execute(Arc::clone(&recording), workload)?;
    if results.len() != model.results.len() {
        return Err(format!(
            "the adapter returned {} results for {} workload operations",
            results.len(),
            workload.len()
        ));
    }
    for (i, (actual, expected)) in results.iter().zip(&model.results).enumerate() {
        if actual != expected {
            return Err(format!(
                "operation {i}: expected {expected:?}, got {actual:?}"
            ));
        }
    }
    let log = recording.log();
    drop(recording);
    let report = model.judge(&log, start_image, before, keys, &[])?;
    Ok((log, report))
}

/// Judges a previously recorded candidate commit, including every fsync return
/// in its log. A marker must name a successful fsync in the supplied workload.
pub fn judge_log(
    log: &Log,
    start_image: &[u8],
    before: &Model,
    workload: &[Op],
    keys: &[(usize, VolumeKey)],
) -> Result<RunReport, String> {
    judge_log_forbidding(log, start_image, before, workload, keys, &[])
}

/// `judge_log`, also failing every state whose bytes hold one of `forbidden`: markers the
/// workload wrote as plaintext, which an encrypted volume must never show. Only what a
/// state wrote is searched, widened by a marker's length on each side, so the start
/// image must hold none; each later piece of a workload starts from a state of the one
/// before, which was searched.
pub fn judge_log_forbidding(
    log: &Log,
    start_image: &[u8],
    before: &Model,
    workload: &[Op],
    keys: &[(usize, VolumeKey)],
    forbidden: &[Vec<u8>],
) -> Result<RunReport, String> {
    Workload::new(before, workload)?.judge(log, start_image, before, keys, forbidden)
}

/// The offset of the first of `markers` in `device` within `ranges`, each widened by the
/// longest marker less one byte on either side.
fn find_marker(
    device: &MemDevice,
    ranges: &[(u64, usize)],
    markers: &[memchr::memmem::Finder<'_>],
) -> Option<u64> {
    let widen = markers
        .iter()
        .map(|m| m.needle().len())
        .max()?
        .saturating_sub(1) as u64;
    let mut window = Vec::new();
    ranges.iter().find_map(|&(offset, len)| {
        let start = offset.saturating_sub(widen);
        let end = offset
            .saturating_add(len as u64)
            .saturating_add(widen)
            .min(device.len());
        window.resize(usize::try_from(end.saturating_sub(start)).ok()?, 0);
        device.read_at(start, &mut window).ok()?;
        markers
            .iter()
            .find_map(|m| m.find(&window))
            .map(|at| start.saturating_add(at as u64))
    })
}

struct Workload {
    after: Model,
    results: Vec<Result<(), Errno>>,
    promises: BTreeMap<u64, Promise>,
}

impl Workload {
    fn new(before: &Model, workload: &[Op]) -> Result<Self, String> {
        let mut after = before.clone();
        let mut results = Vec::with_capacity(workload.len());
        let mut promises = BTreeMap::new();
        for (i, op) in workload.iter().enumerate() {
            let result = after.apply(op);
            if let Op::Fsync { path } = op
                && result.is_ok()
            {
                let promise = Promise::new(&after, path)
                    .ok_or_else(|| format!("operation {i}: cannot model fsync of {path}"))?;
                promises.insert(i as u64, promise);
            }
            results.push(result);
        }
        Ok(Self {
            after,
            results,
            promises,
        })
    }

    fn validate_markers(&self, log: &Log) -> Result<(), String> {
        let mut returned = BTreeSet::new();
        for item in &log.ops {
            if let DeviceOp::Synced { op } = item {
                if !self.promises.contains_key(op) {
                    return Err(format!(
                        "operation {op}: fsync marker without a successful fsync"
                    ));
                }
                if !returned.insert(*op) {
                    return Err(format!("operation {op}: duplicate fsync marker"));
                }
            }
        }
        if let Some(op) = self.promises.keys().find(|op| !returned.contains(op)) {
            return Err(format!(
                "operation {op}: successful fsync has no return marker"
            ));
        }
        Ok(())
    }

    fn judge(
        &self,
        log: &Log,
        start_image: &[u8],
        before: &Model,
        keys: &[(usize, VolumeKey)],
        forbidden: &[Vec<u8>],
    ) -> Result<RunReport, String> {
        self.validate_markers(log)?;
        let judge = Judge::new(before, &self.after).with_keys(keys);
        let finders: Vec<_> = forbidden
            .iter()
            .filter(|m| !m.is_empty())
            .map(memchr::memmem::Finder::new)
            .collect();
        let report = states(log, start_image)
            .enumerate()
            .par_bridge()
            .map_init(
                || Scratch::new(start_image),
                |scratch, (index, state)| {
                    // A later return for the same path replaces its earlier promise.
                    let promises: BTreeMap<_, _> = state
                        .synced()
                        .filter_map(|op| self.promises.get(&op).map(|p| (p.path.as_str(), p)))
                        .collect();
                    let device = scratch.materialize(&state);
                    let leaked = match (&device, finders.is_empty()) {
                        (Ok(device), false) => find_marker(device, &state.written(), &finders),
                        _ => None,
                    };
                    let verdict = match leaked {
                        Some(offset) => Verdict::Plaintext { offset },
                        None => judge.judge_device(device, promises.into_values()),
                    };
                    (index, state, verdict)
                },
            )
            .fold(RunReport::default, |mut report, (index, state, verdict)| {
                report.record(index, state.point(), verdict);
                report
            })
            .reduce(RunReport::default, RunReport::combine);
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russet_core::names::NameRule;
    use russet_model::Step;

    #[test]
    fn runner_validates_operation_results_and_return_markers() {
        let before = Model::new(NameRule::CaseInsensitive, Step::A);
        let path = "new".to_owned();
        let workload = [
            Op::Create {
                path: path.clone(),
                mode: 0o644,
            },
            Op::Fsync { path },
        ];
        let missing = run(&[], &before, &workload, &[], |_, _| {
            Ok(vec![Ok(()), Ok(())])
        });
        assert!(missing.unwrap_err().contains("operation 1"));
        let unexpected = run(&[], &before, &workload, &[], |dev, _| {
            dev.mark_synced(0);
            Ok(vec![Ok(()), Ok(())])
        });
        assert!(unexpected.unwrap_err().contains("operation 0"));
        let wrong_result = run(&[], &before, &workload, &[], |_, _| {
            Ok(vec![Err(Errno::EEXIST), Ok(())])
        });
        assert!(wrong_result.unwrap_err().contains("EEXIST"));
    }
}
