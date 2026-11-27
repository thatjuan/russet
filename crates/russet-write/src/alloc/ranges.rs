use std::collections::BTreeMap;
use std::ops::Range;

use super::{Error, add};

/// A set of disjoint block runs. Ends are exclusive, and touching runs coalesce.
#[derive(Clone, Debug, Default)]
pub(super) struct Runs {
    ends: BTreeMap<u64, u64>,
    count: u64,
}

impl Runs {
    pub fn iter(&self) -> impl Iterator<Item = Range<u64>> + '_ {
        self.ends.iter().map(|(&start, &end)| start..end)
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    pub fn block_count(&self) -> u64 {
        self.count
    }

    /// Recounts the runs independently of the number maintained by insert/remove.
    pub fn total(&self) -> Result<u64, Error> {
        let total = self
            .iter()
            .map(|r| r.end.saturating_sub(r.start))
            .try_fold(0, add)?;
        if total != self.count {
            return Err(Error::Corrupt("run count mismatch"));
        }
        Ok(total)
    }

    pub fn overlaps(&self, range: &Range<u64>) -> bool {
        self.ends
            .range(..range.end)
            .next_back()
            .is_some_and(|(_, &end)| end > range.start)
    }

    pub fn contains(&self, block: u64) -> bool {
        self.ends
            .range(..=block)
            .next_back()
            .is_some_and(|(_, &end)| block < end)
    }

    pub fn covers(&self, range: &Range<u64>) -> bool {
        !range.is_empty()
            && self
                .ends
                .range(..=range.start)
                .next_back()
                .is_some_and(|(_, &end)| end >= range.end)
    }

    pub fn insert(&mut self, mut range: Range<u64>) -> Result<(), Error> {
        if range.is_empty() || self.overlaps(&range) {
            return Err(Error::Corrupt("empty or overlapping block runs"));
        }
        let count = add(self.count, range.end.saturating_sub(range.start))?;
        if let Some((&start, &end)) = self.ends.range(..range.start).next_back()
            && end == range.start
        {
            self.ends.remove(&start);
            range.start = start;
        }
        if let Some(end) = self.ends.remove(&range.end) {
            range.end = end;
        }
        self.ends.insert(range.start, range.end);
        self.count = count;
        Ok(())
    }

    pub fn remove(&mut self, range: Range<u64>) -> Result<(), Error> {
        let (&start, &end) = self
            .ends
            .range(..=range.start)
            .next_back()
            .filter(|(_, end)| range.end <= **end && !range.is_empty())
            .ok_or(Error::Corrupt("run is not free"))?;
        let count = self
            .count
            .checked_sub(range.end.saturating_sub(range.start))
            .ok_or(Error::Corrupt("run count underflow"))?;
        self.ends.remove(&start);
        if start < range.start {
            self.ends.insert(start, range.start);
        }
        if range.end < end {
            self.ends.insert(range.end, end);
        }
        self.count = count;
        Ok(())
    }

    pub fn intersections(&self, range: Range<u64>) -> impl Iterator<Item = Range<u64>> + '_ {
        let lower = self
            .ends
            .range(..=range.start)
            .next_back()
            .map_or(range.start, |(&key, _)| key);
        self.ends
            .range(lower..range.end)
            .filter_map(move |(&start, &end)| {
                let within = start.max(range.start)..end.min(range.end);
                (!within.is_empty()).then_some(within)
            })
    }

    pub fn find(&self, blocks: u64, hint: Option<u64>) -> Option<Range<u64>> {
        let fit = |start: u64, end: u64| {
            start
                .checked_add(blocks)
                .filter(|&stop| stop <= end)
                .map(|stop| start..stop)
        };
        if let Some(hint) = hint {
            if let Some(run) = self
                .ends
                .range(..=hint)
                .next_back()
                .and_then(|(_, &end)| fit(hint, end))
            {
                return Some(run);
            }
            if let Some(run) = self
                .ends
                .range(hint..)
                .find_map(|(&start, &end)| fit(start, end))
            {
                return Some(run);
            }
        }
        self.ends.iter().find_map(|(&start, &end)| fit(start, end))
    }

    /// Like `find`, but takes a fragment when no run can satisfy the whole request.
    pub fn find_fragment(&self, blocks: u64, hint: Option<u64>) -> Option<Range<u64>> {
        self.find(blocks, hint).or_else(|| {
            let start = self.find(1, hint)?.start;
            let (&base, &end) = self.ends.range(..=start).next_back()?;
            Some(start.max(base)..end.min(start.saturating_add(blocks)))
        })
    }

    /// Find the free run clipped to an allowed range. The ranges are in address order.
    pub fn find_in(
        &self,
        blocks: u64,
        hint: Option<u64>,
        allowed: &[Range<u64>],
    ) -> Option<Range<u64>> {
        let seek = |from| {
            allowed
                .iter()
                .map(|range| range.start.max(from)..range.end)
                .filter(|range| !range.is_empty())
                .flat_map(|range| self.intersections(range))
                .find(|run| run.end.saturating_sub(run.start) >= blocks)
        };
        hint.and_then(seek).or_else(|| seek(0))
    }
}

fn bit(index: u64) -> u8 {
    1u8.rotate_left((index % 8) as u32)
}

pub(super) fn get_bit(bytes: &[u8], index: u64) -> bool {
    usize::try_from(index / 8)
        .ok()
        .and_then(|i| bytes.get(i))
        .is_some_and(|b| *b & bit(index) != 0)
}

pub(super) fn set_bit(bytes: &mut [u8], index: u64, value: bool) -> Result<(), Error> {
    let b = usize::try_from(index / 8)
        .ok()
        .and_then(|i| bytes.get_mut(i))
        .ok_or(Error::Corrupt("block lies outside its bitmap"))?;
    if value {
        *b |= bit(index);
    } else {
        *b &= !bit(index);
    }
    Ok(())
}

pub(super) fn count_set(bytes: &[u8], bits: u64) -> Result<u64, Error> {
    let whole = usize::try_from(bits / 8).map_err(|_| Error::Corrupt("bitmap length"))?;
    let (head, tail) = bytes
        .split_at_checked(whole)
        .ok_or(Error::Corrupt("bitmap length"))?;
    let count = head
        .iter()
        .map(|b| u64::from(b.count_ones()))
        .try_fold(0, add)?;
    let rest = (bits % 8) as u32;
    if rest == 0 {
        return Ok(count);
    }
    let tail = *tail.first().ok_or(Error::Corrupt("bitmap tail"))?;
    let mask = u8::MAX >> (8u32.saturating_sub(rest));
    add(count, u64::from((tail & mask).count_ones()))
}
