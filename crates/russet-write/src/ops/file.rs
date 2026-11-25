//! Write-through file data staged above the committed catalog. Data blocks are
//! allocated during write; the transaction encodes their records at preparation.

use std::collections::BTreeMap;
use std::ops::Range;

use russet_core::catalog::{key_header, split_key};
use russet_core::check::{Created, WrittenRange};
use russet_core::device::AlignedBuf;
use russet_core::ondisk::catalog::{
    DT_REG, Dstream, FILE_EXTENT_LEN_MASK, FileExtentVal, INO_EXT_TYPE_DSTREAM, InodeVal, S_IFMT,
    TYPE_FILE_EXTENT, TYPE_INODE,
};
use russet_core::{InodeId, WritableDevice};
use sha2::{Digest, Sha256};
use zerocopy::{FromBytes, IntoBytes};

use crate::commit::Session;
use crate::txn::{self, Txn};

use super::{Error, data_fields, inode_fields};

const TYPE_PHYSICAL_EXTENT: u8 = 2;
const TYPE_DSTREAM_ID: u8 = 6;
const PHYSICAL_EXTENT_NEW: u64 = 1 << 60;
const INODE_IS_SPARSE: u64 = 0x0200;

/// The fields reads and getattr need before the next commit. APFS's allocated
/// size includes holes. For physical allocation subtract the sparse bytes.
#[derive(Clone, Copy, Debug)]
pub struct StagedData {
    pub size: u64,
    pub allocated: u64,
    pub sparse_bytes: u64,
    pub modified_at_ns: u64,
}

/// Writes to a regular file created by this mount, including one in `created`.
/// Serialise with the owning session and transaction. Blocks allocated by this
/// transaction can be overwritten in place. A write touching committed file data
/// returns EPERM until copy-on-write support lands in #69.
///
/// Keep `created` for `Session::commit`. The transaction supplies its final
/// data hashes automatically, so the commit's explicit range slice can be empty.
pub fn write<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    created: &mut [Created],
    inode: InodeId,
    offset: u64,
    bytes: &[u8],
    now: u64,
) -> Result<usize, Error> {
    if session.is_read_only() {
        return Err(crate::commit::Error::ReadOnly.into());
    }
    if tx.xid() != session.committed().superblock().next_xid.get() {
        return Err(crate::commit::Error::Invalid("stale write transaction").into());
    }
    let new = created.iter_mut().find(|entry| entry.inode.id == inode);
    if new.is_none() && !session.was_created(inode) {
        return Err(Error::NotPermitted);
    }
    let end = offset
        .checked_add(bytes.len() as u64)
        .ok_or(Error::FileTooLarge)?;
    let bs = u64::from(session.committed().block_size());
    if end
        .checked_next_multiple_of(bs)
        .is_none_or(|len| len > FILE_EXTENT_LEN_MASK)
    {
        return Err(Error::FileTooLarge);
    }
    let time = i64::try_from(now).map_err(|_| Error::Overflow)?;
    let previous = tx.files.remove(&inode);
    let dirty = previous.is_some();
    let mut file = match previous {
        Some(file) => file,
        None => FileData::load(tx, inode, bs)?,
    };
    if bytes.is_empty() {
        if dirty {
            tx.files.insert(inode, file);
        }
        return Ok(0);
    }
    let result = file.write(session, tx, offset..end, bytes, now, bs);
    if result.is_ok()
        && let Some(new) = new
    {
        let data = file.metadata(bs);
        new.inode.size = data.size;
        new.inode.allocated = data.allocated;
        new.inode.sparse_bytes = data.sparse_bytes;
        new.inode.mtime_ns = time;
        new.inode.ctime_ns = time;
    }
    if dirty || result.is_ok() {
        tx.files.insert(inode, file);
    }
    result.map(|()| bytes.len())
}

/// Moves the times of `inode`'s pending data, for a `setattr` after its writes:
/// `mtime` when one is given, and the change time to `ctime`. Nothing when the
/// transaction holds no writes to it.
pub(crate) fn set_times(tx: &mut Txn, inode: InodeId, mtime: Option<u64>, ctime: u64) {
    if let Some(file) = tx.files.get_mut(&inode) {
        if let Some(mtime) = mtime {
            file.modified = mtime;
        }
        file.changed = ctime;
    }
}

