//! Reads APFS containers and volumes: block access, on-disk types, B-trees, the catalog,
//! file data, unlock, decryption and transparent compression. No FUSE types; builds on Linux and macOS.
//!
//! Every byte from the disk is hostile, so the crate forbids `unsafe` and denies the
//! Clippy lints that can panic (set in the workspace manifest). Tests may use them.
#![cfg_attr(
    test,
    allow(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::arithmetic_side_effects
    )
)]

pub mod btree;
pub mod cache;
pub mod catalog;
pub mod checksum;
pub mod container;
pub mod crypto;
pub mod data;
mod decmpfs;
pub mod device;
pub mod gpt;
pub mod names;
pub mod omap;
pub mod ondisk;
pub mod volume;

pub use cache::{CacheSizes, CacheStats, VolumeCacheStats};
pub use catalog::{DirCursor, DirEntry, FileKind, Inode, InodeId};
pub use container::{Container, VolumeInfo};
pub use crypto::{EncryptionState, RecordKind, UnlockRecord, VolumeKey, unlock};
pub use data::{Mapping, StreamId};
pub use device::{BlockDevice, DeviceStats, FileDevice, MemDevice};
pub use volume::Volume;

/// Every failure the library reports.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// An on-disk structure failed a check: bad checksum, out-of-range field, bad layout.
    #[error("corrupt {what} at block {block}")]
    Corrupt { what: &'static str, block: u64 },
    /// The container or volume uses something this version refuses to read.
    #[error("unsupported: {0}")]
    Unsupported(#[from] Unsupported),
    /// The volume is encrypted and has not been unlocked.
    #[error("volume is locked")]
    Locked,
    /// No unlock record accepted the secret.
    #[error("wrong secret ({records_tried} unlock records tried)")]
    WrongSecret { records_tried: usize },
    /// Also returned when unlocking a volume that is not encrypted.
    #[error("not found")]
    NotFound,
}

/// A reason to refuse a container or volume, one variant per refusal in DESIGN.md
/// "Errors and refusals". Variants arrive with the checks that detect them.
#[derive(Debug, thiserror::Error)]
pub enum Unsupported {
    #[error("not an APFS container (no NXSB magic at byte 32)")]
    NotAContainer,
    #[error("no valid checkpoint in the checkpoint descriptor area")]
    NoValidCheckpoint,
    #[error("the checkpoint descriptor area is not contiguous")]
    NonContiguousCheckpoints,
    #[error("Fusion containers are not supported")]
    Fusion,
    #[error("unknown container incompatible features {0:#x}")]
    ContainerFeatures(u64),
    #[error("the volume's keys are bound to the Secure Enclave of the Mac that made it")]
    HardwareBound,
    #[error("the volume uses per-file keys")]
    PerFileKeys,
    #[error("encryption, decryption or key rolling is in progress on the volume")]
    InTransition,
    /// A compressed file of a decmpfs type this reader does not decode.
    #[error("compression type {0}")]
    CompressionType(u32),
    /// An attribute too large for `Volume::xattr`; `Volume::xattr_read` reads it.
    #[error("extended attribute of {0} bytes is too large to read whole")]
    LargeAttribute(u64),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Shorthand for `Error::Corrupt`.
pub(crate) fn corrupt(what: &'static str, block: u64) -> Error {
    Error::Corrupt { what, block }
}
