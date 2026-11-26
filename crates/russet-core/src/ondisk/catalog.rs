//! File-system records of the catalog: key header, inode, directory entry, extended
//! attribute and data stream, with their extended fields, and the constants they use.

use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

/// The low 60 bits of a key's first field: the object identifier.
pub const OBJ_ID_MASK: u64 = 0x0fff_ffff_ffff_ffff;
/// The record type sits in the top 4 bits.
pub const OBJ_TYPE_SHIFT: u32 = 60;

// Record types (`j_obj_types`).
pub const TYPE_PHYSICAL_EXTENT: u8 = 2;
pub const TYPE_DSTREAM_ID: u8 = 6;
pub const TYPE_DIR_STATS: u8 = 10;
pub const TYPE_SIBLING_MAP: u8 = 12;
pub const TYPE_INODE: u8 = 3;
/// A crypto-state record; a one-key volume has one, id `CRYPTO_SW_ID`, which the writer
/// never changes.
pub const TYPE_CRYPTO_STATE: u8 = 7;
pub const TYPE_XATTR: u8 = 4;
pub const TYPE_SIBLING_LINK: u8 = 5;
pub const TYPE_FILE_EXTENT: u8 = 8;
pub const TYPE_DIR_REC: u8 = 9;
pub const TYPE_SNAP_NAME: u8 = 11;

pub const ROOT_DIR_INO_NUM: u64 = 2;
/// The directory of private APFS records, outside the visible root.
pub const PRIV_DIR_INO_NUM: u64 = 3;

/// Directory-entry name length (including its NUL) and hash in a hashed key.
pub const DREC_LEN_MASK: u32 = 0x0000_03ff;
pub const DREC_HASH_SHIFT: u32 = 10;
/// The file-type bits of a directory entry's flags: a `DT_*` value.
pub const DREC_TYPE_MASK: u16 = 0x000f;

// Directory-entry file types; `mode >> 12` gives the same values.
pub const DT_FIFO: u16 = 1;
pub const DT_CHR: u16 = 2;
pub const DT_DIR: u16 = 4;
pub const DT_BLK: u16 = 6;
pub const DT_REG: u16 = 8;
pub const DT_LNK: u16 = 10;
pub const DT_SOCK: u16 = 12;

pub const S_IFMT: u16 = 0o170000;
pub const S_ISGID: u16 = 0o2000;

// Inode extended-field types (`INO_EXT_TYPE_*`).
pub const DREC_EXT_TYPE_SIBLING_ID: u8 = 1;
pub const INO_EXT_TYPE_DIR_STATS_KEY: u8 = 10;
/// The inode's document identifier, which macOS keeps across an editor's safe save.
pub const INO_EXT_TYPE_DOCUMENT_ID: u8 = 3;
pub const INO_EXT_TYPE_NAME: u8 = 4;
pub const INO_EXT_TYPE_DSTREAM: u8 = 8;
pub const INO_EXT_TYPE_SPARSE_BYTES: u8 = 13;
pub const INO_EXT_TYPE_RDEV: u8 = 14;

/// The length bits of a file extent's `len_and_flags`; the top 8 bits are flags.
pub const FILE_EXTENT_LEN_MASK: u64 = 0x00ff_ffff_ffff_ffff;
/// File-extent flag 0x01, in the top byte of `len_and_flags`: the extent's blocks are
/// encrypted. `fsck_apfs` requires it on every extent with data on an encrypted volume;
/// the reference lists no flags (docs/format/encrypted-extents.md).
pub const FILE_EXTENT_CRYPTO_FLAG: u64 = 0x01 << 56;
/// `CRYPTO_SW_ID`: the crypto identifier of a software-encrypted volume, which every data
/// stream there carries as its `default_crypto_id`.
pub const CRYPTO_SW_ID: u64 = 4;

/// An inode can share its data stream with another clone. Cleared on the next
/// data change, with or without a remaining peer (docs/format/census/clone-transitions.md).
pub const INODE_WAS_CLONED: u64 = 0x0010;
/// The inode was cloned at some point. Kept when the shared-stream flag clears.
pub const INODE_WAS_EVER_CLONED: u64 = 0x0400;

/// `INODE_NO_RSRC_FORK` in `internal_flags`: the inode has no resource fork. `fsck_apfs`
/// requires it on every inode without one, directories included (docs/format/acceptance.md).
pub const INODE_NO_RSRC_FORK: u64 = 0x8000;
/// `INODE_HAS_RSRC_FORK` in `internal_flags`: the inode has a resource fork, as every
/// file compressed into one does.
pub const INODE_HAS_RSRC_FORK: u64 = 0x4000;
/// `INODE_HAS_UNCOMPRESSED_SIZE` in `internal_flags`: the inode's `uncompressed_size`
/// holds a compressed file's size.
pub const INODE_HAS_UNCOMPRESSED_SIZE: u64 = 0x4_0000;

