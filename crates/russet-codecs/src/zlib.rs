//! zlib-wrapped deflate, decoded in one call by `zlib-rs`.

use zlib_rs::{Inflate, InflateFlush, Status};

use crate::DecodeError;

/// Inflates one zlib stream. Memory use is zlib's fixed state and 32 KiB window.
pub(crate) fn decode(src: &[u8], dst: &mut [u8]) -> Result<usize, DecodeError> {
    let mut inflate = Inflate::new(true, 15);
    let status = inflate
        .decompress(src, dst, InflateFlush::Finish)
        .map_err(|_| DecodeError::Corrupt)?;
    let read = usize::try_from(inflate.total_in()).map_err(|_| DecodeError::Corrupt)?;
    let written = usize::try_from(inflate.total_out()).map_err(|_| DecodeError::Corrupt)?;
    match status {
        Status::StreamEnd => Ok(written),
        // The stream stopped early: it ran out of input or of room.
        _ if read == src.len() => Err(DecodeError::Truncated),
        _ if written == dst.len() => Err(DecodeError::OutputTooSmall),
        _ => Err(DecodeError::Corrupt),
    }
}
