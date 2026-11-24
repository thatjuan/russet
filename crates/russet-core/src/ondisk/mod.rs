//! On-disk structures, one file per family, defined from the field tables of Apple's
//! *Apple File System Reference*. Every integer is little-endian and every struct has
//! alignment 1, so reading one is a checked cast of a byte slice (`parse`).

pub mod btree;
pub mod catalog;
pub mod checkpoint;
pub mod keybag;
pub mod object;
pub mod omap;
pub mod snapshot;
pub mod spaceman;
pub mod superblock;
pub mod volume;

use zerocopy::{FromBytes, Immutable, KnownLayout};

pub use btree::{BtreeInfo, KvLoc, KvOff, Nloc, NodeHeader};
pub use checkpoint::{CheckpointMap, CheckpointMapping};
pub use object::ObjHeader;
pub use omap::{OmapKey, OmapPhys, OmapVal};
pub use superblock::{NxSuperblock, Prange};
pub use volume::{ApfsSuperblock, ModifiedBy};

/// Reads a `T` from the start of `bytes`, or reports `what` at `block` as corrupt when
/// there are too few bytes.
pub fn parse<'a, T>(bytes: &'a [u8], what: &'static str, block: u64) -> crate::Result<&'a T>
where
    T: FromBytes + KnownLayout + Immutable,
{
    T::ref_from_prefix(bytes)
        .map(|(value, _)| value)
        .map_err(|_| crate::corrupt(what, block))
}

/// The text of a fixed-size, NUL-padded UTF-8 field.
pub fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(bytes.get(..end).unwrap_or_default()).into_owned()
}
