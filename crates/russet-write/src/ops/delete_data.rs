//! Last-reference deletion for inode streams and streamed attributes. Physical
//! records can be wider or narrower than the catalog extents that refer to them.

use std::collections::BTreeMap;
use std::ops::Range;

use russet_core::ondisk::catalog::{
    FILE_EXTENT_LEN_MASK, FileExtentVal, PHYSICAL_EXTENT_LEN_MASK, PHYSICAL_EXTENT_NEW,
    PhysicalExtentVal, TYPE_DSTREAM_ID, TYPE_FILE_EXTENT, TYPE_PHYSICAL_EXTENT, XATTR_DATA_STREAM,
    XattrDstream, XattrVal,
};

use super::*;
use crate::alloc::Extent;
use crate::btree::Record;

pub(super) fn remove_inode_data(
    tx: &mut Txn,
    inode: &Inode,
    has_stream: bool,
    attrs: &[Record],
) -> Result<(), Error> {
    let mut streams = BTreeSet::new();
    if has_stream {
        let key = key_header(inode.private_id, TYPE_DSTREAM_ID);
        let refs = tx
            .catalog()
            .get(&key)?
            .and_then(|r| r.value)
            .and_then(|v| <[u8; 4]>::try_from(v).ok())
            .map(u32::from_le_bytes)
            .filter(|&refs| refs != 0)
            .ok_or(Error::Corrupt("inode stream reference count"))?;
        if refs == 1 {
            tx.catalog_mut().remove(&key)?;
            streams.insert(inode.private_id);
        } else {
            let refs = refs.checked_sub(1).ok_or(Error::Overflow)?;
            tx.catalog_mut()
                .replace(&key, Some(refs.to_le_bytes().to_vec()))?;
        }
    }
    for attr in attrs {
        let val = attr.value.as_deref().ok_or(Error::Corrupt("attribute"))?;
        let (header, bytes) =
            XattrVal::ref_from_prefix(val).map_err(|_| Error::Corrupt("attribute"))?;
        if header.flags.get() & XATTR_DATA_STREAM != 0 {
            let stream = XattrDstream::ref_from_bytes(bytes)
                .map_err(|_| Error::Corrupt("attribute stream"))?;
            if !streams.insert(stream.xattr_obj_id.get()) {
                return Err(Error::Corrupt("duplicate attribute stream"));
            }
        }
    }

    remove_streams(tx, streams)?;
    tx.files.remove(&inode.id);
    Ok(())
}

/// Removes the file extents of `streams`, their last references, and retires or
/// releases the blocks that reach zero.
pub(super) fn remove_streams(tx: &mut Txn, streams: BTreeSet<u64>) -> Result<(), Error> {
    let mut records = Vec::new();
    for stream in streams {
        records.extend(records_of_type(tx, stream, TYPE_FILE_EXTENT)?);
    }
    remove_file_extents(tx, &records)
}

fn file_extent(record: &Record) -> Result<FileExtentVal, Error> {
    record
        .value
        .as_deref()
        .and_then(|v| FileExtentVal::read_from_bytes(v).ok())
        .ok_or(Error::Corrupt("file extent"))
}

fn remove_file_extents(tx: &mut Txn, records: &[Record]) -> Result<(), Error> {
    let mut cuts = BTreeMap::new();
    for record in records {
        let extent = file_extent(record)?;
        let start = extent.phys_block_num.get();
        if start != 0 {
            let blocks =
                (extent.len_and_flags.get() & FILE_EXTENT_LEN_MASK).div_ceil(tx.block_size());
            let end = start.checked_add(blocks).ok_or(Error::Overflow)?;
            cut_physical(tx, &mut cuts, start..end, 1)?;
        }
        tx.catalog_mut().remove(&record.key)?;
    }
    let (mut release, mut retire) = (Vec::new(), Vec::new());
    for (start, cut) in cuts {
        cut.apply(tx, start, &mut release, &mut retire)?;
    }
    tx.update_file_extents(&release, &retire)
        .map_err(Error::from)
}

pub(super) fn records_of_type(tx: &Txn, oid: u64, kind: u8) -> Result<Vec<Record>, Error> {
    let mut records = Vec::new();
    tx.catalog().scan(&key_header(oid, kind), |r| {
        if !matches!(split_key(&r.key), Some((id, ty, _)) if id == oid && ty == kind) {
            return false;
        }
        records.push(r.clone());
        true
    })?;
    Ok(records)
}

/// Each range contributes one reference while it crosses a physical record. Store
/// the changes at its boundaries so large contiguous allocations stay compact.
pub(super) struct PhysicalCut {
    value: PhysicalExtentVal,
    changes: BTreeMap<u64, i64>,
}

pub(super) fn cut_physical(
    tx: &Txn,
    cuts: &mut BTreeMap<u64, PhysicalCut>,
    range: Range<u64>,
    removed_refs: i64,
) -> Result<(), Error> {
    let mut at = range.start;
    while at < range.end {
        let record = tx
            .extentref()
            .at_or_before(&key_header(at, TYPE_PHYSICAL_EXTENT))?
            .ok_or(Error::Corrupt("missing physical extent"))?;
        let (start, TYPE_PHYSICAL_EXTENT, []) =
            split_key(&record.key).ok_or(Error::Corrupt("physical extent key"))?
        else {
            return Err(Error::Corrupt("physical extent key"));
        };
        let value = record
            .value
            .as_deref()
            .and_then(|v| PhysicalExtentVal::read_from_bytes(v).ok())
            .ok_or(Error::Corrupt("physical extent value"))?;
        if value.len_and_kind.get() & !PHYSICAL_EXTENT_LEN_MASK != PHYSICAL_EXTENT_NEW {
            return Err(Error::NotPermitted);
        }
        let end = start
            .checked_add(value.len_and_kind.get() & PHYSICAL_EXTENT_LEN_MASK)
            .ok_or(Error::Overflow)?
            .min(range.end);
        if end <= at {
            return Err(Error::Corrupt("file extent crosses unowned blocks"));
        }
        let changes = &mut cuts
            .entry(start)
            .or_insert_with(|| PhysicalCut {
                value,
                changes: BTreeMap::new(),
            })
            .changes;
        for (pos, delta) in [(at, removed_refs), (end, removed_refs.saturating_neg())] {
            let count = changes.entry(pos).or_default();
            *count = count.checked_add(delta).ok_or(Error::Overflow)?;
        }
        at = end;
    }
    Ok(())
}

