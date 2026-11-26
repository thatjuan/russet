use std::collections::{BTreeSet, VecDeque};

use russet_core::Container;
use russet_core::device::AlignedBuf;
use russet_core::ondisk::snapshot::SpacemanHead;
use russet_core::ondisk::spaceman::{SPACEMAN_TAIL_OFFSET, SpacemanTail};
use zerocopy::FromBytes;

use super::queue::{Queue, QueueSource};
use super::ranges::{Runs, count_set, get_bit, set_bit};
use super::space::{SpaceLayout, field, put};
use super::{Error, PoolWrite, add};

const NO_SLOT: u16 = u16::MAX;

/// Pool allocation uses the pool bitmap in the active ring slot. The main bitmap
/// marks the entire pool and ring as fixed allocations.
#[derive(Clone)]
pub(super) struct Pool {
    base: u64,
    blocks: u64,
    bitmap: AlignedBuf,
    live: BTreeSet<u64>,
    next_clear: u64,
    pub queue: Queue,
    ring: Ring,
}

impl Pool {
    pub fn load(
        container: &Container,
        sm: &[u8],
        head: &SpacemanHead,
        tail: &SpacemanTail,
        layout: &SpaceLayout,
        queue: Queue,
        live: BTreeSet<u64>,
    ) -> Result<Self, Error> {
        let blocks = head.ip_block_count.get();
        let size = container.block_size();
        if blocks == 0 || blocks > u64::from(size).saturating_mul(8) {
            return Err(Error::Corrupt(
                "internal pool bitmap does not cover its blocks",
            ));
        }
        let ring = Ring::load(sm, head, tail, layout, container.xid())?;
        let slot = add(ring.base, u64::from(ring.current))?;
        let bitmap = container
            .blocks()
            .read(slot, size as usize, "internal-pool bitmap")?;
        let pool = Self {
            base: head.ip_base.get(),
            blocks,
            bitmap,
            live,
            next_clear: 0,
            queue,
            ring,
        };
        pool.check()?;
        Ok(pool)
    }

    fn check(&self) -> Result<(), Error> {
        let end = add(self.base, self.blocks)?;
        let queued = self.queue.runs(end)?;
        if queued.iter().any(|r| r.start < self.base)
            || self
                .live
                .iter()
                .any(|&b| b < self.base || b >= end || queued.contains(b))
        {
            return Err(Error::Corrupt(
                "internal pool contains an invalid or overlapping live/queued run",
            ));
        }
        for index in 0..self.blocks {
            let block = add(self.base, index)?;
            let used = self.live.contains(&block) || queued.contains(block);
            if get_bit(&self.bitmap, index) != used {
                return Err(Error::Corrupt(
                    "internal-pool bits disagree with live and queued blocks",
                ));
            }
        }
        Ok(())
    }

    /// Clear blocks and blocks that can leave the pool queue at this xid.
    pub fn available_at(&self, xid: u64) -> Result<u64, Error> {
        let used = count_set(&self.bitmap, self.blocks)?;
        let clear = self
            .blocks
            .checked_sub(used)
            .ok_or(Error::Corrupt("pool bitmap count"))?;
        self.queue
            .entries
            .iter()
            .take_while(|e| xid.saturating_sub(e.xid) >= 2)
            .try_fold(clear, |n, e| add(n, e.extent.blocks))
    }

    pub fn take(&mut self, xid: u64) -> Result<u64, Error> {
        // Use a clear bit first. If none is left, release one eligible extent, oldest
        // first. Every CIB and chunk bitmap stays live until all takes finish.
        // Resume the scan where the last take stopped, including across CIBs.
        loop {
            if let Some(index) = (self.next_clear..self.blocks).find(|&i| !get_bit(&self.bitmap, i))
            {
                let addr = add(self.base, index)?;
                if !self.live.insert(addr) {
                    return Err(Error::Corrupt("taking a live internal-pool block"));
                }
                set_bit(&mut self.bitmap, index, true)?;
                self.next_clear = add(index, 1)?;
                return Ok(addr);
            }
            let extent = self.queue.release_oldest(xid)?;
            for block in extent
                .range()
                .ok_or(Error::Corrupt("released pool extent"))?
            {
                let index = block
                    .checked_sub(self.base)
                    .filter(|i| *i < self.blocks)
                    .ok_or(Error::Corrupt(
                        "released pool block outside the internal pool",
                    ))?;
                if self.live.contains(&block) {
                    return Err(Error::Corrupt("releasing a live internal-pool block"));
                }
                set_bit(&mut self.bitmap, index, false)?;
            }
            // The released extent is now the only run of clear blocks.
            self.next_clear = extent.start.checked_sub(self.base).ok_or(Error::Corrupt(
                "released pool block outside the internal pool",
            ))?;
        }
    }

