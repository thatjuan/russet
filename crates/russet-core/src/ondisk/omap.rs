//! The object map (`omap_phys_t`) and the keys and values of its B-tree.

use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::ObjHeader;

/// `om_flags`: encryption, decryption or key rolling is in progress.
pub const OMAP_ENCRYPTING: u32 = 0x2;
pub const OMAP_DECRYPTING: u32 = 0x4;
pub const OMAP_KEYROLLING: u32 = 0x8;

/// The entry records a deletion: the object does not exist from this xid on.
pub const VAL_DELETED: u32 = 0x1;
/// The object is encrypted with the volume key.
pub const VAL_ENCRYPTED: u32 = 0x4;

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct OmapPhys {
    pub header: ObjHeader,
    pub flags: U32,
    pub snap_count: U32,
    pub tree_type: U32,
    pub snapshot_tree_type: U32,
    /// Physical address of the mapping tree's root.
    pub tree_oid: U64,
    pub snapshot_tree_oid: U64,
    pub most_recent_snap: U64,
    pub pending_revert_min: U64,
    pub pending_revert_max: U64,
}

/// Keys sort by `oid`, then by `xid`.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct OmapKey {
    pub oid: U64,
    pub xid: U64,
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct OmapVal {
    pub flags: U32,
    /// Size of the object in bytes, a multiple of the block size.
    pub size: U32,
    pub paddr: U64,
}
