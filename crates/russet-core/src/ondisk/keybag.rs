//! Keybags (`kb_locker_t` and `keybag_entry_t`). What macOS 27 stores in them is in
//! `docs/format/keybag.md`.

use zerocopy::little_endian::{U16, U32};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

/// The whole `type_and_flags` word of a container keybag, `'keys'`. It does not fit the
/// usual 16-bit type field, so it is compared as a whole.
pub const TYPE_CONTAINER_KEYBAG: u32 = u32::from_be_bytes(*b"keys");
/// The whole `type_and_flags` word of a volume keybag, `'recs'`.
pub const TYPE_VOLUME_KEYBAG: u32 = u32::from_be_bytes(*b"recs");

pub const KEYBAG_VERSION: u16 = 2;
/// The longest `keylen` an entry may have.
pub const ENTRY_MAX_KEYLEN: u16 = 512;
/// Entries start on 16-byte boundaries, counted from the start of the object.
pub const ENTRY_ALIGN: usize = 16;

/// Container keybag: the wrapped volume key. Volume keybag: unused.
pub const TAG_VOLUME_KEY: u16 = 2;
/// Container keybag: a `prange_t` locating the volume keybag. Volume keybag: one
/// wrapped key-encryption key.
pub const TAG_VOLUME_UNLOCK_RECORDS: u16 = 3;
/// Volume keybag: the passphrase hint as UTF-8.
pub const TAG_VOLUME_PASSPHRASE_HINT: u16 = 4;

/// The locker header, after the object header.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct KbLocker {
    pub version: U16,
    pub nkeys: U16,
    /// Bytes from the start of this header to the end of the last (padded) entry.
    pub nbytes: U32,
    pub padding: [u8; 8],
}

/// The header of one entry; `keylen` bytes of key data follow.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
pub struct KeybagEntryHeader {
    pub uuid: [u8; 16],
    pub tag: U16,
    pub keylen: U16,
    pub padding: [u8; 4],
}
