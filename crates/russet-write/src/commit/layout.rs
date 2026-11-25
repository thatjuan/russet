use std::collections::BTreeSet;
use std::ops::Range;

use russet_core::device::AlignedBuf;
use russet_core::ondisk::checkpoint::MAP_LAST;
use russet_core::ondisk::object::{OBJ_PHYSICAL, TYPE_CHECKPOINT_MAP};
use russet_core::ondisk::spaceman::TYPE_SPACEMAN_FREE_QUEUE;
use russet_core::ondisk::superblock::{NX_MAGIC, XP_NONCONTIGUOUS};
use russet_core::ondisk::{CheckpointMap, CheckpointMapping, NxSuperblock, ObjHeader};
use russet_core::{Container, checksum};
use zerocopy::{FromBytes, IntoBytes};

use crate::txn::Prepared;

use super::Error;

pub(super) struct Layout {
    pub descriptor: Ring,
    pub data: Ring,
    pub pool: Range<u64>,
    pub pool_bitmap: Range<u64>,
}

impl Layout {
    pub fn read(container: &Container) -> Result<Self, Error> {
        let sb = container.superblock();
        let descriptor = Ring::new(
            sb.xp_desc_base.get(),
            sb.xp_desc_blocks.get(),
            sb.xp_desc_index.get(),
            sb.xp_desc_len.get(),
            sb.xp_desc_next.get(),
            container.block_count(),
        )?;
        if descriptor.live != 2 {
            return Err(Error::Invalid("expected a one-block checkpoint map"));
        }
        let data = Ring::new(
            sb.xp_data_base.get(),
            sb.xp_data_blocks.get(),
            sb.xp_data_index.get(),
            sb.xp_data_len.get(),
            sb.xp_data_next.get(),
            container.block_count(),
        )?;
        let sm = container.space_manager()?;
        let range = |start: u64, count: u64| {
            let end = start
                .checked_add(count)
                .filter(|&end| end <= container.block_count())
                .ok_or(Error::Invalid("fixed area outside the container"))?;
            if start == 0 || start == end {
                return Err(Error::Invalid(
                    "fixed area is empty or starts at block zero",
                ));
            }
            Ok(start..end)
        };
        let layout = Self {
            descriptor,
            data,
            pool: range(sm.ip_base.get(), sm.ip_block_count.get())?,
            pool_bitmap: range(sm.ip_bm_base.get(), u64::from(sm.ip_bm_block_count.get()))?,
        };
        let mut ranges = layout.fixed();
        ranges.sort_unstable_by_key(|r| r.start);
        if ranges.windows(2).any(|pair| {
            pair.first()
                .zip(pair.last())
                .is_some_and(|(a, b)| a.end > b.start)
        }) {
            return Err(Error::Invalid("container fixed areas overlap"));
        }
        Ok(layout)
    }

    pub fn fixed(&self) -> [Range<u64>; 5] {
        [
            0..1,
            self.descriptor.area.clone(),
            self.data.area.clone(),
            self.pool.clone(),
            self.pool_bitmap.clone(),
        ]
    }
}

pub(super) struct Ring {
    pub area: Range<u64>,
    len: u64,
    first: u64,
    live: u64,
    pub next: u64,
}

impl Ring {
    fn new(
        base: u64,
        count: u32,
        first: u32,
        live: u32,
        next: u32,
        total: u64,
    ) -> Result<Self, Error> {
        let len = u64::from(count);
        let (first, live, next) = (u64::from(first), u64::from(live), u64::from(next));
        let end = base
            .checked_add(len)
            .filter(|&end| end <= total)
            .ok_or(Error::Invalid("checkpoint ring outside the container"))?;
        if count & XP_NONCONTIGUOUS != 0
            || base == 0
            || first >= len
            || live == 0
            || live > len
            || first.saturating_add(live).checked_rem(len) != Some(next)
        {
            return Err(Error::Invalid("checkpoint ring geometry"));
        }
        Ok(Self {
            area: base..end,
            len,
            first,
            live,
            next,
        })
    }

    pub fn place(&self, count: usize) -> Result<Vec<u64>, Error> {
        let count = count as u64;
        if count == 0 || count > self.len.saturating_sub(self.live) {
            return Err(Error::RingFull);
        }
        Ok((0..count)
            .map(|i| self.block(self.next.saturating_add(i)))
            .collect())
    }

    fn block(&self, slot: u64) -> u64 {
        self.area
            .start
            .saturating_add(slot.checked_rem(self.len).unwrap_or_default())
    }

    pub fn superblock(&self) -> u64 {
        self.block(self.first.saturating_add(self.live.saturating_sub(1)))
    }

    fn next_after(&self, count: usize) -> u32 {
        self.next
            .saturating_add(count as u64)
            .checked_rem(self.len)
            .unwrap_or_default() as u32
    }
}

pub(super) struct Checkpoint {
    pub ephemeral: Vec<(u64, AlignedBuf)>,
    pub map: (u64, AlignedBuf),
    pub superblock: u64,
}

