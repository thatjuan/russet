use std::collections::HashSet;
use std::io;
use std::sync::Arc;

use russet_core::device::AlignedBuf;
use russet_core::{BlockDevice, MemDevice, WritableDevice};
use russet_model::content::{GOLDEN, splitmix64};

use crate::device::{Log, Op};

/// A write aligned to the device's 4 KiB I/O contract can still tear at 512-byte
/// physical sector boundaries. This also covers the boundaries on a 4 KiB disk.
const SECTOR: usize = 512;
const GARBAGE: u8 = 0xa5;
const EXHAUSTIVE: usize = 10;
const SAMPLES: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashPoint {
    /// Number of log operations that had completed at the crash, including markers.
    pub cut: usize,
    pub persistence: Persistence,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Persistence {
    Prefix,
    /// Indices of writes after the last completed flush, in their persistence order.
    Subset(Vec<usize>),
    /// All writes up to `write` (its index in the log), then `landed` bytes of it.
    /// Its remaining bytes are either left old or filled with garbage.
    Torn {
        write: usize,
        landed: usize,
        garbage: bool,
    },
}

/// A lazy recipe for one image. `point` and the original log identify it for replay.
pub struct CrashState<'a> {
    log: &'a Log,
    start_image: &'a [u8],
    durable: usize,
    point: CrashPoint,
}

impl CrashState<'_> {
    pub fn point(&self) -> &CrashPoint {
        &self.point
    }

    /// Workload positions whose fsync calls had returned by this point.
    pub fn synced(&self) -> impl Iterator<Item = u64> {
        self.log
            .ops
            .iter()
            .take(self.point.cut)
            .filter_map(|op| match op {
                Op::Synced { op } => Some(*op),
                _ => None,
            })
    }

    /// The byte ranges in which this state differs from the start image, at most: the
    /// writes it holds, whole or torn.
    pub fn written(&self) -> Vec<(u64, usize)> {
        let write = |i: usize| match self.log.ops.get(i) {
            Some(Op::Write { offset, data }) => Some((*offset, data.len())),
            _ => None,
        };
        let upto = |n: usize| (0..n).filter_map(write).collect::<Vec<_>>();
        match &self.point.persistence {
            Persistence::Prefix => upto(self.point.cut),
            Persistence::Subset(writes) => {
                let mut out = upto(self.durable);
                out.extend(writes.iter().filter_map(|&i| write(i)));
                out
            }
            Persistence::Torn { write: torn, .. } => {
                let mut out = upto(*torn);
                out.extend(write(*torn));
                out
            }
        }
    }

    pub fn materialize(&self) -> io::Result<Arc<MemDevice>> {
        Scratch::new(self.start_image).materialize(self)
    }
}

/// Produces every ordered prefix, subsets of unflushed writes in a seeded order, and
/// one tear per sector boundary plus one with a garbage tail. Subsets are generated
/// before each flush, at each fsync return, and at the end. An earlier subset with
/// the same promises is possible at the later cut by omitting the later writes.
/// The explicit prefixes include both sides of every flush and fsync return.
pub fn states<'a>(log: &'a Log, start_image: &'a [u8]) -> impl Iterator<Item = CrashState<'a>> {
    let mut durable = 0;
    let mut pending = Vec::new();
    (0..=log.ops.len()).flat_map(move |cut| {
        let previous = cut.checked_sub(1).and_then(|i| log.ops.get(i));
        let state = |persistence| CrashState {
            log,
            start_image,
            durable,
            point: CrashPoint { cut, persistence },
        };
        let mut variants = vec![state(Persistence::Prefix)];
        match previous {
            Some(Op::Flush) => {
                durable = cut;
                pending.clear();
            }
            Some(Op::Write { data, .. }) => {
                let write = cut.saturating_sub(1);
                pending.push((write, data.len()));
                variants.extend(tears(write, data.len()).map(state));
            }
            Some(Op::Synced { .. }) => {
                for &(write, len) in &pending {
                    variants.extend(tears(write, len).map(state));
                }
            }
            None => {}
        }
        let returned = matches!(previous, Some(Op::Synced { .. }));
        let end_of_epoch = matches!(log.ops.get(cut), Some(Op::Flush) | None);
        if !pending.is_empty() && (returned || end_of_epoch) {
            variants.extend(
                subsets(&pending, cut as u64)
                    .into_iter()
                    .map(|writes| CrashState {
                        log,
                        start_image,
                        durable,
                        point: CrashPoint {
                            cut,
                            persistence: Persistence::Subset(writes),
                        },
                    }),
            );
        }
        variants
    })
}

