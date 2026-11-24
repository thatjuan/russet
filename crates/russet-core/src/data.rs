//! File data: a stream's extents, their layout on the device (`Mapping`), and reading
//! that layout into a buffer, decrypting by `crypto_id` on encrypted volumes.
//!
//! `Volume` loads the extents and calls these functions; they need nothing else from
//! the catalog, so they are tested here with hand-built extents and devices.

use std::cmp::Ordering;

use zerocopy::{FromBytes, IntoBytes};

use crate::catalog::{key_header, split_key};
use crate::crypto::Xts;
use crate::crypto::xts::UNIT;
use crate::device::{ALIGN, AlignedBuf, Blocks};
use crate::ondisk::catalog::{
    FILE_EXTENT_LEN_MASK, FextKey, FextVal, FileExtentVal, TYPE_FILE_EXTENT,
};
use crate::{Error, Result, corrupt};

const UNIT_U64: u64 = UNIT as u64;
/// The most a read stages through memory when the caller's buffer is not 4096-aligned.
const BOUNCE_MAX: usize = 1 << 20;

/// A data stream: the identifier that owns its extent records (an inode's `private_id`
/// for file content, or the identifier an attribute stored as a stream names) and its
/// size in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamId {
    pub id: u64,
    pub size: u64,
}

/// One piece of the physical layout of a stream's byte range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapping {
    /// Reads as zeros.
    Hole { len: u64 },
    /// `len` bytes at `device_offset` from the container's start. `tweak` is the XTS
    /// unit number of the 512-byte unit holding the first byte, `None` for plaintext;
    /// the units after it count up from there.
    Data {
        device_offset: u64,
        len: u64,
        tweak: Option<u64>,
    },
}