/// Returns the staged size, allocation and write time when this transaction
/// holds writes to `inode`. Otherwise the caller uses its regular inode view.
pub fn staged_data(tx: &Txn, inode: InodeId) -> Option<StagedData> {
    tx.files
        .get(&inode)
        .map(|file| file.metadata(tx.block_size()))
}

/// Reads an inode with pending writes through the transaction's extent map.
/// `None` leaves the read to the caller's regular inode and volume view.
pub fn read_staged<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &Txn,
    inode: InodeId,
    offset: u64,
    out: &mut [u8],
) -> Result<Option<usize>, Error> {
    let Some(file) = tx.files.get(&inode) else {
        return Ok(None);
    };
    let count = file.size.saturating_sub(offset).min(out.len() as u64);
    if count == 0 {
        return Ok(Some(0));
    }
    let bs = tx.block_size();
    let end = offset.saturating_add(count);
    let out = out.get_mut(..count as usize).ok_or(Error::Overflow)?;
    out.fill(0);
    for run in file
        .spans(div(offset, bs), end.div_ceil(bs))
        .into_iter()
        .filter(|run| run.phys != 0)
    {
        let start = run.start.saturating_mul(bs);
        let from = start.max(offset);
        let to = run.end().saturating_mul(bs).min(end);
        let length = bytes_for(run.blocks, bs)?;
        let bytes = session
            .committed()
            .blocks()
            .read(run.phys, length, "staged file data")?;
        let src = bytes
            .get((from.saturating_sub(start) as usize)..(to.saturating_sub(start) as usize))
            .ok_or(Error::Corrupt("staged data read bounds"))?;
        out.get_mut((from.saturating_sub(offset) as usize)..(to.saturating_sub(offset) as usize))
            .ok_or(Error::Corrupt("staged data output bounds"))?
            .copy_from_slice(src);
    }
    Ok(Some(count as usize))
}

#[derive(Clone, Copy)]
struct Run {
    start: u64,
    phys: u64,
    blocks: u64,
    pending: bool,
}

impl Run {
    fn hole(start: u64, end: u64) -> Self {
        Self {
            start,
            phys: 0,
            blocks: end.saturating_sub(start),
            pending: false,
        }
    }

    fn end(&self) -> u64 {
        self.start.saturating_add(self.blocks)
    }

    fn slice(self, start: u64, end: u64) -> Self {
        Self {
            start,
            phys: self.phys.saturating_add(start.saturating_sub(self.start)),
            blocks: end.saturating_sub(start),
            pending: self.pending,
        }
    }
}

pub(crate) struct FileData {
    /// Data runs only. Logical holes are derived from the gaps.
    runs: Vec<Run>,
    original: BTreeMap<u64, FileExtentVal>,
    size: u64,
    bytes_written: u64,
    bytes_read: u64,
    generation: u32,
    modified: u64,
    /// The change time, which a `setattr` after the last write moves past `modified`.
    changed: u64,
    has_stream: bool,
    // Full-block hashes also cover the zero padding if EOF moves to a later block.
    hashes: BTreeMap<u64, [u8; 32]>,
    eof_hash: Option<[u8; 32]>,
}