/// `bsd_flags` bit of a file whose data is compressed (`UF_COMPRESSED`).
pub const UF_COMPRESSED: u32 = 0x20;
/// `bsd_flags` bit of a file macOS tracks by its document identifier (`UF_TRACKED`),
/// which it sets with the `INO_EXT_TYPE_DOCUMENT_ID` field (docs/format/census/docid-set.md).
pub const UF_TRACKED: u32 = 0x40;

pub const XATTR_DATA_STREAM: u16 = 0x0001;
pub const XATTR_DATA_EMBEDDED: u16 = 0x0002;

/// The extended attribute that holds a symlink's target.
pub const SYMLINK_EA_NAME: &[u8] = b"com.apple.fs.symlink";
/// The attribute that describes a compressed file's content.
pub const DECMPFS_EA_NAME: &[u8] = b"com.apple.decmpfs";
/// The resource fork, which holds the chunks of some compressed files.
pub const RESOURCE_FORK_EA_NAME: &[u8] = b"com.apple.ResourceFork";

/// The fixed part of an inode record's value (`j_inode_val_t`); extended fields follow.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct InodeVal {
    pub parent_id: U64,
    /// Owner of the data stream's extents.
    pub private_id: U64,
    /// Nanoseconds since 1970, UTC.
    pub create_time: U64,
    pub mod_time: U64,
    pub change_time: U64,
    pub access_time: U64,
    pub internal_flags: U64,
    /// Entry count for a directory, link count otherwise.
    pub nchildren_or_nlink: U32,
    pub default_protection_class: U32,
    pub write_generation_counter: U32,
    pub bsd_flags: U32,
    pub owner: U32,
    pub group: U32,
    pub mode: U16,
    pub pad1: U16,
    pub uncompressed_size: U64,
}

/// The fixed part of a directory entry's value (`j_drec_val_t`); extended fields follow.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct DrecVal {
    pub file_id: U64,
    pub date_added: U64,
    /// `DREC_TYPE_MASK` holds the file type.
    pub flags: U16,
}

/// The header of an extended attribute's value (`j_xattr_val_t`); the data follows.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct XattrVal {
    pub flags: U16,
    pub xdata_len: U16,
}

/// A data stream's sizes (`j_dstream_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct Dstream {
    pub size: U64,
    pub alloced_size: U64,
    pub default_crypto_id: U64,
    pub total_bytes_written: U64,
    pub total_bytes_read: U64,
}

/// A file extent record's value (`j_file_extent_val_t`). The key is the header with the
/// owning stream's identifier, then the 64-bit logical offset in bytes.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct FileExtentVal {
    pub len_and_flags: U64,
    /// 0 for a hole.
    pub phys_block_num: U64,
    /// On a one-key volume, the XTS tweak of the extent's first block, in blocks; 0 for
    /// plaintext.
    pub crypto_id: U64,
}

/// An allocated range in the physical extent-reference tree.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy)]
#[repr(C)]
pub struct PhysicalExtentVal {
    pub len_and_kind: U64,
    pub owning_obj_id: U64,
    pub refcnt: U32,
}

pub const PHYSICAL_EXTENT_LEN_MASK: u64 = 0x0fff_ffff_ffff_ffff;
pub const PHYSICAL_EXTENT_NEW: u64 = 1 << 60;

/// A sealed volume's file-extent tree key (`fext_tree_key_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct FextKey {
    pub private_id: U64,
    pub logical_addr: U64,
}

/// A sealed volume's file-extent tree value (`fext_tree_val_t`); always plaintext.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct FextVal {
    pub len_and_flags: U64,
    pub phys_block_num: U64,
}

/// The data of an attribute stored as a data stream (`j_xattr_dstream_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct XattrDstream {
    /// The identifier that owns the stream's extents.
    pub xattr_obj_id: U64,
    pub dstream: Dstream,
}

/// The count and total size of the extended fields after an inode or directory entry
/// (`xf_blob_t`). An array of `XField` follows, then the data of each field in the same
/// order, each padded to a multiple of eight bytes.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct XfBlob {
    pub num_exts: U16,
    pub used_data: U16,
}

/// One extended field's type and size (`x_field_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct XField {
    pub x_type: u8,
    pub x_flags: u8,
    pub x_size: U16,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_the_reference() {
        assert_eq!(size_of::<InodeVal>(), 92);
        assert_eq!(size_of::<DrecVal>(), 18);
        assert_eq!(size_of::<Dstream>(), 40);
        assert_eq!(size_of::<FileExtentVal>(), 24);
        assert_eq!(size_of::<XattrDstream>(), 48);
        assert_eq!(size_of::<FextKey>() + size_of::<FextVal>(), 32);
        assert_eq!(std::mem::offset_of!(InodeVal, mode), 80);
    }
}