impl Checkpoint {
    pub fn place(old: &Container, layout: &Layout, batch: &mut Prepared) -> Result<Self, Error> {
        let bs = old.block_size() as usize;
        let copied = old
            .checkpoint_mappings()
            .iter()
            .filter(|m| {
                m.oid.get() != old.superblock().spaceman_oid.get()
                    && m.subtype.get() != TYPE_SPACEMAN_FREE_QUEUE
            })
            .collect::<Vec<_>>();
        let count = batch
            .allocation
            .ephemeral
            .len()
            .saturating_add(copied.len());
        let map_size = size_of::<CheckpointMap>()
            .saturating_add(count.saturating_mul(size_of::<CheckpointMapping>()));
        if map_size > bs {
            return Err(Error::Invalid("checkpoint map needs more than one block"));
        }
        let slots = layout.data.place(count)?;
        let [map, superblock] = layout
            .descriptor
            .place(2)?
            .try_into()
            .map_err(|_| Error::Invalid("checkpoint descriptor count"))?;
        let map_header = CheckpointMap {
            header: ObjHeader {
                checksum: 0.into(),
                oid: map.into(),
                xid: batch.xid.into(),
                type_and_flags: (OBJ_PHYSICAL | TYPE_CHECKPOINT_MAP).into(),
                subtype: 0.into(),
            },
            flags: MAP_LAST.into(),
            count: (count as u32).into(),
        };
        let mut records = map_header.as_bytes().to_vec();
        let mut used = BTreeSet::new();
        let mut ephemeral = Vec::with_capacity(count);
        let mut objects = std::mem::take(&mut batch.allocation.ephemeral)
            .into_iter()
            .map(|o| {
                (
                    CheckpointMapping {
                        type_and_flags: o.type_and_flags.into(),
                        subtype: o.subtype.into(),
                        size: (o.bytes.len() as u32).into(),
                        pad: 0.into(),
                        fs_oid: 0.into(),
                        oid: o.oid.into(),
                        paddr: 0.into(),
                    },
                    o.bytes,
                )
            })
            .collect::<Vec<_>>();
        for m in copied {
            if m.size.get() != old.block_size() {
                return Err(Error::Invalid("an ephemeral object spans multiple blocks"));
            }
            let mut bytes = old
                .blocks()
                .read_object(m.paddr.get(), "copied ephemeral object")?;
            let (header, _) = ObjHeader::mut_from_prefix(&mut bytes)
                .map_err(|_| Error::Invalid("ephemeral object header"))?;
            if header.oid != m.oid
                || header.xid.get() != old.xid()
                || header.type_and_flags != m.type_and_flags
                || header.subtype != m.subtype
            {
                return Err(Error::Invalid(
                    "copied ephemeral object differs from its mapping",
                ));
            }
            header.xid = batch.xid.into();
            stamp(&mut bytes)?;
            objects.push((*m, bytes));
        }
        for ((mut m, bytes), at) in objects.into_iter().zip(slots) {
            if m.size.get() != old.block_size() || bytes.len() != bs || !used.insert(m.oid.get()) {
                return Err(Error::Invalid("invalid size or duplicate ephemeral object"));
            }
            m.paddr = at.into();
            records.extend_from_slice(m.as_bytes());
            ephemeral.push((at, bytes));
        }

        let mut map_bytes = AlignedBuf::zeroed(bs);
        map_bytes
            .get_mut(..records.len())
            .ok_or(Error::Invalid("checkpoint map size"))?
            .copy_from_slice(&records);
        stamp(&mut map_bytes)?;
        let (nx, _) = NxSuperblock::mut_from_prefix(&mut batch.container_superblock)
            .map_err(|_| Error::Invalid("candidate superblock"))?;
        nx.xp_desc_index = (layout.descriptor.next as u32).into();
        nx.xp_desc_len = 2.into();
        nx.xp_desc_next = layout.descriptor.next_after(2).into();
        nx.xp_data_index = (layout.data.next as u32).into();
        nx.xp_data_len = (count as u32).into();
        nx.xp_data_next = layout.data.next_after(count).into();
        // The count of checksums computed only counts, and block 0 may run ahead of the
        // newest checkpoint (macOS's runs 3 ahead). Taking block 0's makes the copy
        // written there at unmount differ from the old block 0 only in its first
        // 512-byte sector, so a write torn after that sector, leaving the old tail,
        // still reads as the whole new block (#71).
        if let Some(count) = block_zero_checksum_count(old)?
            && let Some(first) = nx.counters.first_mut()
        {
            *first = count.into();
        }
        Ok(Self {
            ephemeral,
            map: (map, map_bytes),
            superblock,
        })
    }
}

/// `nx_counters[0]` of the superblock in block 0, if block 0 holds one.
fn block_zero_checksum_count(container: &Container) -> Result<Option<u64>, Error> {
    let size = container.block_size() as usize;
    let bytes = container.blocks().read(0, size, "block zero")?;
    Ok(NxSuperblock::ref_from_prefix(&bytes)
        .ok()
        .filter(|(nx, _)| nx.magic.get() == NX_MAGIC)
        .and_then(|(nx, _)| nx.counters.first().map(|c| c.get())))
}

pub(super) fn stamp(bytes: &mut [u8]) -> Result<(), Error> {
    let (head, rest) = bytes
        .split_first_chunk_mut::<8>()
        .ok_or(Error::Invalid("missing object checksum field"))?;
    *head = checksum::fletcher64(rest).to_le_bytes();
    Ok(())
}
