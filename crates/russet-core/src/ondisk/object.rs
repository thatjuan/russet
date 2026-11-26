//! The header at the start of every object, and the object types this crate reads.

use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

/// The 32-byte header of every object (`obj_phys_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct ObjHeader {
    /// Fletcher-64 over the rest of the object.
    pub checksum: U64,
    pub oid: U64,
    pub xid: U64,
    /// The type in the low 16 bits, flags (storage kind, encrypted) in the high 16.
    pub type_and_flags: U32,
    pub subtype: U32,
}

impl ObjHeader {
    pub fn kind(&self) -> u32 {
        self.type_and_flags.get() & TYPE_MASK
    }
}

pub const TYPE_MASK: u32 = 0x0000_ffff;
/// The storage bits of a type: virtual (0), ephemeral or physical.
pub const OBJ_STORAGE_MASK: u32 = 0xc000_0000;
pub const OBJ_PHYSICAL: u32 = 0x4000_0000;
pub const OBJ_EPHEMERAL: u32 = 0x8000_0000;

pub const TYPE_NX_SUPERBLOCK: u32 = 0x01;
/// A B-tree's root node.
pub const TYPE_BTREE: u32 = 0x02;
/// A B-tree node other than the root.
pub const TYPE_BTREE_NODE: u32 = 0x03;
pub const TYPE_OMAP: u32 = 0x0b;
/// The subtype of a document-id index node (docs/format/document-ids.md).
pub const TYPE_DOC_ID_TREE: u32 = 0x22;
pub const TYPE_CHECKPOINT_MAP: u32 = 0x0c;
/// A volume superblock.
pub const TYPE_FS: u32 = 0x0d;
