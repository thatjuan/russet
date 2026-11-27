use std::ops::Range;

use russet_core::ondisk::spaceman::{AllocationZones, MAX_ZONE_ID};
use zerocopy::IntoBytes;

use super::{Error, Runs};

/// Placement for a version 1 table on a single device. Only current ranges affect
/// placement; the original space-manager bytes carry the complete table forward.
#[derive(Clone)]
pub(super) struct Zones {
    by_size: [Option<Range<u64>>; MAX_ZONE_ID],
    // None keeps the original search path for an unzoned container.
    outside: Option<Vec<Range<u64>>>,
}

pub(crate) fn main_zones(bytes: &[u8], blocks: u64) -> Option<&AllocationZones> {
    let zones = AllocationZones::read(bytes)?;
    let [_, tier2] = &zones.devices;
    if tier2.as_bytes().iter().any(|&b| b != 0) {
        return None;
    }
    zones.validate([blocks, 0]).ok()?;
    Some(zones)
}

impl Zones {
    pub fn load(bytes: &[u8], blocks: u64) -> Result<Self, Error> {
        let zones = main_zones(bytes, blocks).ok_or(Error::Corrupt("allocation-zone table"))?;
        let mut by_size = [const { None }; MAX_ZONE_ID];
        let [main, _] = &zones.devices;
        for zone in main {
            let Some(index) = usize::from(zone.id.get()).checked_sub(1) else {
                continue;
            };
            let range = zone.current.start.get()..zone.current.end.get();
            if !range.is_empty()
                && let Some(slot) = by_size.get_mut(index)
            {
                *slot = Some(range);
            }
        }
        let mut sorted: Vec<_> = by_size.iter().flatten().collect();
        sorted.sort_unstable_by_key(|range| range.start);
        let outside = (!sorted.is_empty()).then(|| {
            let mut cursor = 0;
            let mut ranges = Vec::new();
            for range in sorted {
                if cursor < range.start {
                    ranges.push(cursor..range.start);
                }
                cursor = cursor.max(range.end);
            }
            if cursor < blocks {
                ranges.push(cursor..blocks);
            }
            ranges
        });
        Ok(Self { by_size, outside })
    }

    pub fn preferred(&self, free: &Runs, blocks: u64, hint: Option<u64>) -> Option<Range<u64>> {
        let index = usize::try_from(blocks.checked_sub(1)?).ok()?;
        let bounds = self.by_size.get(index)?.as_ref()?;
        let run = free.find_in(blocks, hint, std::slice::from_ref(bounds))?;
        Some(run.start..run.start.checked_add(blocks)?)
    }

    pub fn general(
        &self,
        free: &Runs,
        blocks: u64,
        hint: Option<u64>,
        fragment: bool,
    ) -> Option<Range<u64>> {
        let Some(outside) = self.outside.as_deref() else {
            return if fragment {
                free.find_fragment(blocks, hint)
            } else {
                free.find(blocks, hint)
            };
        };
        let run = free.find_in(blocks, hint, outside).or_else(|| {
            if fragment {
                free.find_in(1, hint, outside)
            } else {
                None
            }
        })?;
        Some(run.start..run.end.min(run.start.saturating_add(blocks)))
    }
}
