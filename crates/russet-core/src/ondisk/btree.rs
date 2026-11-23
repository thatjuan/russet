//! B-tree node layout: the node header, the table-of-contents entries, and the info
//! footer at the end of a root node.

use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::ObjHeader;

pub const NODE_ROOT: u16 = 0x0001;
pub const NODE_LEAF: u16 = 0x0002;
/// Keys and values have the sizes in the tree's info; the table of contents holds `KvOff`.
pub const NODE_FIXED_KV_SIZE: u16 = 0x0004;
pub const NODE_HASHED: u16 = 0x0008;

/// A value offset meaning "no value" (a ghost entry).
pub const OFF_INVALID: u16 = 0xffff;

/// An offset and length inside a node (`nloc_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct Nloc {
    pub off: U16,
    pub len: U16,
}

/// The start of every node (`btree_node_phys_t` without its data).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct NodeHeader {
    pub header: ObjHeader,
    pub flags: U16,
    /// Levels below this node; 0 for a leaf.
    pub level: U16,
    pub nkeys: U32,
    /// The table of contents, from the end of this header.
    pub table_space: Nloc,
    /// The shared free space, from the start of the key area.
    pub free_space: Nloc,
    pub key_free_list: Nloc,
    pub val_free_list: Nloc,
}

/// A table-of-contents entry for variable-size entries: key offset from the start of
/// the key area, value offset back from the end of the value area.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct KvLoc {
    pub k: Nloc,
    pub v: Nloc,
}

/// A table-of-contents entry for fixed-size entries: offsets only.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct KvOff {
    pub k: U16,
    pub v: U16,
}

/// The 40-byte footer of a root node (`btree_info_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct BtreeInfo {
    pub flags: U32,
    /// Size of every node of the tree, in bytes.
    pub node_size: U32,
    /// Key size, or 0 when keys vary in size.
    pub key_size: U32,
    /// Value size, or 0 when values vary in size.
    pub val_size: U32,
    pub longest_key: U32,
    pub longest_val: U32,
    pub key_count: U64,
    pub node_count: U64,
}
