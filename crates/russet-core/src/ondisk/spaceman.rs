//! The space manager beyond its head (`SpacemanHead` in `snapshot.rs`): the fields that
//! follow the free queues, chunk-info and chunk-info address blocks, and the free-queue
//! tree's records.

use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::ObjHeader;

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

/// The allocation-zone records (`sm_datazone`): two devices of eight zones, 136 bytes
/// each, from byte 344. macOS left them zero on every container tested
/// (docs/format/space-manager-scale.md).
pub const ZONES_OFFSET: usize = 344;
pub const ZONES_LEN: usize = 2 * 8 * 136;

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
    }
}
