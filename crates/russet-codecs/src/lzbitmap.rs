// A safe-Rust port of the LZBITMAP decoder in libzbitmap (libzbitmap.c), taken under
// its MIT licence:
//
// Copyright (c) 2022 Corellium LLC
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the "Software"),
// to deal in the Software without restriction, including without limitation
// the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
// FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
// DEALINGS IN THE SOFTWARE.

//! LZBITMAP streams: the magic `ZBM\x09`, then chunks of up to 32 KiB of output each,
//! ending with a chunk that holds no output.
//!
//! A compressed chunk has four areas after its 15-byte header: literal bytes, match
//! periods (meta 1), explicit bitmaps (meta 2) and a stream of nibbles (meta 3), with
//! twelve frequent bitmaps packed into its last 17 bytes. Each nibble produces up to
//! eight output bytes from a bitmap: a set bit takes the next literal, a clear bit
//! repeats the byte `period` back.

use crate::DecodeError::{self, Corrupt, OutputTooSmall, Truncated};

const MAGIC: &[u8; 4] = b"ZBM\x09";
/// Every chunk starts with its length and its output length, as 24-bit integers.
const CHUNK_HEADER: usize = 6;
/// A compressed chunk adds the offsets of the three metadata areas.
const COMPRESSED_HEADER: usize = 15;
const MAX_CHUNK_OUTPUT: usize = 0x8000;
/// Room at the end of a compressed chunk for its table of bitmaps.
const BITMAP_TABLE: usize = 17;
/// Nibbles 3 to 14 index the table; 0 to 2 read a bitmap from meta 2; 15 marks a
/// repetition count.
const TABLE_BASE: u8 = 3;
const REPEAT: u8 = 0xF;

/// A bitmap and how many bytes of meta 1 hold the new period before it is applied
/// (0 keeps the current one).
#[derive(Clone, Copy, Default)]
struct Bitmap {
    bits: u8,
    period_bytes: u8,
}

/// Decodes one LZBITMAP stream into `dst`, returning the number of bytes written.
pub(crate) fn decode(src: &[u8], dst: &mut [u8]) -> Result<usize, DecodeError> {
    let magic = src.get(..MAGIC.len()).ok_or(Truncated)?;
    if magic != MAGIC {
        return Err(Corrupt);
    }
    let mut rest = src.get(MAGIC.len()..).ok_or(Truncated)?;
    let mut written = 0;
    loop {
        let header = rest.get(..CHUNK_HEADER).ok_or(Truncated)?;
        let len = u24(header, 0)?;
        let out_len = u24(header, 3)?;
        if len < CHUNK_HEADER || out_len > MAX_CHUNK_OUTPUT {
            return Err(Corrupt);
        }
        let chunk = rest.get(..len).ok_or(Truncated)?;
        if out_len == 0 {
            return Ok(written);
        }
        let end = written.checked_add(out_len).ok_or(OutputTooSmall)?;
        if end > dst.len() {
            return Err(OutputTooSmall);
        }
        if len == out_len.checked_add(CHUNK_HEADER).ok_or(Corrupt)? {
            let stored = chunk.get(CHUNK_HEADER..).ok_or(Corrupt)?;
            dst.get_mut(written..end)
                .ok_or(OutputTooSmall)?
                .copy_from_slice(stored);
        } else {
            Chunk::new(chunk)?.decode(dst, written, end)?;
        }
        written = end;
        rest = rest.get(len..).ok_or(Truncated)?;
    }
}

/// Cursors into one compressed chunk.
struct Chunk<'a> {
    bytes: &'a [u8],
    data: usize,
    meta1: usize,
    meta2: usize,
    /// Index of the next nibble of meta 3, counting two per byte, low nibble first.
    nibble: usize,
    period: usize,
    table: [Bitmap; 12],
}

