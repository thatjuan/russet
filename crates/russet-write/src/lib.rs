//! Writes APFS containers. Kept out of `russet-core` so that a read-only build contains
//! none of it; see `docs/WRITE-DESIGN.md`.
//!
//! It keeps `russet-core`'s lint policy: no `unsafe`, no unchecked indexing or
//! arithmetic, no panics. Tests may relax it.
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

pub mod alloc;
pub mod btree;
pub mod commit;
#[cfg(feature = "crash")]
pub mod crash;
pub mod device;
pub mod eligibility;
pub mod ops;
pub mod txn;
