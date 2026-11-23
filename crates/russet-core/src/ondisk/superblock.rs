//! The container superblock (`nx_superblock_t`), found at block 0 and in the checkpoint
//! descriptor area.

use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::ObjHeader;

/// `NXSB`, read as a little-endian `u32`.
pub const NX_MAGIC: u32 = u32::from_le_bytes(*b"NXSB");
pub const MAX_FILE_SYSTEMS: usize = 100;

/// The top bit of `xp_desc_blocks`: the descriptor area is a tree of fragments.
pub const XP_NONCONTIGUOUS: u32 = 0x8000_0000;

pub const INCOMPAT_VERSION2: u64 = 0x0000_0002;
pub const INCOMPAT_FUSION: u64 = 0x0000_0100;

/// `nx_flags`: the container uses software cryptography.
pub const NX_CRYPTO_SW: u64 = 0x4;

/// A run of physical blocks (`prange_t`).
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct Prange {
    pub start: U64,
    pub block_count: U64,
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Debug)]
#[repr(C)]
pub struct NxSuperblock {
    pub header: ObjHeader,
    pub magic: U32,
    pub block_size: U32,
    pub block_count: U64,
    pub features: U64,
    pub readonly_compatible_features: U64,
    pub incompatible_features: U64,
    pub uuid: [u8; 16],
    pub next_oid: U64,
    pub next_xid: U64,
    /// Length of the checkpoint descriptor area; the top bit is `XP_NONCONTIGUOUS`.
    pub xp_desc_blocks: U32,
    pub xp_data_blocks: U32,
    pub xp_desc_base: U64,
    pub xp_data_base: U64,
    pub xp_desc_next: U32,
    pub xp_data_next: U32,
    /// First descriptor block of this superblock's checkpoint.
    pub xp_desc_index: U32,
    /// Number of descriptor blocks in this checkpoint, the superblock included.
    pub xp_desc_len: U32,
    pub xp_data_index: U32,
    pub xp_data_len: U32,
    pub spaceman_oid: U64,
    /// Physical address of the container object map.
    pub omap_oid: U64,
    pub reaper_oid: U64,
    pub test_type: U32,
    pub max_file_systems: U32,
    /// Virtual identifiers of the volume superblocks; zero for an empty slot.
    pub fs_oid: [U64; MAX_FILE_SYSTEMS],
    pub counters: [U64; 32],
    pub blocked_out: Prange,
    pub evict_mapping_tree_oid: U64,
    pub flags: U64,
    pub efi_jumpstart: U64,
    pub fusion_uuid: [u8; 16],
    /// Where the container keybag is.
    pub keylocker: Prange,
    pub ephemeral_info: [U64; 4],
    pub test_oid: U64,
    pub fusion_mt_oid: U64,
    pub fusion_wbc_oid: U64,
    pub fusion_wbc: Prange,
    pub newest_mounted_version: U64,
    pub mkb_locker: Prange,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_offsets_match_the_reference() {
        assert_eq!(std::mem::offset_of!(NxSuperblock, xp_desc_blocks), 104);
        assert_eq!(std::mem::offset_of!(NxSuperblock, omap_oid), 160);
        assert_eq!(std::mem::offset_of!(NxSuperblock, fs_oid), 184);
        assert_eq!(std::mem::offset_of!(NxSuperblock, keylocker), 1296);
        assert_eq!(size_of::<NxSuperblock>(), 1408);
    }
}