impl FileData {
    fn load(tx: &Txn, id: InodeId, bs: u64) -> Result<Self, Error> {
        let raw = inode_record(tx, id)?;
        let (ino, fields) =
            InodeVal::ref_from_prefix(&raw).map_err(|_| Error::Corrupt("file inode"))?;
        if (ino.mode.get() & S_IFMT) >> 12 != DT_REG {
            return Err(Error::NotFile);
        }
        if ino.private_id.get() != id.0 || !super::may_modify(ino) {
            return Err(Error::NotPermitted);
        }
        let ds = inode_fields(fields)?
            .into_iter()
            .find(|(field, _)| field.x_type == INO_EXT_TYPE_DSTREAM)
            .map(|(_, bytes)| {
                Dstream::read_from_bytes(bytes).map_err(|_| Error::Corrupt("file data stream"))
            })
            .transpose()?;
        let mut file = Self {
            runs: Vec::new(),
            original: BTreeMap::new(),
            hashes: BTreeMap::new(),
            eof_hash: None,
            size: ds.map_or(0, |d| d.size.get()),
            bytes_written: ds.map_or(0, |d| d.total_bytes_written.get()),
            bytes_read: ds.map_or(0, |d| d.total_bytes_read.get()),
            generation: ino.write_generation_counter.get(),
            modified: ino.mod_time.get(),
            changed: ino.change_time.get(),
            has_stream: ds.is_some(),
        };
        let mut at = 0;
        let mut bad = false;
        tx.catalog()
            .scan(&key_header(id.0, TYPE_FILE_EXTENT), |record| {
                let Some((oid, TYPE_FILE_EXTENT, offset)) = split_key(&record.key) else {
                    return false;
                };
                if oid != id.0 {
                    return false;
                }
                let entry = offset
                    .first_chunk::<8>()
                    .map(|b| u64::from_le_bytes(*b))
                    .zip(
                        record
                            .value
                            .as_deref()
                            .and_then(|bytes| FileExtentVal::read_from_bytes(bytes).ok()),
                    );
                let Some((start, val)) = entry else {
                    bad = true;
                    return false;
                };
                let len = val.len_and_flags.get();
                let phys = val.phys_block_num.get();
                if start != at
                    || len == 0
                    || !len.is_multiple_of(bs)
                    || len > FILE_EXTENT_LEN_MASK
                    || val.crypto_id.get() != 0
                    || start.checked_add(len).is_none()
                {
                    bad = true;
                    return false;
                }
                at = start.saturating_add(len);
                let start = div(start, bs);
                file.original.insert(start, val);
                if phys != 0 {
                    file.runs.push(Run {
                        start,
                        phys,
                        blocks: div(len, bs),
                        pending: false,
                    });
                }
                true
            })?;
        if bad || at != ds.map_or(0, |d| d.alloced_size.get()) || file.size > at {
            return Err(Error::Corrupt("file extents do not cover the data stream"));
        }
        Ok(file)
    }

    fn spans(&self, start: u64, end: u64) -> Vec<Run> {
        let mut spans = Vec::new();
        let first = self.runs.partition_point(|run| run.end() <= start);
        let mut at = start;
        for run in self
            .runs
            .iter()
            .skip(first)
            .take_while(|run| run.start < end)
        {
            let next = run.start.max(at);
            if at < next {
                spans.push(Run::hole(at, next));
            }
            at = run.end().min(end);
            spans.push(run.slice(next, at));
        }
        if at < end {
            spans.push(Run::hole(at, end));
        }
        spans
    }

    fn metadata(&self, bs: u64) -> StagedData {
        let allocated = self.size.div_ceil(bs).saturating_mul(bs);
        let physical = self
            .runs
            .iter()
            .map(|run| run.blocks)
            .fold(0, u64::saturating_add);
        StagedData {
            size: self.size,
            allocated,
            sparse_bytes: allocated.saturating_sub(physical.saturating_mul(bs)),
            modified_at_ns: self.modified,
        }
    }

    pub(crate) fn staged_runs(&self) -> u64 {
        self.runs.iter().filter(|run| run.pending).count() as u64
    }

