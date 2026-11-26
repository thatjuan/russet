//! Transparent compression: the `com.apple.decmpfs` header, the chunk index of a file
//! whose payload is in its resource fork, and decoding chunks into a read buffer, in
//! parallel. The layouts are described in `docs/format/decmpfs.md`.
//!
//! `Volume` reads the attributes and calls these; they see the fork only through a read
//! callback, so they are tested here with hand-built forks.

use rayon::prelude::*;
use russet_codecs::Codec;

use std::cell::RefCell;

use crate::device::{ALIGN, AlignedBuf};
use crate::{Result, Unsupported, corrupt};

const ALIGN_U64: u64 = ALIGN as u64;

thread_local! {
    /// Each thread's buffer for the compressed bytes of one request, grown to the
    /// largest span it has read.
    static SPAN: RefCell<AlignedBuf> = RefCell::new(AlignedBuf::zeroed(0));
}

/// Uncompressed bytes per chunk; only a file's last chunk is shorter.
pub(crate) const CHUNK: u64 = 64 << 10;
const CHUNK_USIZE: usize = 64 << 10;
/// The length of the attribute's header: magic, type, uncompressed size.
const HEADER_LEN: usize = 16;
/// Limits that keep a hostile header from making the reader allocate: the largest file
/// size accepted, and the largest an inline payload may decode to.
const MAX_SIZE: u64 = 1 << 40;
const MAX_INLINE: u64 = 16 << 20;
/// The longest compressed chunk accepted. A chunk macOS could not shrink is stored at
/// 64 KiB plus its marker, so twice that is generous.
const MAX_CHUNK_LEN: u32 = 2 << 16;
/// The marker of a stored chunk of types 9 and 10. The codecs' own markers are handled
/// by `russet_codecs::decode`.
const STORED_MARKER: u8 = 0xCC;
/// Where the block table of a zlib resource fork (type 4) starts; its chunk offsets
/// count from here.
const ZLIB_TABLE: u64 = 260;

/// The fields of the attribute's header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    /// The compression type.
    pub kind: u32,
    /// The size of the uncompressed file.
    pub size: u64,
}

/// Parses the header at the start of a `com.apple.decmpfs` value. A size over 1 TiB is
/// `Corrupt`, whatever the type.
pub(crate) fn header(attr: &[u8], at: u64) -> Result<Header> {
    let bad = || corrupt("decmpfs header", at);
    let (head, _) = attr.split_first_chunk::<HEADER_LEN>().ok_or_else(bad)?;
    let (magic, rest) = head.split_first_chunk::<4>().ok_or_else(bad)?;
    let (kind, size) = rest.split_first_chunk::<4>().ok_or_else(bad)?;
    let size = u64::from_le_bytes(size.first_chunk::<8>().copied().ok_or_else(bad)?);
    if magic != b"fpmc" || size > MAX_SIZE {
        return Err(bad());
    }
    Ok(Header {
        kind: u32::from_le_bytes(*kind),
        size,
    })
}

/// Where a type keeps its compressed payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Payload {
    /// After the header, in the attribute itself: one chunk of any length.
    Inline,
    /// In the resource fork, behind a table of 32-bit offsets.
    OffsetTable,
    /// In the resource fork, as a classic resource file holding one `cmpf` resource.
    ResourceFile,
}

/// The codec (`None` for stored) and payload layout of compression type `kind`;
/// `Unsupported` for a type this reader does not decode.
pub(crate) fn codec(kind: u32) -> Result<(Option<Codec>, Payload)> {
    use Codec::*;
    use Payload::*;
    Ok(match kind {
        3 => (Some(Zlib), Inline),
        4 => (Some(Zlib), ResourceFile),
        7 => (Some(Lzvn), Inline),
        8 => (Some(Lzvn), OffsetTable),
        9 => (None, Inline),
        10 => (None, OffsetTable),
        11 => (Some(Lzfse), Inline),
        12 => (Some(Lzfse), OffsetTable),
        13 => (Some(Lzbitmap), Inline),
        14 => (Some(Lzbitmap), OffsetTable),
        other => return Err(Unsupported::CompressionType(other).into()),
    })
}

