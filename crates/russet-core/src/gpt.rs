//! Finds the APFS partition on a disk that starts with a GUID partition table.
//!
//! Layout from the UEFI specification, with 512-byte sectors: the header at byte 512
//! starts with `EFI PART` and gives the entry array's first LBA (offset 72), entry
//! count (80) and entry size (84); each entry starts with the type GUID and has its
//! first LBA at offset 32.

use std::ops::Range;
use std::sync::Arc;

use crate::device::{ALIGN, AlignedBuf, BlockDevice, OffsetDevice};
use crate::{Result, Unsupported};

const SECTOR: u64 = 512;
const SIGNATURE: &[u8; 8] = b"EFI PART";
/// `7C3457EF-0000-11AA-AA11-00306543ECAC` as stored: the first three fields little-endian.
const APFS_TYPE: [u8; 16] = [
    0xEF, 0x57, 0x34, 0x7C, 0x00, 0x00, 0xAA, 0x11, 0xAA, 0x11, 0x00, 0x30, 0x65, 0x43, 0xEC, 0xAC,
];
/// Upper bound on how far into the disk the entry array may end.
const MAX_TABLE_BYTES: u64 = 2 << 20;

/// Returns the device the container lives on: the first APFS partition when `dev` starts
/// with a GPT, otherwise `dev` itself.
pub fn container_device(dev: Arc<dyn BlockDevice>) -> Result<Arc<dyn BlockDevice>> {
    Ok(match apfs_partition_offset(dev.as_ref())? {
        Some(offset) => Arc::new(OffsetDevice::new(dev, offset)),
        None => dev,
    })
}

/// The byte offset of the first APFS partition, or `None` when there is no GPT.
fn apfs_partition_offset(dev: &dyn BlockDevice) -> Result<Option<u64>> {
    Ok(apfs_partition_lbas(dev, false)?.map(|(first, _)| first.saturating_mul(SECTOR)))
}

/// The byte range of the first APFS partition. Writers use both bounds.
pub fn apfs_partition_range(dev: &dyn BlockDevice) -> Result<Option<Range<u64>>> {
    partition_range(dev, false)
}

/// An unreadable initial read may be block zero of a raw container. Once a GPT
/// signature is seen, its table must still be readable and yield an APFS partition.
pub(crate) fn recovery_partition_range(dev: &dyn BlockDevice) -> Result<Option<Range<u64>>> {
    partition_range(dev, true)
}

fn partition_range(
    dev: &dyn BlockDevice,
    allow_unreadable_head: bool,
) -> Result<Option<Range<u64>>> {
    let Some((first, last)) = apfs_partition_lbas(dev, allow_unreadable_head)? else {
        return Ok(None);
    };
    let start = first.saturating_mul(SECTOR);
    let end = last.checked_add(1).and_then(|n| n.checked_mul(SECTOR));
    end.filter(|&end| start < end && end <= dev.len())
        .map(|end| Some(start..end))
        .ok_or(Unsupported::NotApfs.into())
}

fn apfs_partition_lbas(
    dev: &dyn BlockDevice,
    allow_unreadable_head: bool,
) -> Result<Option<(u64, u64)>> {
    if dev.len() < ALIGN as u64 {
        return Ok(None);
    }
    let mut head = AlignedBuf::zeroed(ALIGN);
    if let Err(err) = dev.read_at(0, &mut head) {
        return if allow_unreadable_head {
            Ok(None)
        } else {
            Err(err.into())
        };
    }
    let header = head.get(512..512 + 92).unwrap_or_default();
    if header.get(..8) != Some(SIGNATURE) {
        return Ok(None);
    }
    let (Some(entries_lba), Some(count), Some(entry_size)) = (
        le::<8>(header, 72),
        le::<4>(header, 80),
        le::<4>(header, 84),
    ) else {
        return Err(Unsupported::NotApfs.into());
    };
    let entries_lba = u64::from_le_bytes(entries_lba);
    let count = u64::from(u32::from_le_bytes(count));
    let entry_size = u64::from(u32::from_le_bytes(entry_size));

    // Read from byte 0 to the end of the entry array, in whole 4 KiB units.
    let table_start = entries_lba.checked_mul(SECTOR);
    let table_end = count
        .checked_mul(entry_size)
        .zip(table_start)
        .and_then(|(len, start)| start.checked_add(len));
    let span = table_end.and_then(|end| end.checked_next_multiple_of(ALIGN as u64));
    let (Some(table_start), Some(table_end), Some(span)) = (table_start, table_end, span) else {
        return Err(Unsupported::NotApfs.into());
    };
    if entry_size < 48 || span > MAX_TABLE_BYTES || span > dev.len() {
        return Err(Unsupported::NotApfs.into());
    }
    let mut table = AlignedBuf::zeroed(span as usize); // span <= MAX_TABLE_BYTES
    dev.read_at(0, &mut table)?;

    let entries = table
        .get(table_start as usize..table_end as usize)
        .unwrap_or_default()
        .chunks_exact(entry_size as usize);
    for entry in entries {
        if entry.get(..16) == Some(&APFS_TYPE[..]) {
            let lba = |at| le::<8>(entry, at).map(u64::from_le_bytes);
            return lba(32)
                .zip(lba(40))
                .filter(|(first, _)| {
                    first
                        .checked_mul(SECTOR)
                        .is_some_and(|start| !allow_unreadable_head || start >= table_end)
                })
                .map(Some)
                .ok_or(Unsupported::NotApfs.into());
        }
    }
    Err(Unsupported::NotApfs.into())
}

/// The `N` bytes at `at`, if there are that many.
fn le<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk::<N>().copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemDevice;

    /// A disk with a GPT whose second entry is an APFS partition at LBA 40.
    fn gpt_disk() -> Vec<u8> {
        let mut disk = vec![0u8; 64 * 512];
        disk[512..520].copy_from_slice(SIGNATURE);
        disk[512 + 72..512 + 80].copy_from_slice(&2u64.to_le_bytes());
        disk[512 + 80..512 + 84].copy_from_slice(&128u32.to_le_bytes());
        disk[512 + 84..512 + 88].copy_from_slice(&128u32.to_le_bytes());
        let entry = 2 * 512 + 128;
        disk[entry..entry + 16].copy_from_slice(&APFS_TYPE);
        disk[entry + 32..entry + 40].copy_from_slice(&40u64.to_le_bytes());
        disk[entry + 40..entry + 48].copy_from_slice(&63u64.to_le_bytes());
        disk
    }

    #[test]
    fn finds_the_apfs_partition() {
        let dev = MemDevice::new(gpt_disk());
        assert_eq!(apfs_partition_offset(&dev).unwrap(), Some(40 * 512));
        assert_eq!(
            apfs_partition_range(&dev).unwrap(),
            Some(40 * 512..64 * 512)
        );
    }

    #[test]
    fn no_gpt_means_the_container_is_at_byte_zero() {
        let dev = MemDevice::new(vec![0u8; 8192]);
        assert_eq!(apfs_partition_offset(&dev).unwrap(), None);
    }

    #[test]
    fn a_gpt_without_apfs_is_refused() {
        let mut disk = gpt_disk();
        disk[2 * 512 + 128] = 0;
        assert!(apfs_partition_offset(&MemDevice::new(disk)).is_err());
    }
}
