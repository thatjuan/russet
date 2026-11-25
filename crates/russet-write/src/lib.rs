//! Writes APFS containers. Kept out of `russet-core` so that a read-only build contains
//! none of it; see `docs/WRITE-DESIGN.md`. So far it holds the device layers the writer
//! reaches the medium through.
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

#[cfg(feature = "crash")]
pub mod crash;
pub mod device;