/// Whether compression type `kind` keeps its payload in the resource fork rather than in
/// `com.apple.decmpfs`; `Unsupported` for a type this reader does not decode.
pub fn payload_in_fork(kind: u32) -> Result<bool> {
    Ok(codec(kind)?.1 != Payload::Inline)
}

/// Decodes the inline payload of an attribute (`attr`, header included) to the file's
/// content. A size over 16 MiB is `Corrupt`.
pub(crate) fn decode_inline(codec: Option<Codec>, attr: &[u8], at: u64) -> Result<Vec<u8>> {
    let size = header(attr, at)?.size;
    if size > MAX_INLINE {
        return Err(corrupt("decmpfs inline size", at));
    }
    let mut out = vec![0; size as usize]; // at most 16 MiB
    let src = attr.get(HEADER_LEN..).unwrap_or_default();
    decode_chunk(codec, src, &mut out, at)?;
    Ok(out)
}

/// One compressed chunk: `len` bytes of the resource fork from `fork_offset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChunkRef {
    pub fork_offset: u64,
    pub len: u32,
}

impl ChunkRef {
    fn end(&self) -> u64 {
        self.fork_offset.saturating_add(u64::from(self.len))
    }
}

/// Reads the resource fork from an offset into a buffer, returning the bytes read,
/// short only at the fork's end.
pub(crate) type ForkRead<'a> = dyn FnMut(u64, &mut [u8]) -> Result<usize> + 'a;

/// Builds the chunk index of a file of `size` bytes from its resource fork of `fork_len`
/// bytes. The table must hold one chunk per 64 KiB of the size, back to back after the
/// table, each one inside the fork; anything else is `Corrupt`. The table is read in
/// pieces, so the index only grows as far as the fork holds a valid table.
pub(crate) fn chunk_index(
    payload: Payload,
    size: u64,
    fork_len: u64,
    read: &mut ForkRead,
    at: u64,
) -> Result<Vec<ChunkRef>> {
    let bad = || corrupt("compressed file's chunk table", at);
    let count = size.div_ceil(CHUNK);
    let mut chunks = Vec::new();
    let table_end = match payload {
        Payload::Inline => return Err(bad()),
        Payload::OffsetTable => {
            // `count + 1` offsets; chunk i runs from offset i to offset i + 1.
            let entries = count.checked_add(1).ok_or_else(bad)?;
            let mut prev: Option<u64> = None;
            for_each_entry::<4>(read, 0, entries, at, |entry| {
                let offset = u64::from(u32::from_le_bytes(entry));
                if let Some(start) = prev {
                    let len = offset.checked_sub(start).ok_or_else(bad)?;
                    let len = u32::try_from(len).map_err(|_| bad())?;
                    chunks.push(ChunkRef {
                        fork_offset: start,
                        len,
                    });
                }
                prev = Some(offset);
                Ok(())
            })?;
            entries.checked_mul(4).ok_or_else(bad)?
        }
        Payload::ResourceFile => {
            // The big-endian offset of the resource data, then at 260 the little-endian
            // chunk count and a pair of offset and length per chunk.
            let mut head = [0u8; 264];
            read_exact(read, 0, &mut head, at)?;
            let field = |at: usize| head.get(at..).and_then(|b| b.first_chunk::<4>().copied());
            let data_offset = field(0).map(u32::from_be_bytes);
            let stored_count = field(260).map(u32::from_le_bytes);
            if data_offset != Some(256) || stored_count.map(u64::from) != Some(count) {
                return Err(bad());
            }
            for_each_entry::<8>(read, 264, count, at, |entry| {
                let (offset, len) = entry.split_at(4);
                let word = |b: &[u8]| b.first_chunk::<4>().copied().map(u32::from_le_bytes);
                let (offset, len) = word(offset).zip(word(len)).ok_or_else(bad)?;
                chunks.push(ChunkRef {
                    fork_offset: ZLIB_TABLE.saturating_add(u64::from(offset)),
                    len,
                });
                Ok(())
            })?;
            count
                .checked_mul(8)
                .and_then(|n| n.checked_add(264))
                .ok_or_else(bad)?
        }
    };
    let mut end = table_end;
    for chunk in &chunks {
        if chunk.fork_offset != end || chunk.len == 0 || chunk.len > MAX_CHUNK_LEN {
            return Err(bad());
        }
        end = chunk.end();
    }
    if end > fork_len {
        return Err(bad());
    }
    Ok(chunks)
}