impl<'a> Chunk<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, DecodeError> {
        if bytes.len() < COMPRESSED_HEADER.max(BITMAP_TABLE) {
            return Err(Corrupt);
        }
        let offset = |at| {
            let off = u24(bytes, at)?;
            if off < bytes.len() {
                Ok(off)
            } else {
                Err(Corrupt)
            }
        };
        let (meta1, meta2, meta3) = (offset(6)?, offset(9)?, offset(12)?);
        let table_bytes = bytes
            .get(bytes.len().saturating_sub(BITMAP_TABLE)..)
            .ok_or(Corrupt)?;
        let bit = |i: usize| -> Result<u8, DecodeError> {
            let byte = table_bytes.get(i / 8).ok_or(Corrupt)?;
            Ok(byte >> (i % 8) & 1)
        };
        // Ten bits per entry, least significant first: eight of bitmap, two of count.
        let mut table = [Bitmap::default(); 12];
        for (n, entry) in table.iter_mut().enumerate() {
            let first = n.checked_mul(10).ok_or(Corrupt)?;
            let mut value: u16 = 0;
            for k in 0..10 {
                let i = first.checked_add(k).ok_or(Corrupt)?;
                value |= u16::from(bit(i)?) << k;
            }
            let [bits, period_bytes] = value.to_le_bytes();
            if period_bytes > 2 {
                return Err(Corrupt);
            }
            *entry = Bitmap { bits, period_bytes };
        }
        Ok(Chunk {
            bytes,
            data: COMPRESSED_HEADER,
            meta1,
            meta2,
            nibble: meta3.checked_mul(2).ok_or(Corrupt)?,
            period: 8,
            table,
        })
    }

    /// Fills `dst[start..end]`. Earlier output in `dst` may be repeated from.
    fn decode(mut self, dst: &mut [u8], start: usize, end: usize) -> Result<(), DecodeError> {
        let mut pos = start;
        while pos < end {
            let number = self.next_nibble()?;
            let repeat = self.repeat_count(end.saturating_sub(pos))?;
            for _ in 0..repeat {
                if pos == end {
                    break;
                }
                let bitmap = self.bitmap(number)?;
                pos = self.apply(bitmap, dst, pos, end)?;
            }
        }
        Ok(())
    }

    fn peek_nibble(&self) -> Result<u8, DecodeError> {
        let byte = self.bytes.get(self.nibble / 2).ok_or(Corrupt)?;
        Ok(if self.nibble.is_multiple_of(2) {
            byte & 0xF
        } else {
            byte >> 4
        })
    }

    fn next_nibble(&mut self) -> Result<u8, DecodeError> {
        let value = self.peek_nibble()?;
        self.nibble = self.nibble.checked_add(1).ok_or(Corrupt)?;
        Ok(value)
    }

    /// How many times to apply the bitmap just read. A count is a run of nibbles
    /// starting with 0xF, worth 4 plus the sum of the nibbles after the first; it is
    /// never present when 8 bytes or fewer remain.
    fn repeat_count(&mut self, remaining: usize) -> Result<u16, DecodeError> {
        if remaining <= 8 || self.peek_nibble()? != REPEAT {
            return Ok(1);
        }
        self.next_nibble()?;
        let mut total: u16 = 4;
        loop {
            let nibble = self.next_nibble()?;
            total = total.checked_add(nibble.into()).ok_or(Corrupt)?;
            if nibble != REPEAT {
                return Ok(total);
            }
        }
    }

    fn bitmap(&mut self, number: u8) -> Result<Bitmap, DecodeError> {
        match number {
            REPEAT => Err(Corrupt),
            0..TABLE_BASE => {
                let bits = *self.bytes.get(self.meta2).ok_or(Corrupt)?;
                self.meta2 = self.meta2.checked_add(1).ok_or(Corrupt)?;
                Ok(Bitmap {
                    bits,
                    period_bytes: number,
                })
            }
            _ => number
                .checked_sub(TABLE_BASE)
                .and_then(|i| self.table.get(usize::from(i)))
                .copied()
                .ok_or(Corrupt),
        }
    }

    /// Writes up to eight bytes at `pos`, stopping at `end`; returns the new position.
    fn apply(
        &mut self,
        bitmap: Bitmap,
        dst: &mut [u8],
        mut pos: usize,
        end: usize,
    ) -> Result<usize, DecodeError> {
        if bitmap.period_bytes > 0 {
            let mut le = [0; 2];
            for byte in le.iter_mut().take(bitmap.period_bytes.into()) {
                *byte = *self.bytes.get(self.meta1).ok_or(Corrupt)?;
                self.meta1 = self.meta1.checked_add(1).ok_or(Corrupt)?;
            }
            self.period = u16::from_le_bytes(le).into();
        }
        if self.period == 0 {
            return Err(Corrupt);
        }
        for i in 0..8 {
            if pos == end {
                break;
            }
            let byte = if bitmap.bits >> i & 1 == 1 {
                let literal = *self.bytes.get(self.data).ok_or(Corrupt)?;
                self.data = self.data.checked_add(1).ok_or(Corrupt)?;
                literal
            } else {
                let from = pos.checked_sub(self.period).ok_or(Corrupt)?;
                *dst.get(from).ok_or(Corrupt)?
            };
            *dst.get_mut(pos).ok_or(OutputTooSmall)? = byte;
            pos = pos.checked_add(1).ok_or(OutputTooSmall)?;
        }
        Ok(pos)
    }
}

/// Reads a little-endian 24-bit integer at `at`.
fn u24(bytes: &[u8], at: usize) -> Result<usize, DecodeError> {
    let end = at.checked_add(3).ok_or(Corrupt)?;
    match bytes.get(at..end) {
        Some(&[low, mid, high]) => {
            usize::try_from(u32::from_le_bytes([low, mid, high, 0])).map_err(|_| Corrupt)
        }
        _ => Err(Truncated),
    }
}
