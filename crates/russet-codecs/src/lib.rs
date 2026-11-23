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

mod lzbitmap;
mod lzfse;
mod lzvn;
mod zlib;

/// A decmpfs compression codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Zlib,
    Lzvn,
    Lzfse,
    Lzbitmap,
}

impl Codec {
    /// The first byte of a chunk that decmpfs stored uncompressed because the codec
    /// could not shrink it. No valid stream of the codec starts with it.
    fn stored_marker(self) -> u8 {
        match self {
            Codec::Lzvn => 0x06,
            Codec::Zlib | Codec::Lzfse | Codec::Lzbitmap => 0xFF,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The input ended before the stream did.
    #[error("compressed data is truncated")]
    Truncated,
    /// The input is not a valid stream.
    #[error("compressed data is corrupt")]
    Corrupt,
    /// The decoded data does not fit in the output buffer.
    #[error("decompressed data does not fit in the output buffer")]
    OutputTooSmall,
}

/// Decodes one complete compressed chunk into `dst`. Returns the number of bytes written.
/// Never writes past `dst`, never panics, never allocates in proportion to anything but `dst`.
/// Bytes of `dst` after the returned length may be overwritten.
///
/// A chunk that decmpfs stored uncompressed is copied out without its marker byte: `0x06`
/// for LZVN, `0xFF` for the others. See `docs/format/decmpfs.md`.
pub fn decode(codec: Codec, src: &[u8], dst: &mut [u8]) -> Result<usize, DecodeError> {
    let Some((&first, rest)) = src.split_first() else {
        return Err(DecodeError::Truncated);
    };
    if first == codec.stored_marker() {
        let out = dst
            .get_mut(..rest.len())
            .ok_or(DecodeError::OutputTooSmall)?;
        out.copy_from_slice(rest);
        return Ok(rest.len());
    }
    match codec {
        Codec::Zlib => zlib::decode(src, dst),
        Codec::Lzvn => lzvn::decode(src, dst),
        Codec::Lzfse => lzfse::decode(src, dst),
        Codec::Lzbitmap => lzbitmap::decode(src, dst),
    }
}
