use std::collections::BTreeSet;

use zerocopy::IntoBytes;

use crate::container::checkpoint_mappings;
use crate::device::Blocks;
use crate::ondisk::object::{OBJ_EPHEMERAL, OBJ_PHYSICAL, OBJ_STORAGE_MASK, TYPE_NX_SUPERBLOCK};
use crate::ondisk::snapshot::TYPE_SPACEMAN;
use crate::ondisk::spaceman::TYPE_REAPER;
use crate::ondisk::superblock::{NX_MAGIC, XP_NONCONTIGUOUS};
use crate::ondisk::{CheckpointMapping, NxSuperblock, ObjHeader, parse};
use crate::{Container, Result, checksum, corrupt};

pub(crate) struct Slots {
    pub data: BTreeSet<u64>,
    pub descriptors: BTreeSet<u64>,
    pub superblock: u64,
}

impl Slots {
    pub fn read(sb: &NxSuperblock) -> Result<Self> {
        let (desc, superblock) = ring(
            sb.xp_desc_base.get(),
            sb.xp_desc_blocks.get(),
            sb.xp_desc_index.get(),
            sb.xp_desc_len.get(),
            sb.xp_desc_next.get(),
            sb.block_count.get(),
        )?;
        let (data, _) = ring(
            sb.xp_data_base.get(),
            sb.xp_data_blocks.get(),
            sb.xp_data_index.get(),
            sb.xp_data_len.get(),
            sb.xp_data_next.get(),
            sb.block_count.get(),
        )?;
        if sb.xp_desc_len.get() < 2 || !desc.is_disjoint(&data) {
            return Err(corrupt("checkpoint slots", superblock));
        }
        Ok(Self {
            data,
            descriptors: desc,
            superblock,
        })
    }
}

fn ring(
    base: u64,
    size: u32,
    first: u32,
    len: u32,
    next: u32,
    total: u64,
) -> Result<(BTreeSet<u64>, u64)> {
    let size = u64::from(size);
    let (first, len) = (u64::from(first), u64::from(len));
    if size & u64::from(XP_NONCONTIGUOUS) != 0
        || base == 0
        || base.checked_add(size).is_none_or(|end| end > total)
        || first >= size
        || len == 0
        || len > size
        || first.saturating_add(len).checked_rem(size) != Some(u64::from(next))
    {
        return Err(corrupt("checkpoint ring geometry", base));
    }
    let mut slots = BTreeSet::new();
    let mut last = base;
    for n in 0..len {
        let slot = first
            .saturating_add(n)
            .checked_rem(size)
            .ok_or(corrupt("checkpoint slot", base))?;
        last = base.saturating_add(slot);
        slots.insert(last);
    }
    Ok((slots, last))
}

pub(super) fn verify_committed(committed: &Container, slots: &Slots) -> Result<()> {
    let sb = committed.superblock();
    let buf = committed
        .blocks()
        .read_object(slots.superblock, "committed superblock")?;
    let disk = parse::<NxSuperblock>(&buf, "committed superblock", slots.superblock)?;
    if disk.as_bytes() != sb.as_bytes() {
        return Err(corrupt("committed superblock changed", slots.superblock));
    }
    let mappings = mappings(committed.blocks(), sb, slots)?;
    if !mappings.iter().map(IntoBytes::as_bytes).eq(committed
        .checkpoint_mappings()
        .iter()
        .map(IntoBytes::as_bytes))
    {
        return Err(corrupt(
            "committed checkpoint map changed",
            slots.superblock,
        ));
    }
    Ok(())
}

pub(crate) fn mappings(
    blocks: &Blocks,
    sb: &NxSuperblock,
    slots: &Slots,
) -> Result<Vec<CheckpointMapping>> {
    let addr = slots.superblock;
    let maps = checkpoint_mappings(blocks, sb, sb)?.ok_or(corrupt("checkpoint map", addr))?;
    for &at in slots.descriptors.iter().filter(|&&at| at != addr) {
        let bytes = blocks.read_object(at, "checkpoint map")?;
        let header = parse::<ObjHeader>(&bytes, "checkpoint map", at)?;
        if header.oid.get() != at || header.type_and_flags.get() & OBJ_STORAGE_MASK != OBJ_PHYSICAL
        {
            return Err(corrupt("checkpoint map identity", at));
        }
    }
    let mut remaining = slots.data.clone();
    let mut ids = BTreeSet::new();
    let bs = u64::from(blocks.block_size());
    for map in &maps {
        let paddr = map.paddr.get();
        let size = u64::from(map.size.get());
        if size == 0
            || size > 1 << 20
            || !size.is_multiple_of(bs)
            || map.oid.get() == 0
            || !ids.insert(map.oid.get())
        {
            return Err(corrupt("checkpoint mapping", paddr));
        }
        let end = paddr
            .checked_add(size.checked_div(bs).unwrap_or(0))
            .ok_or(corrupt("checkpoint mapping size", paddr))?;
        if !(paddr..end).all(|b| remaining.remove(&b)) {
            return Err(corrupt(
                "checkpoint mapping outside its slots or overlapping",
                paddr,
            ));
        }
        let bytes = blocks.read(paddr, size as usize, "ephemeral object")?;
        let header = parse::<ObjHeader>(&bytes, "ephemeral object", paddr)?;
        if !checksum::verify(&bytes)
            || header.oid != map.oid
            || header.xid != sb.header.xid
            || header.type_and_flags != map.type_and_flags
            || header.subtype != map.subtype
            || header.type_and_flags.get() & OBJ_STORAGE_MASK != OBJ_EPHEMERAL
        {
            return Err(corrupt("ephemeral object header or checksum", paddr));
        }
        if (map.oid == sb.spaceman_oid && header.kind() != TYPE_SPACEMAN)
            || (map.oid == sb.reaper_oid && header.kind() != TYPE_REAPER)
        {
            return Err(corrupt("space manager or reaper object type", paddr));
        }
    }
    if !remaining.is_empty()
        || !ids.contains(&sb.spaceman_oid.get())
        || !ids.contains(&sb.reaper_oid.get())
    {
        return Err(corrupt(
            "checkpoint map does not cover its data slots or omits a root",
            addr,
        ));
    }
    Ok(maps)
}

pub(super) fn geometry(new: &NxSuperblock, old: &NxSuperblock) -> Result<()> {
    let mut identity = new.clone();
    identity.header.checksum = old.header.checksum;
    identity.header.xid = old.header.xid;
    identity.next_oid = old.next_oid;
    identity.next_xid = old.next_xid;
    identity.omap_oid = old.omap_oid;
    identity.xp_desc_index = old.xp_desc_index;
    identity.xp_desc_len = old.xp_desc_len;
    identity.xp_desc_next = old.xp_desc_next;
    identity.xp_data_index = old.xp_data_index;
    identity.xp_data_len = old.xp_data_len;
    identity.xp_data_next = old.xp_data_next;
    if let (Some(counter), Some(was)) = (identity.counters.first_mut(), old.counters.first()) {
        *counter = *was;
    }
    if new.magic.get() != NX_MAGIC
        || new.header.kind() != TYPE_NX_SUPERBLOCK
        || new.header.xid != old.next_xid
        || new.header.xid.get() <= old.header.xid.get()
        || new.header.xid.get().checked_add(1) != Some(new.next_xid.get())
        || new.next_oid.get() < old.next_oid.get()
        || identity.as_bytes() != old.as_bytes()
    {
        return Err(corrupt("candidate superblock geometry or identity", 0));
    }
    Ok(())
}
