//! Checkpoint-mapping blocks (`checkpoint_map_phys_t`), which sit in the descriptor area
//! before the superblock of their checkpoint.

use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::ObjHeader;

/// Set on the last mapping block of a checkpoint.
pub const MAP_LAST: u32 = 0x1;

/// The fixed part of a mapping block; `count` mappings follow it.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct CheckpointMap {
    pub header: ObjHeader,
    pub flags: U32,
    pub count: U32,
}

/// Where one ephemeral object of the checkpoint lives in the data area.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct CheckpointMapping {
    pub type_and_flags: U32,
    pub subtype: U32,
    pub size: U32,
    pub pad: U32,
    pub fs_oid: U64,
    pub oid: U64,
    pub paddr: U64,
}