impl PhysicalCut {
    pub(super) fn apply(
        mut self,
        tx: &mut Txn,
        start: u64,
        release: &mut Vec<Extent>,
        retire: &mut Vec<Extent>,
    ) -> Result<(), Error> {
        let end = start
            .checked_add(self.value.len_and_kind.get() & PHYSICAL_EXTENT_LEN_MASK)
            .ok_or(Error::Overflow)?;
        self.changes.entry(end).or_default();
        let mut at = start;
        let mut refs = i64::from(self.value.refcnt.get());
        let mut kept_start = false;
        for (pos, change) in self.changes {
            if pos != end && change == 0 {
                continue;
            }
            if at < pos {
                let blocks = pos.checked_sub(at).ok_or(Error::Overflow)?;
                if refs == 0 {
                    let extent = Extent { start: at, blocks };
                    if tx.owns_data(&(at..pos)) {
                        release.push(extent);
                    } else {
                        retire.push(extent);
                    }
                } else {
                    let key = key_header(at, TYPE_PHYSICAL_EXTENT);
                    let value = PhysicalExtentVal {
                        len_and_kind: (PHYSICAL_EXTENT_NEW | blocks).into(),
                        refcnt: u32::try_from(refs).map_err(|_| Error::Overflow)?.into(),
                        ..self.value
                    }
                    .as_bytes()
                    .to_vec();
                    if at == start {
                        tx.extentref_mut().replace(&key, Some(value))?;
                        kept_start = true;
                    } else {
                        tx.extentref_mut().insert(&key, Some(value))?;
                    }
                }
            }
            refs = refs.checked_sub(change).ok_or(Error::Overflow)?;
            at = pos;
        }
        if refs != i64::from(self.value.refcnt.get()) {
            return Err(Error::Corrupt("physical extent reference boundaries"));
        }
        if !kept_start {
            tx.extentref_mut()
                .remove(&key_header(start, TYPE_PHYSICAL_EXTENT))?;
        }
        Ok(())
    }
}

/// Removes the last `count` file extents of the data stream of inode `id`, which waits in
/// the private directory to be removed, with their references, retiring or releasing
/// the blocks that reach zero, and lowers the stream's allocated size to what is left.
/// The size stays, as macOS leaves it (docs/format/large-delete.md). `false` when the
/// inode has no extents left to remove, or shares its stream with a clone.
pub(super) fn trim_tail(tx: &mut Txn, id: InodeId, count: usize) -> Result<bool, Error> {
    /// `INODE_IS_SPARSE`, which follows the stream's holes.
    const SPARSE: u64 = 0x0200;
    let value = super::names::inode_value(tx, id)?;
    let (mut raw, fields) =
        InodeVal::read_from_prefix(&value).map_err(|_| Error::Corrupt("dying inode"))?;
    let Some(mut ds) = inode_fields(fields)?
        .into_iter()
        .find(|(f, _)| f.x_type == INO_EXT_TYPE_DSTREAM)
        .map(|(_, bytes)| Dstream::read_from_bytes(bytes))
        .transpose()
        .map_err(|_| Error::Corrupt("dying inode's data stream"))?
    else {
        return Ok(false);
    };
    let stream = raw.private_id.get();
    if !records_of_type(tx, id.0, TYPE_XATTR)?.is_empty() {
        // The captured multi-commit state covers a single stream without attributes.
        return Ok(false);
    }
    let refs = tx
        .catalog()
        .get(&key_header(stream, TYPE_DSTREAM_ID))?
        .and_then(|r| r.value)
        .and_then(|v| <[u8; 4]>::try_from(v).ok())
        .map(u32::from_le_bytes);
    if refs != Some(1) {
        return Ok(false);
    }
    let records = records_of_type(tx, stream, TYPE_FILE_EXTENT)?;
    if records.is_empty() {
        return Ok(false);
    }
    let keep = records.len().saturating_sub(count.max(1));
    let (kept, removed) = records.split_at(keep);
    remove_file_extents(tx, removed)?;
    let (mut alloced, mut holes) = (0u64, 0u64);
    for record in kept {
        let e = file_extent(record)?;
        let len = e.len_and_flags.get() & FILE_EXTENT_LEN_MASK;
        alloced = alloced.checked_add(len).ok_or(Error::Overflow)?;
        if e.phys_block_num.get() == 0 {
            holes = holes.checked_add(len).ok_or(Error::Overflow)?;
        }
    }
    ds.alloced_size = alloced.into();
    let flags = raw.internal_flags.get() & !SPARSE;
    raw.internal_flags = (flags | if holes != 0 { SPARSE } else { 0 }).into();
    let mut value = raw.as_bytes().to_vec();
    value.extend(data_fields(fields, Some(&ds), holes)?);
    tx.catalog_mut()
        .replace(&key_header(id.0, TYPE_INODE), Some(value))?;
    tx.files.remove(&id);
    tx.changes.trimmed.insert(stream);
    Ok(true)
}
