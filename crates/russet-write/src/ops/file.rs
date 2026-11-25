//! Write-through file data staged above the committed catalog. Data blocks are
//! allocated during write and their records are staged together. Preparation carries
//! forward the hashes of all live, newly streamed blocks.

use std::collections::BTreeMap;
use std::ops::Range;

use russet_core::catalog::{key_header, split_key};
use russet_core::check::{Created, WrittenRange};
use russet_core::device::AlignedBuf;
use russet_core::ondisk::catalog::{
    CRYPTO_SW_ID, DT_REG, Dstream, FILE_EXTENT_CRYPTO_FLAG, FILE_EXTENT_LEN_MASK, FileExtentVal,
    INO_EXT_TYPE_DSTREAM, InodeVal, S_IFMT, TYPE_FILE_EXTENT, TYPE_INODE,
};
use russet_core::{InodeId, WritableDevice};
use sha2::{Digest, Sha256};
use zerocopy::{FromBytes, IntoBytes};

use crate::alloc::Extent;
use crate::commit::Session;
use crate::txn::{self, Txn};

use super::{Error, data_fields, inode_fields};

const TYPE_PHYSICAL_EXTENT: u8 = 2;
pub(super) const TYPE_DSTREAM_ID: u8 = 6;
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

/// Writes to a regular file created by this mount. Committed blocks are copied
/// before modification, while blocks reserved by this transaction can be reused.
pub fn write<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    created: &mut [Created],
    inode: InodeId,
    offset: u64,
    bytes: &[u8],
    now: u64,
) -> Result<usize, Error> {
    super::require_created(session, tx, created, inode)?;
    let end = offset
        .checked_add(bytes.len() as u64)
        .ok_or(Error::FileTooLarge)?;
    let bs = tx.block_size();
    check_size(end, bs)?;
    let mut file = take_file(tx, inode, bs)?;
    let result = if bytes.is_empty() {
        Ok(())
    } else {
        file.write(session, tx, inode, offset..end, bytes, now)
    };
    save_file(
        tx,
        created,
        inode,
        file,
        result.is_ok() && !bytes.is_empty(),
    )?;
    result.map(|()| bytes.len())
}

/// Resizes a session-created regular file. Growth creates a hole. A cut inside
/// a data block writes a new, zero-padded copy before retiring the old block.
pub fn truncate<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    created: &mut [Created],
    inode: InodeId,
    size: u64,
    now: u64,
) -> Result<(), Error> {
    super::require_created(session, tx, created, inode)?;
    let bs = tx.block_size();
    check_size(size, bs)?;
    let mut file = take_file(tx, inode, bs)?;
    let changed = size != file.size;
    let result = if changed {
        file.resize(session, tx, inode, size, now)
    } else {
        Ok(())
    };
    save_file(tx, created, inode, file, result.is_ok() && changed)?;
    result
}

fn check_size(size: u64, bs: u64) -> Result<(), Error> {
    if size
        .checked_next_multiple_of(bs)
        .is_none_or(|len| len > FILE_EXTENT_LEN_MASK)
    {
        return Err(Error::FileTooLarge);
    }
    Ok(())
}

fn take_file(tx: &mut Txn, inode: InodeId, bs: u64) -> Result<FileData, Error> {
    match tx.files.remove(&inode) {
        Some(file) => Ok(file),
        None => FileData::load(tx, inode, bs),
    }
}

fn save_file(
    tx: &mut Txn,
    created: &mut [Created],
    id: InodeId,
    file: FileData,
    changed: bool,
) -> Result<(), Error> {
    if changed && let Some(entry) = created.iter_mut().find(|entry| entry.inode.id == id) {
        let raw = inode_record(tx, id)?;
        entry.inode = russet_core::catalog::decode_inode(id, &raw, 0)?;
    }
    if file.dirty {
        tx.files.insert(id, file);
    }
    Ok(())
}

pub(crate) fn set_mtime(tx: &mut Txn, id: InodeId, mtime: u64) {
    if let Some(file) = tx.files.get_mut(&id) {
        file.modified = mtime;
    }
}

