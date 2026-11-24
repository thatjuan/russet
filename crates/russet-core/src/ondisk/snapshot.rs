//! Records of a volume's snapshot metadata tree, and the start of the space manager.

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

/// One of the space manager's free queues (`spaceman_free_queue_t`): blocks freed but
/// not yet returned to the bitmap.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct SpacemanFreeQueue {
    pub count: U64,
    pub tree_oid: U64,
    pub oldest_xid: U64,
    pub tree_node_limit: U16,
    pub pad16: U16,
    pub pad32: U32,
    pub reserved: U64,
}

/// The free queue of the main device's blocks; 0 is the internal pool's, 2 Fusion tier 2's.
pub const SFQ_MAIN: usize = 1;

/// The start of the space manager (`spaceman_phys_t`), up to its free queues.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct SpacemanHead {
    pub header: ObjHeader,
    pub block_size: U32,
    pub blocks_per_chunk: U32,
    pub chunks_per_cib: U32,
    pub cibs_per_cab: U32,
    pub devices: [SpacemanDevice; 2],
    pub flags: U32,
    pub ip_bm_tx_multiplier: U32,
    pub ip_block_count: U64,
    pub ip_bm_size_in_blocks: U32,
    pub ip_bm_block_count: U32,
    pub ip_bm_base: U64,
    pub ip_base: U64,
    pub fs_reserve_block_count: U64,
    pub fs_reserve_alloc_count: U64,
    pub free_queues: [SpacemanFreeQueue; 3],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_the_reference() {
        assert_eq!(size_of::<SnapMetaVal>(), 50);
        assert_eq!(size_of::<SpacemanDevice>(), 48);
        assert_eq!(std::mem::offset_of!(SpacemanHead, devices), 48);
        assert_eq!(std::mem::offset_of!(SpacemanHead, free_queues), 200);
        assert_eq!(size_of::<SpacemanFreeQueue>(), 40);
    }
}
