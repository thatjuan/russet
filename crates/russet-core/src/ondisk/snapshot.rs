//! Records of a volume's snapshot metadata tree, and the space manager's header.

use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::ObjHeader;

/// Record type of a snapshot's metadata; its key's identifier is the snapshot's xid.
pub const TYPE_SNAP_METADATA: u8 = 1;
/// Record type of a snapshot's name (`catalog::TYPE_SNAP_NAME`, 11); its key's
/// identifier is `OBJ_ID_MASK`, and its tail a 16-bit length and the NUL-terminated name.
pub use super::catalog::TYPE_SNAP_NAME;

/// `flags` of a snapshot: it is being made dataless, its file data released.
pub const SNAP_META_PENDING_DATALESS: u32 = 0x1;

/// The value of a snapshot metadata record (`j_snap_metadata_val_t`), followed by the
/// NUL-terminated name.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct SnapMetaVal {
    pub extentref_tree_oid: U64,
    /// Physical address of the volume superblock saved when the snapshot was taken.
    pub sblock_oid: U64,
    /// Nanoseconds since 1970, UTC.
    pub create_time: U64,
    pub change_time: U64,
    pub inum: U64,
    pub extentref_tree_type: U32,
    pub flags: U32,
    /// Length of the name, its NUL included.
    pub name_len: U16,
}

/// The value of a snapshot name record (`j_snap_name_val_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct SnapNameVal {
    pub snap_xid: U64,
}

pub const TYPE_SPACEMAN: u32 = 0x05;

/// One device of the space manager (`spaceman_device_t`): main (0) or Fusion tier 2.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct SpacemanDevice {
    pub block_count: U64,
    pub chunk_count: U64,
    pub cib_count: U32,
    pub cab_count: U32,
    pub free_count: U64,
    pub addr_offset: U32,
    pub reserved: U32,
    pub reserved2: U64,
}

/// The start of the space manager (`spaceman_phys_t`), up to its two devices.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct SpacemanHead {
    pub header: ObjHeader,
    pub block_size: U32,
    pub blocks_per_chunk: U32,
    pub chunks_per_cib: U32,
    pub cibs_per_cab: U32,
    pub devices: [SpacemanDevice; 2],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_the_reference() {
        assert_eq!(size_of::<SnapMetaVal>(), 50);
        assert_eq!(size_of::<SpacemanDevice>(), 48);
        assert_eq!(std::mem::offset_of!(SpacemanHead, devices), 48);
    }
}