/// Returns the staged size, allocation and write time of a file with pending data.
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
        let bytes = session.read_data(run.phys, length)?;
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
    size: u64,
    bytes_written: u64,
    bytes_read: u64,
    modified: u64,
    dirty: bool,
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
            hashes: BTreeMap::new(),
            eof_hash: None,
            size: ds.map_or(0, |d| d.size.get()),
            bytes_written: ds.map_or(0, |d| d.total_bytes_written.get()),
            bytes_read: ds.map_or(0, |d| d.total_bytes_read.get()),
            modified: ino.mod_time.get(),
            dirty: false,
            has_stream: ds.is_some(),
        };
        let mut at = 0;
        let mut bad = false;
        let encrypted = tx.encrypted();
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
                let len = val.len_and_flags.get() & FILE_EXTENT_LEN_MASK;
                let flags = val.len_and_flags.get() & !FILE_EXTENT_LEN_MASK;
                let phys = val.phys_block_num.get();
                // The writer reads and extends only extents in the pattern it writes:
                // on an encrypted volume an extent with data has its first block as
                // crypto_id and flag 0x01, and a hole has neither.
                let (crypto_id, crypto_flag) = extent_crypto(encrypted, phys);
                if start != at
                    || len == 0
                    || !len.is_multiple_of(bs)
                    || flags != crypto_flag
                    || val.crypto_id.get() != crypto_id
                    || start.checked_add(len).is_none()
                {
                    bad = true;
                    return false;
                }
                at = start.saturating_add(len);
                let start = div(start, bs);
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
        spans(&self.runs, start, end)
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

    fn write<D: WritableDevice + 'static>(
        &mut self,
        session: &mut Session<D>,
        tx: &mut Txn,
        id: InodeId,
        span: Range<u64>,
        bytes: &[u8],
        now: u64,
    ) -> Result<(), Error> {
        let bs = tx.block_size();
        let first = div(span.start, bs);
        let end = span.end.div_ceil(bs);
        let size = self.size.max(span.end);
        let bytes_written = self
            .bytes_written
            .checked_add(bytes.len() as u64)
            .ok_or(Error::Overflow)?;
        let base = first.saturating_mul(bs);
        let mut aligned = AlignedBuf::zeroed(bytes_for(end.saturating_sub(first), bs)?);
        let last = end.saturating_sub(1);
        for block in std::iter::once(first).chain((first != last).then_some(last)) {
            let start = block.saturating_mul(bs);
            if start >= span.start && start.saturating_add(bs) <= span.end {
                continue;
            }
            if let Some(old) = self.read_block(session, block, bs)? {
                let at = bytes_for(block.saturating_sub(first), bs)?;
                aligned
                    .get_mut(at..at.saturating_add(bs as usize))
                    .ok_or(Error::Overflow)?
                    .copy_from_slice(&old);
            }
        }
        aligned
            .get_mut(
                span.start.saturating_sub(base) as usize..span.end.saturating_sub(base) as usize,
            )
            .ok_or(Error::Overflow)?
            .copy_from_slice(bytes);
        self.replace_blocks(
            session,
            tx,
            id,
            first..end,
            &aligned,
            size,
            bytes_written,
            now,
        )
    }

    fn resize<D: WritableDevice + 'static>(
        &mut self,
        session: &mut Session<D>,
        tx: &mut Txn,
        id: InodeId,
        size: u64,
        now: u64,
    ) -> Result<(), Error> {
        let bs = tx.block_size();
        let last = div(size, bs);
        let tail = size.checked_rem(bs).ok_or(Error::Overflow)?;
        let mut bytes = None;
        if size < self.size
            && tail != 0
            && let Some(mut block) = self.read_block(session, last, bs)?
        {
            block
                .get_mut(tail as usize..)
                .ok_or(Error::Overflow)?
                .fill(0);
            bytes = Some(block);
        }
        let start = if bytes.is_some() {
            last
        } else {
            size.div_ceil(bs)
        };
        let end = start.max(self.size.div_ceil(bs));
        self.replace_blocks(
            session,
            tx,
            id,
            start..end,
            bytes.as_deref().unwrap_or_default(),
            size,
            self.bytes_written,
            now,
        )
    }

    fn read_block<D: WritableDevice + 'static>(
        &self,
        session: &Session<D>,
        block: u64,
        bs: u64,
    ) -> Result<Option<AlignedBuf>, Error> {
        let at = self.runs.partition_point(|run| run.end() <= block);
        let Some(run) = self.runs.get(at).filter(|r| r.start <= block) else {
            return Ok(None);
        };
        let phys = run.phys.saturating_add(block.saturating_sub(run.start));
        let old = session.read_data(phys, bs as usize)?;
        if run.pending {
            let digest: [u8; 32] = Sha256::digest(&*old).into();
            if self.hashes.get(&block) != Some(&digest) {
                return Err(Error::Corrupt("staged file block failed its previous hash"));
            }
        }
        Ok(Some(old))
    }

    /// Changes the runs covering `cut`. `bytes` supplies the leading blocks
    /// of that range; any remaining blocks in the range are discarded.
    #[allow(clippy::too_many_arguments)]
    fn replace_blocks<D: WritableDevice + 'static>(
        &mut self,
        session: &mut Session<D>,
        tx: &mut Txn,
        id: InodeId,
        cut: Range<u64>,
        bytes: &[u8],
        size: u64,
        bytes_written: u64,
        now: u64,
    ) -> Result<(), Error> {
        let bs = tx.block_size();
        let end = cut.start.saturating_add(div(bytes.len() as u64, bs));
        let write = self.spans(cut.start, end);
        let needs: Vec<_> = write
            .iter()
            .filter(|r| !r.pending)
            .map(|r| r.blocks)
            .collect();
        let hint = self
            .runs
            .iter()
            .rev()
            .find(|r| r.start <= cut.start)
            .map(|r| r.phys.saturating_add(r.blocks));
        let tail = size.checked_rem(bs).ok_or(Error::Overflow)?;
        let last = div(size, bs);
        let eof_hash = if tail == 0 {
            None
        } else if (cut.start..end).contains(&last) {
            let at = bytes_for(last.saturating_sub(cut.start), bs)?;
            let data = bytes
                .get(at..at.saturating_add(tail as usize))
                .ok_or(Error::Overflow)?;
            Some(Sha256::digest(data).into())
        } else if size == self.size {
            self.eof_hash
        } else if self.hashes.contains_key(&last) && !cut.contains(&last) {
            let block = self
                .read_block(session, last, bs)?
                .ok_or(Error::Corrupt("hashed block is missing"))?;
            let prefix = block.get(..tail as usize).ok_or(Error::Overflow)?;
            Some(Sha256::digest(prefix).into())
        } else {
            None
        };
        let reservations = if needs.is_empty() {
            Vec::new()
        } else {
            tx.reserve_write(&needs, hint)?
        };

        let mut runs = Vec::with_capacity(self.runs.len());
        for run in self.runs.iter().copied() {
            if cut.is_empty() || run.end() <= cut.start || run.start >= cut.end {
                runs.push(run);
                continue;
            }
            if run.start < cut.start {
                runs.push(run.slice(run.start, cut.start));
            }
            if run.end() > cut.end {
                runs.push(run.slice(cut.end, run.end()));
            }
        }
        let mut writes = Vec::new();
        let mut allocated = reservations.iter();
        let result = tx.edit(|tx| {
            for run in write {
                if run.pending {
                    writes.push(run);
                } else {
                    let mut at = run.start;
                    for extent in allocated
                        .next()
                        .ok_or(Error::Corrupt("missing file reservation"))?
                    {
                        let added = Run {
                            start: at,
                            phys: extent.start,
                            blocks: extent.blocks,
                            pending: true,
                        };
                        writes.push(added);
                        at = added.end();
                    }
                }
            }
            runs.extend(writes.iter().copied());
            runs.sort_unstable_by_key(|run| run.start);
            let mut merged: Vec<Run> = Vec::with_capacity(runs.len());
            for run in runs {
                if let Some(left) = merged.last_mut()
                    && left.pending
                    && run.pending
                    && left.end() == run.start
                    && left.phys.saturating_add(left.blocks) == run.phys
                {
                    left.blocks = left.blocks.saturating_add(run.blocks);
                } else {
                    merged.push(run);
                }
            }
            self.stage(tx, id, &merged, size, bytes_written, now)?;

            let (mut release, mut retire) = (Vec::new(), Vec::new());
            for run in self
                .spans(cut.start, cut.end)
                .into_iter()
                .filter(|r| r.phys != 0)
            {
                let from = if run.pending {
                    end.max(run.start)
                } else {
                    run.start
                };
                if from < run.end() {
                    let old = run.slice(from, run.end());
                    let extent = Extent {
                        start: old.phys,
                        blocks: old.blocks,
                    };
                    if old.pending {
                        release.push(extent);
                    } else {
                        retire.push(extent);
                    }
                }
            }
            for run in writes {
                write_run(session, tx, bytes, cut.start, run, bs)?;
            }
            tx.update_file_extents(&release, &retire)?;
            Ok(merged)
        });
        let merged = match result {
            Ok(merged) => merged,
            Err(err) => {
                let unused: Vec<_> = reservations.into_iter().flatten().collect();
                tx.update_file_extents(&unused, &[])?;
                return Err(err);
            }
        };
        // A cut can drop a large sparse range. Remove only hashes that exist.
        let mut after = self.hashes.split_off(&cut.start);
        self.hashes.append(&mut after.split_off(&cut.end));
        for (block, bytes) in (cut.start..end).zip(bytes.chunks_exact(bs as usize)) {
            self.hashes.insert(block, Sha256::digest(bytes).into());
        }
        self.runs = merged;
        self.size = size;
        self.bytes_written = bytes_written;
        self.modified = now;
        self.has_stream |= size != 0;
        self.dirty = true;
        self.eof_hash = eof_hash;
        Ok(())
    }

    fn stage(
        &self,
        tx: &mut Txn,
        id: InodeId,
        runs: &[Run],
        size: u64,
        bytes_written: u64,
        now: u64,
    ) -> Result<(), Error> {
        let bs = tx.block_size();
        let raw = inode_record(tx, id)?;
        let (mut ino, fields) =
            InodeVal::read_from_prefix(&raw).map_err(|_| Error::Corrupt("file inode"))?;
        ino.mod_time = now.into();
        ino.change_time = now.into();
        ino.write_generation_counter = ino
            .write_generation_counter
            .get()
            .checked_add(1)
            .ok_or(Error::Overflow)?
            .into();
        let allocated = size.div_ceil(bs).saturating_mul(bs);
        let physical = runs
            .iter()
            .map(|run| run.blocks)
            .sum::<u64>()
            .saturating_mul(bs);
        let sparse = allocated.saturating_sub(physical);
        let previous = ino.internal_flags.get() & !INODE_IS_SPARSE;
        ino.internal_flags = (previous | if sparse != 0 { INODE_IS_SPARSE } else { 0 }).into();
        let stream = Dstream {
            size: size.into(),
            alloced_size: allocated.into(),
            default_crypto_id: if tx.encrypted() { CRYPTO_SW_ID } else { 0 }.into(),
            total_bytes_written: bytes_written.into(),
            total_bytes_read: self.bytes_read.into(),
        };
        let mut value = ino.as_bytes().to_vec();
        value.extend(data_fields(
            fields,
            (self.has_stream || size != 0).then_some(&stream),
            sparse,
        )?);
        tx.catalog_mut()
            .replace(&key_header(id.0, TYPE_INODE), Some(value))?;
        let stream_key = key_header(id.0, TYPE_DSTREAM_ID);
        if !self.has_stream && size != 0 {
            tx.catalog_mut()
                .insert(&stream_key, Some(1u32.to_le_bytes().to_vec()))?;
        }

        let encrypted = tx.encrypted();
        let extents = |runs: &[Run], size: u64| {
            spans(runs, 0, size.div_ceil(bs))
                .into_iter()
                .map(|run| {
                    let (crypto_id, flag) = extent_crypto(encrypted, run.phys);
                    (
                        file_key(id, run.start, bs),
                        FileExtentVal {
                            len_and_flags: (run.blocks.saturating_mul(bs) | flag).into(),
                            phys_block_num: run.phys.into(),
                            crypto_id: crypto_id.into(),
                        }
                        .as_bytes()
                        .to_vec(),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        };
        reconcile(
            tx.catalog_mut(),
            extents(&self.runs, self.size),
            extents(runs, size),
        )?;
        reconcile(
            tx.extentref_mut(),
            phys_records(id, &self.runs),
            phys_records(id, runs),
        )?;
        Ok(())
    }

    pub(crate) fn written_ranges(
        self,
        id: InodeId,
        bs: u64,
        hashes: &mut Vec<WrittenRange>,
    ) -> Result<(), txn::Error> {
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

pub(super) struct FileRemoval {
    release: Vec<Extent>,
    retire: Vec<Extent>,
    records: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl FileRemoval {
    pub(super) fn apply(self, tx: &mut Txn, id: InodeId) -> Result<(), Error> {
        reconcile(tx.extentref_mut(), self.records, BTreeMap::new())?;
        tx.update_file_extents(&self.release, &self.retire)?;
        tx.files.remove(&id);
        Ok(())
    }
}

pub(super) fn remove_data(tx: &Txn, id: InodeId) -> Result<FileRemoval, Error> {
    let loaded;
    let file = if let Some(file) = tx.files.get(&id) {
        file
    } else {
        loaded = FileData::load(tx, id, tx.block_size())?;
        &loaded
    };
    let (mut release, mut retire) = (Vec::new(), Vec::new());
    for run in &file.runs {
        let extent = Extent {
            start: run.phys,
            blocks: run.blocks,
        };
        if run.pending {
            release.push(extent);
        } else {
            retire.push(extent);
        }
    }
    Ok(FileRemoval {
        release,
        retire,
        records: phys_records(id, &file.runs),
    })
}

fn spans(runs: &[Run], start: u64, end: u64) -> Vec<Run> {
    if start >= end {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let first = runs.partition_point(|run| run.end() <= start);
    let mut at = start;
    for run in runs.iter().skip(first).take_while(|run| run.start < end) {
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

fn reconcile(
    tree: &mut crate::btree::MutTree,
    old: BTreeMap<Vec<u8>, Vec<u8>>,
    new: BTreeMap<Vec<u8>, Vec<u8>>,
) -> Result<(), Error> {
    for (key, value) in &new {
        match old.get(key) {
            Some(previous) if previous == value => {}
            Some(previous) => {
                if tree.get(key)?.and_then(|r| r.value).as_ref() != Some(previous) {
                    return Err(Error::Corrupt("extent record differs from its file run"));
                }
                tree.replace(key, Some(value.clone()))?;
            }
            None => tree.insert(key, Some(value.clone()))?,
        }
    }
    for (key, value) in old.iter().filter(|(key, _)| !new.contains_key(*key)) {
        if tree.get(key)?.and_then(|r| r.value).as_ref() != Some(value) {
            return Err(Error::Corrupt("extent record differs from its file run"));
        }
        tree.remove(key)?;
    }
    Ok(())
}

fn phys_records(id: InodeId, runs: &[Run]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    runs.iter()
        .map(|run| {
            let mut value = (PHYSICAL_EXTENT_NEW | run.blocks).to_le_bytes().to_vec();
            value.extend_from_slice(&id.0.to_le_bytes());
            value.extend_from_slice(&1u32.to_le_bytes());
            (key_header(run.phys, TYPE_PHYSICAL_EXTENT).to_vec(), value)
        })
        .collect()
}

fn inode_record(tx: &Txn, id: InodeId) -> Result<Vec<u8>, txn::Error> {
    tx.catalog()
        .get(&key_header(id.0, TYPE_INODE))?
        .and_then(|entry| entry.value)
        .ok_or(txn::Error::Corrupt("missing staged file inode"))
}

/// The `crypto_id` and flag bits of an extent starting at block `phys`: on an encrypted
/// volume an extent with data takes its first block as `crypto_id`, the tweak its
/// blocks were encrypted with, and flag 0x01; a hole (`phys` 0) and every extent of a
/// plain volume take neither (docs/format/encrypted-extents.md).
fn extent_crypto(encrypted: bool, phys: u64) -> (u64, u64) {
    if encrypted && phys != 0 {
        (phys, FILE_EXTENT_CRYPTO_FLAG)
    } else {
        (0, 0)
    }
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