/// Calls `f` with each of `count` entries of `N` bytes from `start` in the fork.
fn for_each_entry<const N: usize>(
    read: &mut ForkRead,
    start: u64,
    count: u64,
    at: u64,
    mut f: impl FnMut([u8; N]) -> Result<()>,
) -> Result<()> {
    const PER_READ: u64 = 4096;
    let mut piece = vec![0u8; N.saturating_mul(PER_READ as usize)];
    let mut done = 0u64;
    while done < count {
        let n = count.saturating_sub(done).min(PER_READ) as usize; // at most PER_READ
        let bytes = piece.get_mut(..n.saturating_mul(N)).unwrap_or_default();
        let offset = done
            .checked_mul(N as u64)
            .and_then(|o| o.checked_add(start))
            .ok_or(corrupt("compressed file's chunk table", at))?;
        read_exact(read, offset, bytes, at)?;
        for entry in bytes.as_chunks::<N>().0 {
            f(*entry)?;
        }
        done = done.saturating_add(n as u64);
    }
    Ok(())
}

/// Fills `buf` from `offset` in the fork; a fork that ends first is `Corrupt`.
fn read_exact(read: &mut ForkRead, offset: u64, buf: &mut [u8], at: u64) -> Result<()> {
    if read(offset, buf)? != buf.len() {
        return Err(corrupt("compressed file's resource fork", at));
    }
    Ok(())
}

/// Fills `buf` with the file's content from `offset`, decoding each chunk the range
/// covers. `chunks` is the file's index and `size` its uncompressed size; the caller has
/// clipped `buf` to the file. All the chunks are read with one call to `read`, since
/// they lie back to back in the fork. A chunk wholly inside `buf` decodes in place; one
/// only partly wanted decodes into a 64 KiB scratch buffer. Chunks decode in parallel.
pub(crate) fn read_chunks(
    codec: Option<Codec>,
    chunks: &[ChunkRef],
    size: u64,
    offset: u64,
    buf: &mut [u8],
    read: &mut ForkRead,
    at: u64,
) -> Result<()> {
    let bad = || corrupt("compressed file's chunk table", at);
    let end = offset.checked_add(buf.len() as u64).ok_or_else(bad)?;
    if end > size {
        return Err(bad());
    }
    if buf.is_empty() {
        return Ok(());
    }
    let first = offset / CHUNK;
    let last = end.saturating_sub(1) / CHUNK;
    let wanted = usize::try_from(first)
        .ok()
        .zip(usize::try_from(last).ok())
        .and_then(|(a, b)| chunks.get(a..=b))
        .ok_or_else(bad)?;
    let (Some(head), Some(tail)) = (wanted.first(), wanted.last()) else {
        return Err(bad());
    };
    // The span is read as whole 4 KiB pages into an aligned buffer, so that the device
    // read lands in it directly. Each chunk is at most MAX_CHUNK_LEN, so the span is
    // bounded by the request.
    let skew = head.fork_offset % ALIGN_U64;
    let start = head.fork_offset.saturating_sub(skew);
    let span_len =
        usize::try_from(tail.end().saturating_sub(head.fork_offset)).map_err(|_| bad())?;
    let lead = skew as usize; // < ALIGN
    let wanted_len = span_len.checked_add(lead).ok_or_else(bad)?;
    let staged_len = wanted_len.checked_next_multiple_of(ALIGN).ok_or_else(bad)?;
    SPAN.with_borrow_mut(|staged| {
        if staged.len() < staged_len {
            *staged = AlignedBuf::zeroed(staged_len);
        }
        let staged = staged.get_mut(..staged_len).ok_or_else(bad)?;
        // Short only where the fork ends inside the last page.
        if read(start, staged)? < wanted_len {
            return Err(corrupt("compressed file's resource fork", at));
        }
        let compressed = staged.get(lead..wanted_len).ok_or_else(bad)?;

        // Pair each chunk's compressed bytes with its part of `buf`.
        let mut jobs = Vec::with_capacity(wanted.len());
        let (mut rest, mut pos) = (buf, offset);
        for (i, chunk) in (first..).zip(wanted) {
            let chunk_start = i.saturating_mul(CHUNK);
            let chunk_len = size.saturating_sub(chunk_start).min(CHUNK) as usize; // <= 64 KiB
            let skip = pos.saturating_sub(chunk_start) as usize; // < 64 KiB
            let take = chunk_len.saturating_sub(skip).min(rest.len());
            let (part, after) = rest.split_at_mut(take);
            let from = usize::try_from(chunk.fork_offset.saturating_sub(head.fork_offset))
                .map_err(|_| bad())?;
            let src = from
                .checked_add(chunk.len as usize)
                .and_then(|to| compressed.get(from..to))
                .ok_or_else(bad)?;
            jobs.push((src, part, skip, chunk_len));
            (rest, pos) = (after, pos.saturating_add(take as u64));
        }
        jobs.into_par_iter()
            .try_for_each(|(src, part, skip, chunk_len)| {
                if part.len() == chunk_len {
                    return decode_chunk(codec, src, part, at);
                }
                let mut scratch = vec![0u8; CHUNK_USIZE];
                let whole = scratch.get_mut(..chunk_len).ok_or_else(bad)?;
                decode_chunk(codec, src, whole, at)?;
                let wanted = skip
                    .checked_add(part.len())
                    .and_then(|to| whole.get(skip..to))
                    .ok_or_else(bad)?;
                part.copy_from_slice(wanted);
                Ok(())
            })
    })
}

