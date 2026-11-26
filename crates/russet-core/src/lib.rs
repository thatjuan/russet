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
pub mod check;
pub mod checksum;
pub mod container;
pub mod crypto;
pub mod data;
mod decmpfs;
pub mod device;
#[doc(hidden)]
pub mod fuzz;
pub mod gpt;
pub mod names;
pub mod omap;
pub mod ondisk;
pub mod recovery;
pub mod snapshot;
pub mod volume;

pub use cache::{CacheSizes, CacheStats, VolumeCacheStats};
pub use catalog::{DirCursor, DirEntry, FileKind, Inode, InodeId};
pub use container::{Container, VolumeInfo, VolumeSelector};
pub use crypto::{EncryptionState, RecordKind, UnlockRecord, VolumeKey, unlock};
pub use data::{Mapping, StreamId};
pub use decmpfs::payload_in_fork;
pub use device::{BlockDevice, DeviceStats, FileDevice, MemDevice, WritableDevice};
pub use snapshot::{SnapshotInfo, SnapshotSelector};
pub use volume::{StatFs, Volume};

/// Every failure the library reports.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// An on-disk structure failed a check: bad checksum, out-of-range field, bad layout.
    #[error("corrupt {what} at block {block}")]
    Corrupt { what: &'static str, block: u64 },
    /// The container or volume uses something this version refuses to read.
    #[error(transparent)]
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

/// A reason to refuse a container, a volume or a snapshot, one variant per refusal in
/// DESIGN.md "Errors and refusals". Each message says what a person can do about it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unsupported {
    #[error("not an APFS container: no NXSB magic at byte 32 and no APFS partition in a GPT")]
    NotApfs,
    #[error("no complete checkpoint in the container; run fsck_apfs on a Mac")]
    NoValidCheckpoint,
    #[error("the checkpoint area is not contiguous, which this version cannot read")]
    NonContiguousCheckpoint,
    #[error("Fusion containers are not supported; read the volume on a Mac")]
    Fusion,
    #[error("the container uses incompatible features {0:#x} this version does not know")]
    UnknownContainerFeature(u64),
    #[error("the volume uses incompatible features {0:#x} this version does not know")]
    UnknownVolumeFeature(u64),
    #[error("the volume is from a restore that did not finish; restore it again on a Mac")]
    IncompleteRestore,
    #[error(
        "this volume's keys are held by the Secure Enclave of the Mac that created it and \
         cannot be unlocked on another machine"
    )]
    HardwareBound,
    #[error("the volume encrypts each file with its own key, which this version cannot unlock")]
    PerFileKeys,
    #[error(
        "encryption, decryption or key rolling is in progress on the volume; let it finish \
         on a Mac"
    )]
    EncryptionInTransition,
    #[error("the snapshot is dataless: its file data is no longer on the disk")]
    DatalessSnapshot,
    #[error("two volumes are called {0:?}; choose one by index")]
    AmbiguousName(String),
    /// A compressed file of a decmpfs type this reader does not decode; raised at read
    /// time, for that file only.
    #[error("compression type {0} is not supported")]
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
