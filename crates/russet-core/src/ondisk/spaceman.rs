//! The space manager beyond its head (`SpacemanHead` in `snapshot.rs`): the fields that
//! follow the free queues, chunk-info and chunk-info address blocks, and the free-queue
//! tree's records.

use std::collections::{BTreeSet, VecDeque};

use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::ObjHeader;
use super::snapshot::SpacemanHead;

pub const TYPE_CHUNK_INFO_BLOCK: u32 = 0x07;
pub const TYPE_CIB_ADDR_BLOCK: u32 = 0x06;
/// The subtype of a free-queue tree's nodes.
pub const TYPE_SPACEMAN_FREE_QUEUE: u32 = 0x09;
pub const TYPE_REAPER: u32 = 0x11;

/// The low 20 bits of `ci_block_count` and `ci_free_count` hold the count.
pub const CI_COUNT_MASK: u32 = 0x000f_ffff;

/// The internal pool's queue; `SFQ_MAIN` (in `snapshot.rs`) is the main device's.
pub const SFQ_IP: usize = 0;

/// The fields of `spaceman_phys_t` after its three free queues, at byte 320.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct SpacemanTail {
    pub ip_bm_free_head: U16,
    pub ip_bm_free_tail: U16,
    /// Byte offsets, from the start of the space manager, of four arrays.
    pub ip_bm_xid_offset: U32,
    pub ip_bitmap_offset: U32,
    pub ip_bm_free_next_offset: U32,
    pub version: U32,
    pub struct_size: U32,
}

/// Where `SpacemanTail` starts in the space manager.
pub const SPACEMAN_TAIL_OFFSET: usize = 320;

/// The allocation-zone table (`sm_datazone`) in a version 1 space manager.
pub const ZONES_OFFSET: usize = 344;
pub const ZONES_LEN: usize = size_of::<AllocationZones>();

const ZONES_PER_DEVICE: usize = 8;
const PREVIOUS_BOUNDARIES: usize = 7;
pub const MAX_ZONE_ID: usize = 4;

/// The half-open range of one allocation zone (docs/format/allocation-zones.md).
#[derive(
    FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned, Clone, Copy, Debug, PartialEq, Eq,
)]
#[repr(C)]
pub struct ZoneBounds {
    pub start: U64,
    pub end: U64,
}

impl ZoneBounds {
    fn is_unset(self) -> bool {
        self.start.get() == 0 && self.end.get() == 0
    }

    fn within(self, blocks: u64) -> bool {
        let (start, end) = (self.start.get(), self.end.get());
        start < blocks && end <= blocks && end.checked_sub(start).is_some_and(|len| len < blocks)
    }
}

#[derive(
    FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned, Clone, Copy, Debug, PartialEq, Eq,
)]
#[repr(C)]
pub struct AllocationZone {
    pub current: ZoneBounds,
    pub previous: [ZoneBounds; PREVIOUS_BOUNDARIES],
    pub id: U16,
    pub previous_index: U16,
    pub reserved: U32,
}

#[derive(FromBytes, Immutable, KnownLayout, Unaligned, Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct AllocationZones {
    pub devices: [[AllocationZone; ZONES_PER_DEVICE]; 2],
}

impl AllocationZones {
    /// Read the table from a version 1 space-manager object.
    pub fn read(space_manager: &[u8]) -> Option<&Self> {
        let (zones, _) = Self::ref_from_prefix(space_manager.get(ZONES_OFFSET..)?).ok()?;
        Some(zones)
    }