    fn write<D: WritableDevice + 'static>(
        &mut self,
        session: &mut Session<D>,
        tx: &mut Txn,
        span: Range<u64>,
        bytes: &[u8],
        now: u64,
        bs: u64,
    ) -> Result<(), Error> {
        let first = div(span.start, bs);
        let end = span.end.div_ceil(bs);
        let spans = self.spans(first, end);
        if spans.iter().any(|run| run.phys != 0 && !run.pending) {
            return Err(Error::NotPermitted);
        }
        let size = self.size.max(span.end);
        let bytes_written = self
            .bytes_written
            .checked_add(bytes.len() as u64)
            .ok_or(Error::Overflow)?;
        let generation = self.generation.checked_add(1).ok_or(Error::Overflow)?;
        let base = first.saturating_mul(bs);
        let mut aligned = AlignedBuf::zeroed(bytes_for(end.saturating_sub(first), bs)?);
        let last = end.saturating_sub(1);
        for block in std::iter::once(first).chain((first != last).then_some(last)) {
            let start = block.saturating_mul(bs);
            if start >= span.start && start.saturating_add(bs) <= span.end {
                continue;
            }
            let Some(run) = spans
                .iter()
                .find(|r| r.phys != 0 && (r.start..r.end()).contains(&block))
            else {
                continue;
            };
            let at = run.phys.saturating_add(block.saturating_sub(run.start));
            let old = session
                .committed()
                .blocks()
                .read(at, bs as usize, "pending file block")?;
            let digest: [u8; 32] = Sha256::digest(&*old).into();
            if self.hashes.get(&block) != Some(&digest) {
                return Err(Error::Corrupt("staged file block failed its previous hash"));
            }
            aligned
                .get_mut(
                    (start.saturating_sub(base) as usize)
                        ..(start.saturating_add(bs).saturating_sub(base) as usize),
                )
                .ok_or(Error::Overflow)?
                .copy_from_slice(&old);
        }
        aligned
            .get_mut(
                (span.start.saturating_sub(base) as usize)
                    ..(span.end.saturating_sub(base) as usize),
            )
            .ok_or(Error::Overflow)?
            .copy_from_slice(bytes);

        let needs: Vec<_> = spans
            .iter()
            .filter(|r| r.phys == 0)
            .map(|r| r.blocks)
            .collect();
        let hint = self
            .runs
            .iter()
            .rev()
            .find(|r| r.start <= first)
            .map(|r| r.phys.saturating_add(r.blocks));
        let mut allocated = if needs.is_empty() {
            Vec::new()
        } else {
            tx.reserve_write(&needs, hint, self.staged_runs())?
        }
        .into_iter();
        let mut added = Vec::new();
        for run in spans {
            if run.phys != 0 {
                write_run(session, tx, &aligned, first, run, bs)?;
                continue;
            }
            let mut at = run.start;
            let extents = allocated
                .next()
                .ok_or(Error::Corrupt("missing reserved file blocks"))?;
            for extent in extents {
                let run = Run {
                    start: at,
                    phys: extent.start,
                    blocks: extent.blocks,
                    pending: true,
                };
                write_run(session, tx, &aligned, first, run, bs)?;
                added.push(run);
                at = run.end();
            }
        }
        if !added.is_empty() {
            self.runs.extend(added);
            self.runs.sort_unstable_by_key(|run| run.start);
            let mut merged: Vec<Run> = Vec::with_capacity(self.runs.len());
            for run in self.runs.drain(..) {
                if let Some(last) = merged.last_mut()
                    && last.pending
                    && run.pending
                    && last.end() == run.start
                    && last.phys.saturating_add(last.blocks) == run.phys
                {
                    last.blocks = last.blocks.saturating_add(run.blocks);
                } else {
                    merged.push(run);
                }
            }
            self.runs = merged;
        }
        for (block, bytes) in (first..end).zip(aligned.chunks_exact(bs as usize)) {
            self.hashes.insert(block, Sha256::digest(bytes).into());
        }
        let last = div(size, bs);
        let len = size.checked_rem(bs).unwrap_or_default();
        if len == 0 {
            self.eof_hash = None;
        } else if (first..end).contains(&last) {
            let start = last.saturating_sub(first).saturating_mul(bs);
            let bytes = aligned
                .get(start as usize..start.saturating_add(len) as usize)
                .ok_or(Error::Overflow)?;
            self.eof_hash = Some(Sha256::digest(bytes).into());
        }
        self.size = size;
        self.bytes_written = bytes_written;
        self.generation = generation;
        self.modified = now;
        self.changed = now;
        Ok(())
    }

    pub(crate) fn stage(
        self,
        tx: &mut Txn,
        id: InodeId,
        bs: u64,
        hashes: &mut Vec<WrittenRange>,
    ) -> Result<(), txn::Error> {
        let metadata = self.metadata(bs);
        let raw = inode_record(tx, id)?;
        let (mut ino, fields) =
            InodeVal::read_from_prefix(&raw).map_err(|_| txn::Error::Corrupt("file inode"))?;
        ino.mod_time = self.modified.into();
        ino.change_time = self.changed.into();
        ino.write_generation_counter = self.generation.into();
        let previous = ino.internal_flags.get() & !INODE_IS_SPARSE;
        ino.internal_flags = (previous
            | if metadata.sparse_bytes != 0 {
                INODE_IS_SPARSE
            } else {
                0
            })
        .into();
        let stream = Dstream {
            size: self.size.into(),
            alloced_size: metadata.allocated.into(),
            default_crypto_id: 0.into(),
            total_bytes_written: self.bytes_written.into(),
            total_bytes_read: self.bytes_read.into(),
        };
        let mut value = ino.as_bytes().to_vec();
        value.extend(data_fields(fields, &stream, metadata.sparse_bytes)?);
        tx.catalog_mut()
            .replace(&key_header(id.0, TYPE_INODE), Some(value))?;
        if !self.has_stream {
            tx.catalog_mut().insert(
                &key_header(id.0, TYPE_DSTREAM_ID),
                Some(1u32.to_le_bytes().to_vec()),
            )?;
        }
        let spans = self.spans(0, self.size.div_ceil(bs));
        let records = spans
            .iter()
            .map(|run| {
                (
                    run.start,
                    FileExtentVal {
                        len_and_flags: run.blocks.saturating_mul(bs).into(),
                        phys_block_num: run.phys.into(),
                        crypto_id: 0.into(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        for &start in self.original.keys().filter(|id| !records.contains_key(id)) {
            tx.catalog_mut().remove(&file_key(id, start, bs))?;
        }
        for (&start, val) in &records {
            let key = file_key(id, start, bs);
            let value = val.as_bytes();
            match self.original.get(&start) {
                Some(old) if old.as_bytes() == value => {}
                Some(_) => tx.catalog_mut().replace(&key, Some(value.to_vec()))?,
                None => tx.catalog_mut().insert(&key, Some(value.to_vec()))?,
            }
        }
        for run in spans.into_iter().filter(|run| run.pending) {
            let mut value = (PHYSICAL_EXTENT_NEW | run.blocks).to_le_bytes().to_vec();
            value.extend_from_slice(&id.0.to_le_bytes());
            value.extend_from_slice(&1u32.to_le_bytes());
            tx.extentref_mut()
                .insert(&key_header(run.phys, TYPE_PHYSICAL_EXTENT), Some(value))?;
        }
        for (block, digest) in self.hashes {
            let offset = block.saturating_mul(bs);
            let len = self.size.saturating_sub(offset).min(bs);
            let sha256 = if len == bs {
                digest
            } else {
                self.eof_hash
                    .ok_or(txn::Error::Corrupt("missing final block hash"))?
            };
            hashes.push(WrittenRange {
                inode: id,
                offset,
                len,
                sha256,
            });
        }
        Ok(())
    }
}

fn inode_record(tx: &Txn, id: InodeId) -> Result<Vec<u8>, txn::Error> {
    tx.catalog()
        .get(&key_header(id.0, TYPE_INODE))?
        .and_then(|entry| entry.value)
        .ok_or(txn::Error::Corrupt("missing staged file inode"))
}

fn file_key(id: InodeId, block: u64, bs: u64) -> Vec<u8> {
    let mut key = key_header(id.0, TYPE_FILE_EXTENT).to_vec();
    key.extend_from_slice(&block.saturating_mul(bs).to_le_bytes());
    key
}

fn div(bytes: u64, bs: u64) -> u64 {
    bytes.checked_div(bs).unwrap_or_default()
}

fn bytes_for(blocks: u64, bs: u64) -> Result<usize, Error> {
    blocks
        .checked_mul(bs)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(Error::Overflow)
}

fn write_run<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    bytes: &[u8],
    base: u64,
    run: Run,
    bs: u64,
) -> Result<(), Error> {
    let start = bytes_for(run.start.saturating_sub(base), bs)?;
    let end = bytes_for(run.end().saturating_sub(base), bs)?;
    let data = bytes.get(start..end).ok_or(Error::Overflow)?;
    session.write_data(tx, run.phys, data)?;
    Ok(())
}
