//! The expected contents of an APFS volume after a sequence of operations: the one
//! check that sees wrong file contents, which no structural checker does. Shared by the
//! operation fuzzer, the crash tests and the macOS harness; see `docs/WRITE-DESIGN.md`,
//! "Verification". It does not depend on the writer.
//!
//! A [`Model`] starts empty or from a fixture's manifest, takes [`Op`]s through
//! [`Model::apply`], which gives the state the volume must reach or the error it must
//! answer with, and writes a manifest to compare with one written on macOS.
//! [`ops::generate`] makes seeded sequences of operations.

pub mod content;
pub mod manifest;
mod model;
pub mod names;
pub mod ops;

pub use manifest::{Header, ManifestEntry, ManifestError};
pub use model::{
    EMBEDDED_XATTR_MAX, Entry, Errno, Kind, Model, NEW_OWNER, Node, NodeId, ROOT, SYMLINK_MODE,
    Step, Times, Xattr,
};
pub use ops::Op;