    pub fn retire(&mut self, xid: u64, blocks: &Runs, source: &QueueSource) -> Result<(), Error> {
        for block in blocks.iter().flatten() {
            if !self.live.remove(&block) {
                return Err(Error::Corrupt("retired pool block was not live"));
            }
        }
        self.queue.append(xid, blocks, source)?;
        self.check()
    }

    pub fn rotate(
        &mut self,
        xid: u64,
        space_manager: &mut [u8],
        layout: &SpaceLayout,
    ) -> Result<PoolWrite, Error> {
        let block = self.ring.rotate(xid, space_manager, layout)?;
        let bytes = std::mem::replace(&mut self.bitmap, AlignedBuf::zeroed(0));
        Ok(PoolWrite { block, bytes })
    }
}

#[derive(Clone)]
struct Ring {
    base: u64,
    slots: u16,
    current: u16,
    free: VecDeque<u16>,
}

impl Ring {
    fn load(
        sm: &[u8],
        head: &SpacemanHead,
        tail: &SpacemanTail,
        layout: &SpaceLayout,
        xid: u64,
    ) -> Result<Self, Error> {
        let slots = u16::try_from(head.ip_bm_block_count.get())
            .map_err(|_| Error::Corrupt("bitmap ring size"))?;
        let current = u16::from_le_bytes(field(sm, layout.slot)?);
        let bitmap_xid = u64::from_le_bytes(field(sm, layout.bitmap_xid)?);
        if slots < 2 || current >= slots || bitmap_xid == 0 || bitmap_xid > xid {
            return Err(Error::Corrupt("bitmap ring current slot or xid"));
        }
        let read_link = |slot| -> Result<u16, Error> {
            Ok(u16::from_le_bytes(field(sm, link(layout, slot)?)?))
        };
        if read_link(current)? != NO_SLOT {
            return Err(Error::Corrupt("active bitmap ring slot is linked"));
        }
        let mut free = VecDeque::new();
        let mut seen = BTreeSet::from([current]);
        let mut slot = tail.ip_bm_free_head.get();
        while slot != NO_SLOT {
            if slot >= slots || !seen.insert(slot) {
                return Err(Error::Corrupt("invalid or repeated bitmap ring slot"));
            }
            free.push_back(slot);
            slot = read_link(slot)?;
        }
        if seen.len() != usize::from(slots)
            || free.back().copied() != Some(tail.ip_bm_free_tail.get())
        {
            return Err(Error::Corrupt(
                "bitmap ring links do not describe all free slots",
            ));
        }
        Ok(Self {
            base: head.ip_bm_base.get(),
            slots,
            current,
            free,
        })
    }

    fn rotate(&mut self, xid: u64, sm: &mut [u8], layout: &SpaceLayout) -> Result<u64, Error> {
        let new = self
            .free
            .pop_front()
            .ok_or(Error::Corrupt("empty bitmap ring"))?;
        self.free.push_back(self.current);
        self.current = new;
        let head = *self
            .free
            .front()
            .ok_or(Error::Corrupt("empty bitmap ring"))?;
        let tail = *self
            .free
            .back()
            .ok_or(Error::Corrupt("empty bitmap ring"))?;
        let (fields, _) = sm
            .get_mut(SPACEMAN_TAIL_OFFSET..)
            .and_then(|b| SpacemanTail::mut_from_prefix(b).ok())
            .ok_or(Error::Corrupt("space manager ring fields"))?;
        fields.ip_bm_free_head = head.into();
        fields.ip_bm_free_tail = tail.into();
        for i in 0..self.slots {
            put(sm, link(layout, i)?, &NO_SLOT.to_le_bytes())?;
        }
        for (&slot, &next) in self.free.iter().zip(self.free.iter().skip(1)) {
            put(sm, link(layout, slot)?, &next.to_le_bytes())?;
        }
        put(sm, layout.slot, &new.to_le_bytes())?;
        put(sm, layout.bitmap_xid, &xid.to_le_bytes())?;
        add(self.base, u64::from(new))
    }
}

fn link(layout: &SpaceLayout, slot: u16) -> Result<usize, Error> {
    usize::from(slot)
        .checked_mul(2)
        .and_then(|n| layout.links.checked_add(n))
        .ok_or(Error::Corrupt("bitmap ring link offset"))
}