fn tears(write: usize, len: usize) -> impl Iterator<Item = Persistence> {
    (SECTOR..len)
        .step_by(SECTOR)
        .map(move |landed| Persistence::Torn {
            write,
            landed,
            garbage: false,
        })
        .chain((len > SECTOR).then_some(Persistence::Torn {
            write,
            landed: SECTOR,
            garbage: true,
        }))
}

fn subsets(pending: &[(usize, usize)], seed: u64) -> Vec<Vec<usize>> {
    let mut seed = seed;
    let mut next = || {
        let value = splitmix64(seed);
        seed = seed.wrapping_add(GOLDEN);
        value
    };
    let mut subsets = if pending.len() <= EXHAUSTIVE {
        (0..(1u16 << pending.len()))
            .map(|mask| {
                pending
                    .iter()
                    .enumerate()
                    .filter_map(|(bit, &(write, _))| (mask & (1 << bit) != 0).then_some(write))
                    .collect()
            })
            .collect::<Vec<Vec<usize>>>()
    } else {
        // Dropping every pending write is especially important after an fsync
        // marker. Keep both extremes in every sample, even for very long epochs.
        let all = pending.iter().map(|&(write, _)| write).collect::<Vec<_>>();
        let mut unique = HashSet::from([Vec::new(), all.clone()]);
        let mut subsets = vec![Vec::new(), all];
        while subsets.len() < SAMPLES {
            let mut bits = 0;
            let writes: Vec<_> = pending
                .iter()
                .enumerate()
                .filter_map(|(i, &(write, _))| {
                    if i.is_multiple_of(u64::BITS as usize) {
                        bits = next();
                    }
                    let keep = bits & 1 != 0;
                    bits >>= 1;
                    keep.then_some(write)
                })
                .collect();
            if unique.insert(writes.clone()) {
                subsets.push(writes);
            }
        }
        subsets
    };
    for writes in &mut subsets {
        for end in (1..writes.len()).rev() {
            let count = end.saturating_add(1);
            let index = next().checked_rem(count as u64).unwrap_or_default();
            writes.swap(end, index as usize);
        }
    }
    subsets
}

/// Each worker copies the start image once and restores only ranges it wrote between
/// states. The reader and all its caches are dropped before a worker does that.
pub(super) struct Scratch<'a> {
    image: &'a [u8],
    device: Arc<MemDevice>,
    touched: Vec<(u64, usize)>,
}

impl<'a> Scratch<'a> {
    pub(super) fn new(image: &'a [u8]) -> Self {
        Self {
            image,
            device: Arc::new(MemDevice::new(image)),
            touched: Vec::new(),
        }
    }

    pub(super) fn materialize(&mut self, state: &CrashState<'_>) -> io::Result<Arc<MemDevice>> {
        for (offset, len) in self.touched.drain(..) {
            let start = usize::try_from(offset).map_err(io::Error::other)?;
            let old = start
                .checked_add(len)
                .and_then(|end| self.image.get(start..end))
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            let mut buf = AlignedBuf::zeroed(len);
            buf.copy_from_slice(old);
            self.device.write_at(offset, &buf)?;
        }
        let prefix = match &state.point.persistence {
            Persistence::Prefix => state.point.cut,
            Persistence::Subset(_) => state.durable,
            Persistence::Torn { write, .. } => *write,
        };
        for op in state.log.ops.iter().take(prefix) {
            self.apply(op)?;
        }
        match &state.point.persistence {
            Persistence::Prefix => {}
            Persistence::Subset(writes) => {
                for &write in writes {
                    self.apply(state.log.ops.get(write).ok_or(io::ErrorKind::InvalidData)?)?;
                }
            }
            &Persistence::Torn {
                write,
                landed,
                garbage,
            } => {
                let Some(Op::Write { offset, data }) = state.log.ops.get(write) else {
                    return Err(io::ErrorKind::InvalidData.into());
                };
                // Write back through the normal aligned interface with the selected
                // prefix replaced. The old tail can include earlier writes to this range.
                let mut buf = AlignedBuf::zeroed(data.len());
                if garbage {
                    buf.fill(GARBAGE);
                } else {
                    self.device.read_at(*offset, &mut buf)?;
                }
                buf.get_mut(..landed)
                    .zip(data.get(..landed))
                    .ok_or(io::ErrorKind::InvalidData)
                    .map(|(dst, src)| dst.copy_from_slice(src))?;
                self.device.write_at(*offset, &buf)?;
                self.touched.push((*offset, data.len()));
            }
        }
        Ok(Arc::clone(&self.device))
    }

