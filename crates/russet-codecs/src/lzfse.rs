//! LZFSE, decoded by the `lzfse_rust` crate.
//!
//! Its ring decoder streams through fixed-size buffers, so a stream that expands far
//! beyond `dst` costs no memory: the writer below refuses the first byte that does not
//! fit. The decoder is kept per thread because its buffers are large.

use std::cell::RefCell;
use std::io;

use lzfse_rust::LzfseRingDecoder;

use crate::DecodeError;

thread_local! {
    static DECODER: RefCell<LzfseRingDecoder> = RefCell::new(LzfseRingDecoder::default());
}

/// Decodes one LZFSE stream, from its first block magic through its `bvx$` end marker.
pub(crate) fn decode(src: &[u8], dst: &mut [u8]) -> Result<usize, DecodeError> {
    let mut out = SliceWriter {
        dst,
        len: 0,
        overflow: false,
    };
    let mut input = src;
    let result = DECODER.with_borrow_mut(|decoder| decoder.decode(&mut input, &mut out));
    match result {
        Ok(_) => Ok(out.len),
        Err(_) if out.overflow => Err(DecodeError::OutputTooSmall),
        Err(lzfse_rust::Error::PayloadUnderflow) => Err(DecodeError::Truncated),
        Err(_) => Err(DecodeError::Corrupt),
    }
}

/// Writes into a slice and fails, remembering why, once it is full.
struct SliceWriter<'a> {
    dst: &'a mut [u8],
    len: usize,
    overflow: bool,
}

impl io::Write for SliceWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let end = self.len.checked_add(buf.len());
        let Some(room) = end.and_then(|end| self.dst.get_mut(self.len..end)) else {
            self.overflow = true;
            return Err(io::ErrorKind::WriteZero.into());
        };
        room.copy_from_slice(buf);
        self.len = self.len.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