    /// Check each device's IDs, bounds and history indices. A zero block count
    /// denotes an absent device, whose bounds cannot be checked against a size.
    pub fn validate(&self, device_blocks: [u64; 2]) -> Result<(), String> {
        for (device, (zones, blocks)) in self.devices.iter().zip(device_blocks).enumerate() {
            let mut seen = [None; MAX_ZONE_ID + 1];
            for (slot, zone) in zones.iter().enumerate() {
                let problem = |why| {
                    Err(format!(
                        "allocation zone device {device} slot {slot}: {why}"
                    ))
                };
                let id = zone.id.get();
                let index = usize::from(zone.previous_index.get());
                if id == 0 {
                    if !zone.current.is_unset()
                        || zone.previous.iter().any(|pair| !pair.is_unset())
                        || index != 0
                    {
                        return problem("bounds or index set with ID zero".to_owned());
                    }
                    continue;
                }
                let Some(first) = seen.get_mut(usize::from(id)) else {
                    return problem(format!("unknown ID {id}"));
                };
                if let Some(first) = first.replace(slot) {
                    return problem(format!("ID {id} is also used in slot {first}"));
                }
                if index >= PREVIOUS_BOUNDARIES {
                    return problem(format!("previous index {index} is out of bounds"));
                }
                if blocks == 0 {
                    continue;
                }
                if !zone.current.within(blocks) {
                    return problem(format!(
                        "current bounds {}..{} are invalid for {blocks} blocks",
                        zone.current.start.get(),
                        zone.current.end.get()
                    ));
                }
                for (i, pair) in zone.previous.iter().enumerate() {
                    if !pair.within(blocks) {
                        return problem(format!(
                            "previous bounds {i} ({}..{}) are invalid for {blocks} blocks",
                            pair.start.get(),
                            pair.end.get()
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

pub const NO_BITMAP_SLOT: u16 = u16::MAX;

/// The physical slots of the pool bitmap's blocks in logical order and the FIFO of
/// available slots. Each bitmap block has its own physical slot and xid.
#[derive(Clone)]
pub struct PoolBitmapRing {
    pub active: Vec<u16>,
    pub free: VecDeque<u16>,
}

impl PoolBitmapRing {
    pub fn parse(sm: &[u8], head: &SpacemanHead, tail: &SpacemanTail, xid: u64) -> Option<Self> {
        let width = head.ip_bm_size_in_blocks.get() as usize;
        let slots = usize::from(u16::try_from(head.ip_bm_block_count.get()).ok()?);
        if width == 0 || width >= slots {
            return None;
        }
        let array = |at: U32, count: usize, item_size: usize| {
            let start = at.get() as usize;
            let end = start.checked_add(count.checked_mul(item_size)?)?;
            sm.get(start..end)
        };
        let xids = array(tail.ip_bm_xid_offset, width, size_of::<U64>())?;
        let xids = <[U64]>::ref_from_bytes(xids).ok()?;
        if xids.iter().any(|x| x.get() == 0 || x.get() > xid) {
            return None;
        }
        let active = array(tail.ip_bitmap_offset, width, size_of::<U16>())?;
        let active = <[U16]>::ref_from_bytes(active).ok()?;
        let links = array(tail.ip_bm_free_next_offset, slots, size_of::<U16>())?;
        let links = <[U16]>::ref_from_bytes(links).ok()?;
        let mut seen = BTreeSet::new();
        let mut current = Vec::with_capacity(width);
        for at in active.iter().map(|s| s.get()) {
            if !seen.insert(at) || links.get(usize::from(at))?.get() != NO_BITMAP_SLOT {
                return None;
            }
            current.push(at);
        }
        let mut free = VecDeque::new();
        let mut at = tail.ip_bm_free_head.get();
        while at != NO_BITMAP_SLOT {
            if !seen.insert(at) {
                return None;
            }
            free.push_back(at);
            at = links.get(usize::from(at))?.get();
        }
        if seen.len() != slots || free.back().copied() != Some(tail.ip_bm_free_tail.get()) {
            return None;
        }
        Some(Self {
            active: current,
            free,
        })
    }
}

/// The head of a chunk-info block (`chunk_info_block_t`); `chunk_info_count` entries
/// follow.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct ChunkInfoBlock {
    pub header: ObjHeader,
    pub index: U32,
    pub chunk_info_count: U32,
}

/// One chunk (`chunk_info_t`): its first block, its block and free counts, and its
/// bitmap block, 0 when nothing in the chunk is allocated.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct ChunkInfo {
    pub xid: U64,
    pub addr: U64,
    pub block_count: U32,
    pub free_count: U32,
    pub bitmap_addr: U64,
}

/// The head of a chunk-info address block (`cib_addr_block_t`); `cib_count` block
/// addresses follow.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct CibAddrBlock {
    pub header: ObjHeader,
    pub index: U32,
    pub cib_count: U32,
}

/// A free-queue key (`spaceman_free_queue_key_t`). Its value, when there is one, is the
/// extent's length in blocks; an entry without a value is one block.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct FreeQueueKey {
    pub xid: U64,
    pub paddr: U64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_the_reference() {
        assert_eq!(size_of::<SpacemanTail>(), 24);
        assert_eq!(size_of::<ChunkInfoBlock>(), 40);
        assert_eq!(size_of::<ChunkInfo>(), 32);
        assert_eq!(size_of::<CibAddrBlock>(), 40);
        assert_eq!(size_of::<FreeQueueKey>(), 16);
        assert_eq!(size_of::<AllocationZone>(), 136);
        assert_eq!(ZONES_LEN, 2176);
    }

    /// A space manager with a two-block pool bitmap in a ring of 32 slots, laid out as
    /// macOS laid out the 2 TB containers (docs/format/space-manager-scale.md): block 0
    /// in slot `slots[0]`, block 1 in `slots[1]`, and `free` in order.
    fn two_block(slots: [u16; 2], xids: [u64; 2], free: &[u16]) -> (Vec<u8>, SpacemanHead) {
        let mut sm = vec![0u8; 4096];
        let (head, _) = SpacemanHead::mut_from_prefix(&mut sm).unwrap();
        head.ip_bm_size_in_blocks = 2.into();
        head.ip_bm_block_count = 32.into();
        let head = *head;
        let (tail, _) = SpacemanTail::mut_from_prefix(&mut sm[SPACEMAN_TAIL_OFFSET..]).unwrap();
        tail.ip_bm_free_head = free.first().copied().unwrap_or(NO_BITMAP_SLOT).into();
        tail.ip_bm_free_tail = free.last().copied().unwrap_or(NO_BITMAP_SLOT).into();
        tail.ip_bm_xid_offset = 2520.into();
        tail.ip_bitmap_offset = 2536.into();
        tail.ip_bm_free_next_offset = 2544.into();
        let put = |sm: &mut [u8], at: usize, bytes: &[u8]| {
            sm[at..at + bytes.len()].copy_from_slice(bytes);
        };
        for (i, (slot, xid)) in slots.iter().zip(xids).enumerate() {
            put(&mut sm, 2520 + 8 * i, &xid.to_le_bytes());
            put(&mut sm, 2536 + 2 * i, &slot.to_le_bytes());
            put(
                &mut sm,
                2544 + 2 * usize::from(*slot),
                &NO_BITMAP_SLOT.to_le_bytes(),
            );
        }
        for (i, &slot) in free.iter().enumerate() {
            let next = free.get(i + 1).copied().unwrap_or(NO_BITMAP_SLOT);
            put(&mut sm, 2544 + 2 * usize::from(slot), &next.to_le_bytes());
        }
        (sm, head)
    }

    fn ring(sm: &[u8], head: &SpacemanHead, xid: u64) -> Option<PoolBitmapRing> {
        let tail = SpacemanTail::read_from_prefix(&sm[SPACEMAN_TAIL_OFFSET..])
            .unwrap()
            .0;
        PoolBitmapRing::parse(sm, head, &tail, xid)
    }

    #[test]
    fn a_two_block_bitmap_keeps_each_block_in_its_own_slot() {
        // Block 0 moved on to slot 4 and block 1 stayed in slot 1, as on macOS's images.
        let free: Vec<u16> = (5..32).chain([0, 2, 3]).collect();
        let (sm, head) = two_block([4, 1], [7, 1], &free);
        let parsed = ring(&sm, &head, 7).unwrap();
        assert_eq!(parsed.active, [4, 1]);
        assert!(parsed.free.iter().eq(&free));

        assert!(
            ring(&sm, &head, 6).is_none(),
            "a bitmap xid past the container's"
        );
        let (sm, head) = two_block([4, 4], [7, 1], &free);
        assert!(ring(&sm, &head, 7).is_none(), "both blocks in one slot");
        let (sm, head) = two_block([4, 1], [7, 1], &free[1..]);
        assert!(
            ring(&sm, &head, 7).is_none(),
            "a slot neither used nor free"
        );
        let mut with_active: Vec<u16> = free.clone();
        with_active.push(1);
        let (sm, head) = two_block([4, 1], [7, 1], &with_active);
        assert!(
            ring(&sm, &head, 7).is_none(),
            "a used slot on the free list"
        );
    }
}