    fn apply(&mut self, op: &Op) -> io::Result<()> {
        op.apply(self.device.as_ref())?;
        if let Op::Write { offset, data } = op {
            self.touched.push((*offset, data.len()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russet_core::device::ALIGN;

    fn write(offset: usize, bytes: usize, value: u8) -> Op {
        Op::Write {
            offset: offset as u64,
            data: vec![value; bytes],
        }
    }

    #[test]
    fn flush_and_fsync_boundaries_preserve_the_right_bytes_and_promises() {
        let image = vec![0; 3 * ALIGN];
        let log = Log {
            ops: vec![
                write(0, ALIGN, 1),
                Op::Flush,
                write(ALIGN, ALIGN, 2),
                write(2 * ALIGN, ALIGN, 3),
                Op::Synced { op: 7 },
            ],
        };
        let points: Vec<_> = states(&log, &image).collect();
        let prefixes: Vec<_> = points
            .iter()
            .filter(|s| s.point.persistence == Persistence::Prefix)
            .map(|s| s.point.cut)
            .collect();
        assert_eq!(prefixes, (0..=5).collect::<Vec<_>>());
        let mut actual = Vec::new();
        let mut scratch = Scratch::new(&image);
        for state in points.iter().filter(|s| s.point.cut == 5) {
            assert_eq!(state.synced().collect::<Vec<_>>(), [7]);
            if let Persistence::Subset(_) = state.point.persistence {
                let b = scratch.materialize(state).unwrap().to_vec();
                assert_eq!(b[0], 1);
                actual.push((b[ALIGN], b[2 * ALIGN]));
            }
        }
        assert!(
            points
                .iter()
                .filter(|s| s.point.cut < 5)
                .all(|s| s.synced().count() == 0)
        );
        actual.sort();
        assert_eq!(actual, [(0, 0), (0, 3), (2, 0), (2, 3)]);
    }

    #[test]
    fn tears_preserve_the_previous_write_in_the_old_tail() {
        let image = vec![0; 2 * ALIGN];
        let log = Log {
            ops: vec![write(0, 2 * ALIGN, 1), write(0, 2 * ALIGN, 2)],
        };
        let mut landed_bytes = Vec::new();
        for state in states(&log, &image) {
            if let Persistence::Torn {
                write: 1,
                landed,
                garbage,
            } = state.point.persistence
            {
                let b = state.materialize().unwrap().to_vec();
                assert!(b[..landed].iter().all(|&b| b == 2));
                assert!(
                    b[landed..]
                        .iter()
                        .all(|&b| b == if garbage { GARBAGE } else { 1 })
                );
                landed_bytes.push((landed, garbage));
            }
        }
        let mut expected: Vec<_> = (SECTOR..2 * ALIGN)
            .step_by(SECTOR)
            .map(|b| (b, false))
            .collect();
        expected.push((SECTOR, true));
        assert_eq!(landed_bytes, expected);
    }

    #[test]
    fn large_intervals_get_two_hundred_distinct_seeded_subsets() {
        let pending: Vec<_> = (0..11).map(|i| (i, ALIGN)).collect();
        let sample = subsets(&pending, 42);
        assert_eq!(sample, subsets(&pending, 42));
        assert!(sample.iter().any(Vec::is_empty));
        assert!(sample.iter().any(|s| s.len() == 11));
        assert!(sample.iter().any(|s| !s.is_sorted()));
        let unique: HashSet<_> = sample
            .into_iter()
            .map(|mut s| {
                s.sort_unstable();
                s
            })
            .collect();
        assert_eq!(unique.len(), SAMPLES);
        assert_eq!(subsets(&pending[..10], 42).len(), 1024);
    }
}