impl Mapping {
    pub fn len(&self) -> u64 {
        match *self {
            Mapping::Hole { len } | Mapping::Data { len, .. } => len,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One extent record: `len` bytes of the stream from `logical` stored from block `phys`
/// (0 for a hole). `crypto_id` is the tweak of the first block, in blocks, or 0 for
/// plaintext.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub logical: u64,
    pub len: u64,
    pub phys: u64,
    pub crypto_id: u64,
}

/// What `map_extents` needs to know about the volume.
pub(crate) struct Layout {
    pub block_size: u32,
    pub device_len: u64,
    /// Whether nonzero `crypto_id`s mean ciphertext.
    pub encrypted: bool,
}

/// Decodes one record of an extent tree into its owning stream and the extent.
pub(crate) type DecodeExtent = fn(&[u8], &[u8], u64) -> Result<Option<(u64, Extent)>>;

/// The catalog key of stream `id`'s extent at byte `logical`.
pub(crate) fn extent_key(id: u64, logical: u64) -> Vec<u8> {
    let mut key = key_header(id, TYPE_FILE_EXTENT).to_vec();
    key.extend_from_slice(&logical.to_le_bytes());
    key
}

/// Decodes a catalog record as a file extent and its owning stream; `None` for a record
/// of another type.
pub(crate) fn catalog_extent(key: &[u8], val: &[u8], at: u64) -> Result<Option<(u64, Extent)>> {
    let Some((owner, TYPE_FILE_EXTENT, tail)) = split_key(key) else {
        return Ok(None);
    };
    let bad = || corrupt("file extent record", at);
    let logical = tail.first_chunk::<8>().ok_or_else(bad)?;
    let (val, _) = FileExtentVal::ref_from_prefix(val).map_err(|_| bad())?;
    Ok(Some((
        owner,
        Extent {
            logical: u64::from_le_bytes(*logical),
            len: val.len_and_flags.get() & FILE_EXTENT_LEN_MASK,
            phys: val.phys_block_num.get(),
            crypto_id: val.crypto_id.get(),
        },
    )))
}

/// The file-extent tree key of stream `id`'s extent at byte `logical`.
pub(crate) fn fext_key(id: u64, logical: u64) -> Vec<u8> {
    let key = FextKey {
        private_id: id.into(),
        logical_addr: logical.into(),
    };
    key.as_bytes().to_vec()
}

/// Decodes a record of a sealed volume's file-extent tree. Its extents are plaintext.
pub(crate) fn fext_extent(key: &[u8], val: &[u8], at: u64) -> Result<Option<(u64, Extent)>> {
    let bad = || corrupt("file extent tree record", at);
    let key = FextKey::ref_from_bytes(key).map_err(|_| bad())?;
    let (val, _) = FextVal::ref_from_prefix(val).map_err(|_| bad())?;
    Ok(Some((
        key.private_id.get(),
        Extent {
            logical: key.logical_addr.get(),
            len: val.len_and_flags.get() & FILE_EXTENT_LEN_MASK,
            phys: val.phys_block_num.get(),
            crypto_id: 0,
        },
    )))
}

/// The order of the file-extent tree: stream identifier, then logical offset.
pub(crate) fn compare_fext_keys(a: &[u8], b: &[u8]) -> Ordering {
    let fields = |k: &[u8]| {
        FextKey::ref_from_bytes(k)
            .map(|k| (k.private_id.get(), k.logical_addr.get()))
            .unwrap_or_default()
    };
    fields(a).cmp(&fields(b))
}

/// Checks that extents, in key order, do not overlap, and drops empty ones.
pub(crate) fn check_extents(mut extents: Vec<Extent>, at: u64) -> Result<Vec<Extent>> {
    extents.retain(|e| e.len != 0);
    for pair in extents.windows(2) {
        let [a, b] = pair else { continue };
        let end = a.logical.checked_add(a.len);
        if end.is_none_or(|end| end > b.logical) {
            return Err(corrupt("file extents", at));
        }
    }
    Ok(extents)
}

/// Appends to `out` the layout of `[offset, offset + len)` of a stream of `size` bytes,
/// clipped to the size. Past the last extent is a hole. Neighbours that are contiguous
/// on the device, with tweaks that follow on, are merged, with `out`'s last entry too.
/// An extent that reaches past the device is `Corrupt`.
pub(crate) fn map_extents(
    extents: &[Extent],
    size: u64,
    offset: u64,
    len: u64,
    layout: &Layout,
    out: &mut Vec<Mapping>,
) -> Result<()> {
    let bs = u64::from(layout.block_size);
    let end = offset.saturating_add(len).min(size);
    let mut pos = offset;
    let mut next = extents.partition_point(|e| e.logical.saturating_add(e.len) <= pos);
    while pos < end {
        let piece = match extents.get(next) {
            Some(e) if e.logical <= pos => {
                next = next.saturating_add(1);
                let bad = || corrupt("file extent", e.phys);
                let stop = e.logical.saturating_add(e.len).min(end);
                let (within, len) = (pos.saturating_sub(e.logical), stop.saturating_sub(pos));
                if e.phys == 0 {
                    Mapping::Hole { len }
                } else {
                    let device_offset = e
                        .phys
                        .checked_mul(bs)
                        .and_then(|start| start.checked_add(within))
                        .filter(|start| {
                            start
                                .checked_add(len)
                                .is_some_and(|end| end <= layout.device_len)
                        })
                        .ok_or_else(bad)?;
                    // The unit of byte `within`: crypto_id × units per block, plus
                    // within / 512, since the block size is a multiple of 512.
                    let tweak = match layout.encrypted && e.crypto_id != 0 {
                        true => Some(
                            e.crypto_id
                                .checked_mul(bs / UNIT_U64)
                                .and_then(|t| t.checked_add(within / UNIT_U64))
                                .ok_or_else(bad)?,
                        ),
                        false => None,
                    };
                    Mapping::Data {
                        device_offset,
                        len,
                        tweak,
                    }
                }
            }
            following => {
                let stop = following.map_or(end, |e| e.logical.min(end));
                Mapping::Hole {
                    len: stop.saturating_sub(pos),
                }
            }
        };
        pos = pos.saturating_add(piece.len());
        push_merged(out, piece);
    }
    Ok(())
}

fn push_merged(out: &mut Vec<Mapping>, piece: Mapping) {
    match (out.last_mut(), piece) {
        (Some(Mapping::Hole { len }), Mapping::Hole { len: more }) => {
            *len = len.saturating_add(more);
        }
        (
            Some(Mapping::Data {
                device_offset,
                len,
                tweak,
            }),
            Mapping::Data {
                device_offset: next,
                len: more,
                tweak: next_tweak,
            },
        ) if device_offset.checked_add(*len) == Some(next)
            && follows(*device_offset, *tweak, next, next_tweak) =>
        {
            *len = len.saturating_add(more);
        }
        _ => out.push(piece),
    }
}

/// Whether the unit at device byte `next` has tweak `next_tweak` when counting on from
/// tweak `tweak` at device byte `start`.
fn follows(start: u64, tweak: Option<u64>, next: u64, next_tweak: Option<u64>) -> bool {
    match (tweak, next_tweak) {
        (None, None) => true,
        (Some(t), Some(n)) => {
            t.checked_add((next / UNIT_U64).saturating_sub(start / UNIT_U64)) == Some(n)
        }
        _ => false,
    }
}

/// Fills the start of `buf` with the bytes `mappings` describe, which must total at most
/// `buf.len()`: zeros for holes, device bytes for data, decrypted in place with `xts`
/// where a mapping has a tweak (`Locked` without one). Whole aligned blocks are read
/// straight into `buf` when it is 4096-aligned; anything else goes through one bounce
/// buffer per call. Where `buf` has room past the total, the last mapping is read on to
/// the end of its block, so that a file's partial last block is read straight in too;
/// the bytes past the total are then garbage.
pub(crate) fn read_mappings(
    blocks: &Blocks,
    xts: Option<&Xts>,
    mappings: &[Mapping],
    buf: &mut [u8],
) -> Result<()> {
    let mut bounce = Bounce(None);
    let mut done = 0usize;
    let last = mappings.len().saturating_sub(1);
    for (i, mapping) in mappings.iter().enumerate() {
        let len = usize::try_from(mapping.len()).map_err(|_| corrupt("file extent", 0))?;
        let len = match *mapping {
            Mapping::Data { device_offset, .. } if i == last => {
                padded(blocks, device_offset, len, buf.len().saturating_sub(done))
            }
            _ => len,
        };
        let end = done.checked_add(len).ok_or(corrupt("file extent", 0))?;
        let part = buf
            .get_mut(done..end)
            .ok_or(Error::Io(std::io::ErrorKind::InvalidInput.into()))?;
        match *mapping {
            Mapping::Hole { .. } => part.fill(0),
            Mapping::Data {
                device_offset,
                tweak,
                ..
            } => read_data(blocks, xts, device_offset, tweak, part, &mut bounce)?,
        }
        done = end;
    }
    Ok(())
}

/// `len` rounded up so that a read from `device_offset` ends on a block boundary, if that
/// fits in `room` and on the device; `len` otherwise.
fn padded(blocks: &Blocks, device_offset: u64, len: usize, room: usize) -> usize {
    let bs = u64::from(blocks.block_size());
    device_offset
        .checked_add(len as u64)
        .and_then(|end| end.checked_next_multiple_of(bs))
        .filter(|&end| end <= blocks.device_len())
        .and_then(|end| usize::try_from(end.saturating_sub(device_offset)).ok())
        .filter(|&padded| padded <= room)
        .unwrap_or(len)
}

/// A staging buffer allocated on first use and grown at most to `BOUNCE_MAX`.
struct Bounce(Option<AlignedBuf>);

impl Bounce {
    fn get(&mut self, len: usize) -> &mut [u8] {
        if self.0.as_ref().is_none_or(|b| b.len() < len) {
            self.0 = Some(AlignedBuf::zeroed(len));
        }
        self.0
            .as_deref_mut()
            .and_then(|b| b.get_mut(..len))
            .unwrap_or_default()
    }
}

/// Reads `out.len()` bytes from `device_offset`, whose first unit has tweak `tweak`.
fn read_data(
    blocks: &Blocks,
    xts: Option<&Xts>,
    device_offset: u64,
    tweak: Option<u64>,
    out: &mut [u8],
    bounce: &mut Bounce,
) -> Result<()> {
    let bs = blocks.block_size() as usize;
    let bs64 = u64::from(blocks.block_size());
    let mut done = 0usize;
    while let Some(dst) = out.get_mut(done..).filter(|d| !d.is_empty()) {
        let pos = device_offset.saturating_add(done as u64);
        let skew = pos.checked_rem(bs64).unwrap_or(0) as usize; // < block size
        let block_start = pos.saturating_sub(skew as u64);
        let block = block_start.checked_div(bs64).unwrap_or(0);
        // The tweak of the first unit of the block at `block_start`.
        let unit = match tweak {
            None => None,
            Some(t) => Some(
                t.checked_add(block_start / UNIT_U64)
                    .and_then(|t| t.checked_sub(device_offset / UNIT_U64))
                    .ok_or(corrupt("file extent", block))?,
            ),
        };
        let whole = dst.len().checked_div(bs).unwrap_or(0).saturating_mul(bs);
        let n = if skew == 0 && whole > 0 {
            let run = dst.get_mut(..whole).unwrap_or_default();
            if run.as_ptr().addr().is_multiple_of(ALIGN) {
                blocks.read_into(block_start, run, "file extent", block)?;
                decrypt(xts, unit, run)?;
                whole
            } else {
                let chunk = BOUNCE_MAX
                    .checked_div(bs)
                    .unwrap_or(0)
                    .max(1)
                    .saturating_mul(bs);
                let n = whole.min(chunk);
                let staged = bounce.get(n);
                blocks.read_into(block_start, staged, "file extent", block)?;
                decrypt(xts, unit, staged)?;
                copy(staged, run)
            }
        } else {
            // A partial block at either end: read and decrypt it whole, keep the part.
            let staged = bounce.get(bs);
            blocks.read_into(block_start, staged, "file extent", block)?;
            decrypt(xts, unit, staged)?;
            copy(staged.get(skew..).unwrap_or_default(), dst)
        };
        done = done.saturating_add(n);
    }
    Ok(())
}

/// Copies as much of `src` as fits into `dst`, returning the count.
fn copy(src: &[u8], dst: &mut [u8]) -> usize {
    let n = src.len().min(dst.len());
    if let (Some(d), Some(s)) = (dst.get_mut(..n), src.get(..n)) {
        d.copy_from_slice(s);
    }
    n
}

fn decrypt(xts: Option<&Xts>, unit: Option<u64>, data: &mut [u8]) -> Result<()> {
    match (unit, xts) {
        (None, _) => Ok(()),
        (Some(unit), Some(xts)) => {
            xts.decrypt_units(unit, data);
            Ok(())
        }
        (Some(_), None) => Err(Error::Locked),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::MemDevice;

    const BS: u64 = 4096;

    fn layout(encrypted: bool) -> Layout {
        Layout {
            block_size: BS as u32,
            device_len: 64 * BS,
            encrypted,
        }
    }

    fn extent(logical: u64, len: u64, phys: u64, crypto_id: u64) -> Extent {
        Extent {
            logical,
            len,
            phys,
            crypto_id,
        }
    }

    /// `map_extents` into a new list.
    fn map_extents(
        extents: &[Extent],
        size: u64,
        offset: u64,
        len: u64,
        layout: &Layout,
    ) -> Result<Vec<Mapping>> {
        let mut out = Vec::new();
        super::map_extents(extents, size, offset, len, layout, &mut out)?;
        Ok(out)
    }

    fn data(device_offset: u64, len: u64, tweak: Option<u64>) -> Mapping {
        Mapping::Data {
            device_offset,
            len,
            tweak,
        }
    }

    #[test]
    fn holes_fill_gaps_and_the_tail_and_merge() {
        // A hole extent, a gap, one block of data, then nothing up to the size.
        let extents = [extent(0, BS, 0, 0), extent(2 * BS, BS, 10, 0)];
        let maps = map_extents(&extents, 5 * BS, 0, u64::MAX, &layout(false)).unwrap();
        assert_eq!(
            maps,
            [
                Mapping::Hole { len: 2 * BS },
                data(10 * BS, BS, None),
                Mapping::Hole { len: 2 * BS },
            ]
        );
        // Clipped to the size, and starting mid-extent.
        let maps = map_extents(&extents, 2 * BS + 10, 2 * BS + 3, 100, &layout(false)).unwrap();
        assert_eq!(maps, [data(10 * BS + 3, 7, None)]);
        assert!(
            map_extents(&extents, BS, BS, 1, &layout(false))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn contiguous_extents_merge_only_when_their_tweaks_follow() {
        let extents = [
            extent(0, BS, 10, 10),
            extent(BS, 2 * BS, 11, 11),
            // Contiguous on the device, but the tweak jumps: a separate mapping.
            extent(3 * BS, BS, 13, 40),
        ];
        let maps = map_extents(&extents, 4 * BS, 512, 4 * BS, &layout(true)).unwrap();
        assert_eq!(
            maps,
            [
                data(10 * BS + 512, 3 * BS - 512, Some(10 * 8 + 1)),
                data(13 * BS, BS, Some(40 * 8)),
            ]
        );
        // Plaintext volumes ignore crypto_id, so all three merge.
        let maps = map_extents(&extents, 4 * BS, 0, 4 * BS, &layout(false)).unwrap();
        assert_eq!(maps, [data(10 * BS, 4 * BS, None)]);
    }

    #[test]
    fn extents_past_the_device_or_overlapping_are_corrupt() {
        let past = [extent(0, 2 * BS, 63, 0)];
        assert!(matches!(
            map_extents(&past, 2 * BS, 0, 2 * BS, &layout(false)),
            Err(Error::Corrupt { block: 63, .. })
        ));
        let huge = [extent(0, BS, u64::MAX / 2, 0)];
        assert!(map_extents(&huge, BS, 0, BS, &layout(false)).is_err());
        let overlapping = vec![extent(0, 2 * BS, 1, 0), extent(BS, BS, 5, 0)];
        assert!(check_extents(overlapping, 0).is_err());
    }

    #[test]
    fn catalog_extent_records_decode() {
        let key = extent_key(0x30, 2 * BS);
        let mut val = Vec::new();
        for field in [(0xab << 56) | (3 * BS), 77, 78] {
            val.extend(u64::to_le_bytes(field));
        }
        let decoded = catalog_extent(&key, &val, 0).unwrap();
        assert_eq!(decoded, Some((0x30, extent(2 * BS, 3 * BS, 77, 78))));
        assert!(catalog_extent(&key, &val[..16], 0).is_err());
        let inode = key_header(0x30, crate::ondisk::catalog::TYPE_INODE);
        assert_eq!(catalog_extent(&inode, &val, 0).unwrap(), None);
    }

    #[test]
    fn sealed_extents_come_from_the_file_extent_tree() {
        // A one-node file-extent tree with fixed 16-byte keys and values, holding two
        // extents of stream 5 and one of stream 6.
        let record = |id, logical, len, phys| {
            let key: [u8; 16] = fext_key(id, logical).try_into().unwrap();
            let mut val = [0u8; 16];
            val[..8].copy_from_slice(&u64::to_le_bytes(len));
            val[8..].copy_from_slice(&u64::to_le_bytes(phys));
            (key, val)
        };
        let leaf = crate::btree::tests::fixed_leaf(&[
            record(5, 0, BS, 40),
            record(5, BS, 2 * BS, 50),
            record(6, 0, BS, 60),
        ]);
        let mut image = vec![0u8; BS as usize];
        image.extend(leaf);
        let blocks = Blocks::new(Arc::new(MemDevice::new(image)), BS as u32);
        let tree = crate::btree::BTree::open(
            blocks,
            crate::cache::node_cache(1 << 20),
            1,
            compare_fext_keys,
            Ok,
        )
        .unwrap();

        let mut found = Vec::new();
        tree.scan(&fext_key(5, 0), |k, v, at| {
            Ok(match fext_extent(k, v, at)? {
                Some((5, e)) => {
                    found.push(e);
                    true
                }
                _ => false,
            })
        })
        .unwrap();
        assert_eq!(found, [extent(0, BS, 40, 0), extent(BS, 2 * BS, 50, 0)]);
        assert!(fext_extent(&[0; 15], &[0; 16], 0).is_err());
    }

    fn device() -> (Blocks, Vec<u8>) {
        let bytes: Vec<u8> = (0..64 * BS).map(|i| (i * 7 % 251) as u8).collect();
        let blocks = Blocks::new(Arc::new(MemDevice::new(bytes.clone())), BS as u32);
        (blocks, bytes)
    }

    /// Reads `[offset, offset + len)` of a stream into a buffer that starts `shift`
    /// bytes past a 4096-byte boundary.
    fn read(
        blocks: &Blocks,
        xts: Option<&Xts>,
        extents: &[Extent],
        size: u64,
        offset: u64,
        len: usize,
        shift: usize,
    ) -> Vec<u8> {
        let lay = Layout {
            encrypted: xts.is_some(),
            ..layout(false)
        };
        let maps = map_extents(extents, size, offset, len as u64, &lay).unwrap();
        let total: u64 = maps.iter().map(Mapping::len).sum();
        let mut buf = AlignedBuf::zeroed(len + shift + ALIGN);
        let out = &mut buf[shift..shift + total as usize];
        read_mappings(blocks, xts, &maps, out).unwrap();
        out.to_vec()
    }

    #[test]
    fn reads_match_the_device_at_any_offset_and_alignment() {
        let (blocks, bytes) = device();
        let extents = [extent(0, 3 * BS, 5, 0), extent(4 * BS, 4 * BS, 20, 0)];
        let size = 8 * BS - 100;
        let mut expected = vec![0u8; size as usize];
        expected[..3 * BS as usize].copy_from_slice(&bytes[5 * BS as usize..8 * BS as usize]);
        expected[4 * BS as usize..]
            .copy_from_slice(&bytes[20 * BS as usize..][..size as usize - 4 * BS as usize]);
        for (offset, len) in [
            (0, size as usize),
            (1, 5000),
            (BS - 1, 2 * BS as usize + 2),
            (3 * BS - 10, 20),
            (size - 5, 100),
        ] {
            for shift in [0, 1] {
                let got = read(&blocks, None, &extents, size, offset, len, shift);
                let end = (offset as usize + len).min(size as usize);
                assert_eq!(
                    got,
                    &expected[offset as usize..end],
                    "{offset} {len} {shift}"
                );
            }
        }
    }

    #[test]
    fn a_partial_last_block_is_read_whole_into_spare_room() {
        let (blocks, bytes) = device();
        let maps = map_extents(&[extent(0, BS, 5, 0)], 100, 0, BS, &layout(false)).unwrap();
        let mut buf = AlignedBuf::zeroed(BS as usize);
        read_mappings(&blocks, None, &maps, &mut buf).unwrap();
        // The whole block arrived, past the 100 bytes asked for.
        assert_eq!(&buf[..], &bytes[5 * BS as usize..6 * BS as usize]);
    }

    #[test]
    fn encrypted_extents_decrypt_with_the_tweak_from_crypto_id() {
        let (blocks, bytes) = device();
        let xts = Xts::new(&[1; 16], &[2; 16]);
        // crypto_id differs from the physical block, as after a CoreStorage conversion.
        let extents = [extent(0, 2 * BS, 30, 7), extent(2 * BS, BS, 32, 9)];
        let mut expected = bytes[30 * BS as usize..33 * BS as usize].to_vec();
        let (first, second) = expected.split_at_mut(2 * BS as usize);
        xts.decrypt_units(7 * 8, first);
        xts.decrypt_units(9 * 8, second);
        for (offset, len, shift) in [(0, 3 * BS as usize, 0), (700, 9000, 0), (BS + 513, 100, 3)] {
            let got = read(&blocks, Some(&xts), &extents, 3 * BS, offset, len, shift);
            assert_eq!(
                got,
                &expected[offset as usize..][..len],
                "{offset} {len} {shift}"
            );
        }
        // Ciphertext without a key is Locked.
        let maps = map_extents(&extents, 3 * BS, 0, BS, &layout(true)).unwrap();
        let mut buf = AlignedBuf::zeroed(BS as usize);
        assert!(matches!(
            read_mappings(&blocks, None, &maps, &mut buf),
            Err(Error::Locked)
        ));
    }
}