/// Decodes one chunk into `dst`, which is exactly as long as the chunk's uncompressed
/// data; a chunk that decodes to any other length is `Corrupt`.
fn decode_chunk(codec: Option<Codec>, src: &[u8], dst: &mut [u8], at: u64) -> Result<()> {
    let bad = || corrupt("compressed chunk", at);
    let len = match codec {
        Some(codec) => russet_codecs::decode(codec, src, dst).map_err(|_| bad())?,
        None => match src.split_first() {
            Some((&STORED_MARKER, data)) if data.len() == dst.len() => {
                dst.copy_from_slice(data);
                data.len()
            }
            _ => return Err(bad()),
        },
    };
    if len != dst.len() {
        return Err(bad());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    fn attr(kind: u32, size: u64, payload: &[u8]) -> Vec<u8> {
        let mut a = b"fpmc".to_vec();
        a.extend(kind.to_le_bytes());
        a.extend(size.to_le_bytes());
        a.extend(payload);
        a
    }

    /// A stored-type fork (type 10) of `data`: the offset table, then each chunk behind
    /// its marker.
    fn stored_fork(data: &[u8]) -> Vec<u8> {
        let chunks: Vec<&[u8]> = data.chunks(CHUNK_USIZE).collect();
        let mut offset = 4 * (chunks.len() as u32 + 1);
        let mut fork = offset.to_le_bytes().to_vec();
        for c in &chunks {
            offset += c.len() as u32 + 1;
            fork.extend(offset.to_le_bytes());
        }
        for c in &chunks {
            fork.push(STORED_MARKER);
            fork.extend_from_slice(c);
        }
        fork
    }

    fn reader(fork: &[u8]) -> impl FnMut(u64, &mut [u8]) -> Result<usize> + '_ {
        move |offset, buf| {
            let src = fork.get(offset as usize..).unwrap_or_default();
            let n = src.len().min(buf.len());
            buf[..n].copy_from_slice(&src[..n]);
            Ok(n)
        }
    }

    #[test]
    fn headers_check_the_magic_and_the_size() {
        let a = attr(12, 5000, b"");
        assert_eq!(
            header(&a, 0).unwrap(),
            Header {
                kind: 12,
                size: 5000
            }
        );
        assert!(header(&a[..15], 0).is_err());
        assert!(header(&attr(12, (1 << 40) + 1, b""), 0).is_err());
        let mut wrong = a.clone();
        wrong[0] = b'x';
        assert!(header(&wrong, 0).is_err());
        assert!(matches!(
            codec(99),
            Err(Error::Unsupported(Unsupported::CompressionType(99)))
        ));
        // An inline type claiming more than 16 MiB is refused before allocating.
        assert!(decode_inline(None, &attr(9, 17 << 20, &[0xCC]), 0).is_err());
        assert_eq!(
            decode_inline(None, &attr(9, 3, b"\xCCabc"), 0).unwrap(),
            b"abc"
        );
    }

    #[test]
    fn ranges_across_chunks_decode_and_match() {
        let data: Vec<u8> = (0..3 * CHUNK_USIZE + 1000)
            .map(|i| (i * 7 % 251) as u8)
            .collect();
        let fork = stored_fork(&data);
        let size = data.len() as u64;
        let chunks = chunk_index(
            Payload::OffsetTable,
            size,
            fork.len() as u64,
            &mut reader(&fork),
            0,
        )
        .unwrap();
        assert_eq!(chunks.len(), 4);
        for (offset, len) in [
            (0, data.len()),
            (100, 10),
            (CHUNK_USIZE - 5, 10),      // the middle of one into the next
            (CHUNK_USIZE, CHUNK_USIZE), // exactly one chunk
            (CHUNK_USIZE / 2, 2 * CHUNK_USIZE), // part, whole, part
            (data.len() - 1, 1),
        ] {
            let mut buf = vec![0; len];
            read_chunks(
                None,
                &chunks,
                size,
                offset as u64,
                &mut buf,
                &mut reader(&fork),
                0,
            )
            .unwrap();
            assert_eq!(buf, &data[offset..offset + len], "{offset} {len}");
        }
    }

    #[test]
    fn bad_tables_are_corrupt() {
        let data = vec![5u8; 2 * CHUNK_USIZE];
        let fork = stored_fork(&data);
        let size = data.len() as u64;
        let index = |fork: &[u8], fork_len: u64, size: u64| {
            chunk_index(Payload::OffsetTable, size, fork_len, &mut reader(fork), 0)
        };
        assert!(index(&fork, fork.len() as u64, size).is_ok());
        // A chunk that points past the end of the fork.
        let mut outside = fork.clone();
        outside[8..12].copy_from_slice(&(fork.len() as u32 + 1).to_le_bytes());
        assert!(matches!(
            index(&outside, fork.len() as u64, size),
            Err(Error::Corrupt { .. })
        ));
        // Offsets that go backwards.
        let mut backwards = fork.clone();
        backwards[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert!(index(&backwards, fork.len() as u64, size).is_err());
        // A table with fewer chunks than the size needs.
        assert!(index(&fork, fork.len() as u64, size + 1).is_err());
        // A fork shorter than its table.
        assert!(index(&fork[..6], 6, size).is_err());
    }

    #[test]
    fn zlib_resource_files_index_from_their_block_table() {
        // Two chunks of 10 and 20 bytes; offsets count from byte 260.
        let mut fork = vec![0u8; 264 + 16 + 30];
        fork[..4].copy_from_slice(&256u32.to_be_bytes());
        fork[260..264].copy_from_slice(&2u32.to_le_bytes());
        for (i, (offset, len)) in [(20u32, 10u32), (30, 20)].into_iter().enumerate() {
            fork[264 + 8 * i..][..4].copy_from_slice(&offset.to_le_bytes());
            fork[268 + 8 * i..][..4].copy_from_slice(&len.to_le_bytes());
        }
        let len = fork.len() as u64;
        let chunks =
            chunk_index(Payload::ResourceFile, CHUNK + 1, len, &mut reader(&fork), 0).unwrap();
        assert_eq!(
            chunks,
            [
                ChunkRef {
                    fork_offset: 280,
                    len: 10
                },
                ChunkRef {
                    fork_offset: 290,
                    len: 20
                },
            ]
        );
        assert!(
            chunk_index(
                Payload::ResourceFile,
                CHUNK + 1,
                len - 1,
                &mut reader(&fork),
                0
            )
            .is_err()
        );
    }
}
