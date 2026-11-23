//! Decoders for the transparent-compression codecs: LZVN, LZFSE, LZBITMAP and a zlib
//! wrapper. Bytes in, bytes out; no knowledge of the file system.
//!
//! Input is hostile, so the crate forbids `unsafe` and denies the Clippy lints that can
//! panic (set in the workspace manifest). Tests may use them.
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
