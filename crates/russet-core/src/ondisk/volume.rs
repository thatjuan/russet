//! The volume superblock (`apfs_superblock_t`).

use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::ObjHeader;

/// `APSB`, read as a little-endian `u32`.
pub const APFS_MAGIC: u32 = u32::from_le_bytes(*b"APSB");

pub const FS_UNENCRYPTED: u64 = 0x1;
/// Every file is encrypted with the volume key.
pub const FS_ONEKEY: u64 = 0x8;

pub const INCOMPAT_CASE_INSENSITIVE: u64 = 0x01;
/// At least one snapshot has no data of its own.
pub const INCOMPAT_DATALESS_SNAPS: u64 = 0x02;
/// The keys have been rolled at least once. Not by itself a reason to refuse.
pub const INCOMPAT_ENC_ROLLED: u64 = 0x04;
pub const INCOMPAT_NORMALIZATION_INSENSITIVE: u64 = 0x08;
/// A restore into the volume started and did not finish.
pub const INCOMPAT_INCOMPLETE_RESTORE: u64 = 0x10;
pub const INCOMPAT_SEALED_VOLUME: u64 = 0x20;
/// Reserved by the reference, and part of its supported set.
pub const INCOMPAT_RESERVED_40: u64 = 0x40;
/// Every incompatible feature the reference lists; any other bit is refused.
pub const INCOMPAT_KNOWN: u64 = INCOMPAT_CASE_INSENSITIVE
    | INCOMPAT_DATALESS_SNAPS
    | INCOMPAT_ENC_ROLLED
    | INCOMPAT_NORMALIZATION_INSENSITIVE
    | INCOMPAT_INCOMPLETE_RESTORE
    | INCOMPAT_SEALED_VOLUME
    | INCOMPAT_RESERVED_40;

/// A program that formatted or modified the volume (`apfs_modified_by_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct ModifiedBy {
    /// NUL-padded name and version of the program.
    pub id: [u8; 32],
    pub timestamp: U64,
    pub last_xid: U64,
}

/// How the volume key is used (`wrapped_meta_crypto_state_t`), 20 bytes.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct MetaCryptoState {
    pub major_version: U16,
    pub minor_version: U16,
    pub flags: U32,
    pub persistent_class: U32,
    pub key_os_version: U32,
    pub key_revision: U16,
    pub unused: U16,
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Debug)]
#[repr(C)]
pub struct ApfsSuperblock {
    pub header: ObjHeader,
    pub magic: U32,
    pub fs_index: U32,
    pub features: U64,
    pub readonly_compatible_features: U64,
    pub incompatible_features: U64,
    pub unmount_time: U64,
    pub reserve_block_count: U64,
    pub quota_block_count: U64,
    pub alloc_count: U64,
    pub meta_crypto: MetaCryptoState,
    pub root_tree_type: U32,
    pub extentref_tree_type: U32,
    pub snap_meta_tree_type: U32,
    /// Physical address of the volume's object map.
    pub omap_oid: U64,
    /// Virtual identifier of the catalog's root node.
    pub root_tree_oid: U64,
    pub extentref_tree_oid: U64,
    pub snap_meta_tree_oid: U64,
    pub revert_to_xid: U64,
    pub revert_to_sblock_oid: U64,
    pub next_obj_id: U64,
    pub num_files: U64,
    pub num_directories: U64,
    pub num_symlinks: U64,
    pub num_other_fsobjects: U64,
    pub num_snapshots: U64,
    pub total_blocks_alloced: U64,
    pub total_blocks_freed: U64,
    pub uuid: [u8; 16],
    pub last_mod_time: U64,
    pub fs_flags: U64,
    pub formatted_by: ModifiedBy,
    pub modified_by: [ModifiedBy; 8],
    /// NUL-padded UTF-8.
    pub volname: [u8; 256],
    pub next_doc_id: U32,
    pub role: U16,
    pub reserved: U16,
    pub root_to_xid: U64,
    pub er_state_oid: U64,
    pub cloneinfo_id_epoch: U64,
    pub cloneinfo_xid: U64,
    pub snap_meta_ext_oid: U64,
    pub volume_group_id: [u8; 16],
    pub integrity_meta_oid: U64,
    pub fext_tree_oid: U64,
    pub fext_tree_type: U32,
    pub reserved_type: U32,
    pub reserved_oid: U64,
    // Past the reference's end, as macOS 26 and 27 write it
    // (research/notes/write/02-container-layer.md, docs/format/document-ids.md).
    /// A copy of the superblock's xid, rewritten with every superblock.
    pub xid_copy: U64,
    /// 16 and 2 on every volume seen; their meaning is unknown.
    pub unknown_1064: [U32; 2],
    /// Virtual identifier of the root of the document-id index, 0 until a file is
    /// first given a document id.
    pub doc_id_tree_oid: U64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_offsets_match_the_reference() {
        assert_eq!(std::mem::offset_of!(ApfsSuperblock, root_tree_type), 116);
        assert_eq!(std::mem::offset_of!(ApfsSuperblock, uuid), 240);
        assert_eq!(std::mem::offset_of!(ApfsSuperblock, volname), 704);
        assert_eq!(std::mem::offset_of!(ApfsSuperblock, role), 964);
        assert_eq!(std::mem::offset_of!(ApfsSuperblock, xid_copy), 1056);
        assert_eq!(std::mem::offset_of!(ApfsSuperblock, doc_id_tree_oid), 1072);
        assert_eq!(size_of::<ApfsSuperblock>(), 1080);
    }
}
