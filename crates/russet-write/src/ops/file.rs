//! Write-through file data staged above the committed catalog. Data blocks are
//! allocated during write and their records are staged together. Preparation carries
//! forward the hashes of all live, newly streamed blocks.

use std::collections::BTreeMap;
use std::ops::Range;

use russet_core::catalog::{key_header, split_key};
use russet_core::check::{Created, FileUpdate, WrittenRange};
use russet_core::device::AlignedBuf;
use russet_core::ondisk::catalog::{
    CRYPTO_SW_ID, DT_REG, Dstream, FILE_EXTENT_CRYPTO_FLAG, FILE_EXTENT_LEN_MASK, FileExtentVal,
    INO_EXT_TYPE_DSTREAM, INODE_WAS_CLONED, INODE_WAS_EVER_CLONED, InodeVal, PHYSICAL_EXTENT_NEW,
    PhysicalExtentVal, S_IFMT, TYPE_DSTREAM_ID, TYPE_FILE_EXTENT, TYPE_INODE, TYPE_PHYSICAL_EXTENT,
    UF_COMPRESSED,
};
use russet_core::{InodeId, WritableDevice};
use sha2::{Digest, Sha256};
use zerocopy::{FromBytes, IntoBytes};

use crate::commit::Session;
use crate::txn::{self, Txn};

use super::decompress;
use super::delete_data::cut_physical;
use super::{Error, data_fields, inode_fields, require_current};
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

/// Writes to an eligible regular file on an image. Committed blocks are copied
/// before modification, while blocks reserved by this transaction can be reused. A
/// nonempty write to a compressed file first rewrites it as an ordinary one; an empty
/// write leaves it compressed.
pub fn write<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    created: &mut [Created],
    inode: InodeId,
    offset: u64,
    bytes: &[u8],
    now: u64,
) -> Result<usize, Error> {
    require_current(session, tx)?;
    let end = offset
        .checked_add(bytes.len() as u64)
        .ok_or(Error::FileTooLarge)?;
    let bs = tx.block_size();
    check_size(end, bs)?;
    if !tx.files.contains_key(&inode) && decompress::compressed_size(tx, inode)?.is_some() {
        if bytes.is_empty() {
            return Ok(0);
        }
        return converted(session, tx, created, inode, now, |session, tx, file| {
            file.write(session, tx, inode, offset..end, bytes, now)
        })
        .map(|()| bytes.len());
    }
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

/// Resizes an eligible regular file. Growth creates a hole. A cut inside
/// a data block writes a new, zero-padded copy before retiring the old block.
pub fn truncate<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    created: &mut [Created],
    inode: InodeId,
    size: u64,
    now: u64,
) -> Result<(), Error> {
    require_current(session, tx)?;
    let bs = tx.block_size();
    check_size(size, bs)?;
    if !tx.files.contains_key(&inode)
        && let Some(current) = decompress::compressed_size(tx, inode)?
    {
        if size == current {
            return Ok(());
        }
        return converted(session, tx, created, inode, now, |session, tx, file| {
            file.resize(session, tx, inode, size, now)
        });
    }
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

/// Rewrites compressed file `inode` as an ordinary one and applies `change` to it, on a
/// copy of `tx` that replaces it only if both succeed, so that a failure leaves the
/// compressed original as it was.
fn converted<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    created: &mut [Created],
    inode: InodeId,
    now: u64,
    change: impl FnOnce(&mut Session<D>, &mut Txn, &mut FileData) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut edited = tx.clone();
    let mut file = decompress::decompress(session, &mut edited, inode, now)?;
    change(session, &mut edited, &mut file)?;
    save_file(&mut edited, created, inode, file, true)?;
    *tx = edited;
    Ok(())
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
        let bytes = session.read_data(run.phys, run.crypto_id, length)?;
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
    crypto_id: u64,
    blocks: u64,
    pending: bool,
}

impl Run {
    fn hole(start: u64, end: u64) -> Self {
        Self {
            start,
            phys: 0,
            crypto_id: 0,
            blocks: end.saturating_sub(start),
            pending: false,
        }
    }

    fn end(&self) -> u64 {
        self.start.saturating_add(self.blocks)
    }

    fn slice(self, start: u64, end: u64) -> Self {
        let displacement = start.saturating_sub(self.start);
        Self {
            start,
            phys: self.phys.saturating_add(displacement),
            crypto_id: if self.crypto_id == 0 {
                0
            } else {
                self.crypto_id.saturating_add(displacement)
            },
            blocks: end.saturating_sub(start),
            pending: self.pending,
        }
    }
}

struct BlockEdit<'a> {
    cut: Range<u64>,
    bytes: &'a [u8],
}

impl BlockEdit<'_> {
    fn written_end(&self, bs: u64) -> u64 {
        self.cut
            .start
            .saturating_add(div(self.bytes.len() as u64, bs))
    }
}

#[derive(Clone)]
pub(crate) struct FileData {
    /// Data runs only. Logical holes are derived from the gaps.
    runs: Vec<Run>,
    size: u64,
    stream: InodeId,
    stream_refs: u32,
    original_stream: Option<u64>,
    was_shared_clone: bool,
    bytes_written: u64,
    bytes_read: u64,
    modified: u64,
    dirty: bool,
    /// Rewritten from a compressed file in this transaction, whose compression
    /// attributes the delta check then lets go.
    decompressed: bool,
    // Full-block hashes also cover the zero padding if EOF moves to a later block.
    hashes: BTreeMap<u64, [u8; 32]>,
    eof_hash: Option<[u8; 32]>,
    boundaries: BTreeMap<u64, (u64, [u8; 32])>,
}

impl FileData {
    pub(super) fn load(tx: &Txn, id: InodeId, bs: u64) -> Result<Self, Error> {
        let raw = inode_record(tx, id)?;
        let (ino, fields) =
            InodeVal::ref_from_prefix(&raw).map_err(|_| Error::Corrupt("file inode"))?;
        if (ino.mode.get() & S_IFMT) >> 12 != DT_REG {
            return Err(Error::NotFile);
        }
        if !super::may_modify(ino) || ino.bsd_flags.get() & UF_COMPRESSED != 0 {
            return Err(Error::NotPermitted);
        }
        let ds = inode_fields(fields)?
            .into_iter()
            .find(|(field, _)| field.x_type == INO_EXT_TYPE_DSTREAM)
            .map(|(_, bytes)| {
                Dstream::read_from_bytes(bytes).map_err(|_| Error::Corrupt("file data stream"))
            })
            .transpose()?;
        let size = ds.map_or(0, |d| d.size.get());
        if ds.is_some_and(|d| d.alloced_size.get() > size.div_ceil(bs).saturating_mul(bs)) {
            return Err(Error::UnsupportedFileData);
        }
        let stream = InodeId(ino.private_id.get());
        let stream_refs = if ds.is_some() {
            tx.catalog()
                .get(&key_header(stream.0, TYPE_DSTREAM_ID))?
                .and_then(|entry| entry.value)
                .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
                .map(u32::from_le_bytes)
                .filter(|&count| count != 0)
                .ok_or(Error::Corrupt("file stream reference count"))?
        } else {
            0
        };
        let clone_flags = ino.internal_flags.get() & (INODE_WAS_CLONED | INODE_WAS_EVER_CLONED);
        if (stream_refs > 1 && clone_flags != (INODE_WAS_CLONED | INODE_WAS_EVER_CLONED))
            || ((stream != id || clone_flags & INODE_WAS_CLONED != 0)
                && clone_flags & INODE_WAS_EVER_CLONED == 0)
        {
            return Err(Error::UnsupportedFileData);
        }
        let mut file = Self {
            runs: Vec::new(),
            hashes: BTreeMap::new(),
            eof_hash: None,
            boundaries: BTreeMap::new(),
            size,
            stream,
            stream_refs,
            original_stream: (stream_refs != 0).then_some(stream.0),
            was_shared_clone: clone_flags & INODE_WAS_CLONED != 0,
            bytes_written: ds.map_or(0, |d| d.total_bytes_written.get()),
            bytes_read: ds.map_or(0, |d| d.total_bytes_read.get()),
            modified: ino.mod_time.get(),
            dirty: false,
            decompressed: false,
        };
        let mut at = 0;
        let mut bad = false;
        let encrypted = tx.encrypted();
        tx.catalog()
            .scan(&key_header(stream.0, TYPE_FILE_EXTENT), |record| {
                let Some((oid, TYPE_FILE_EXTENT, offset)) = split_key(&record.key) else {
                    return false;
                };
                if oid != stream.0 {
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
                let (default_tweak, crypto_flag) = extent_crypto(encrypted, phys);
                let crypto_id = val.crypto_id.get();
                if start != at
                    || len == 0
                    || !len.is_multiple_of(bs)
                    || flags != crypto_flag
                    || (crypto_id == 0) != (default_tweak == 0)
                    || (crypto_id != 0 && crypto_id.checked_add(div(len, bs)).is_none())
                    || phys.checked_add(div(len, bs)).is_none()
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
                        crypto_id,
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

    /// Marks the file as rewritten from a compressed one in this transaction.
    pub(super) fn mark_decompressed(&mut self) {
        self.decompressed = true;
        self.dirty = true;
    }

    /// Stages decoded bytes of a file being rewritten from its compressed form.
    pub(super) fn write_decoded<D: WritableDevice + 'static>(
        &mut self,
        session: &mut Session<D>,
        tx: &mut Txn,
        id: InodeId,
        span: Range<u64>,
        bytes: &[u8],
        now: u64,
    ) -> Result<(), Error> {
        self.write(session, tx, id, span, bytes, now)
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
            if let Some(mut old) = self.read_block(session, block, bs)? {
                let keep = self.size.saturating_sub(start).min(bs) as usize;
                old.get_mut(keep..).ok_or(Error::Overflow)?.fill(0);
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
        let eof_block = div(self.size, bs);
        let tail = if first > eof_block {
            self.zero_tail(session, self.size, bs, false)?
        } else {
            None
        };
        let mut edits = Vec::with_capacity(2);
        if let Some(tail) = tail.as_deref() {
            edits.push(BlockEdit {
                cut: eof_block..eof_block.saturating_add(1),
                bytes: tail,
            });
        }
        edits.push(BlockEdit {
            cut: first..end,
            bytes: &aligned,
        });
        self.replace_blocks(session, tx, id, &edits, size, bytes_written, now)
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
        let end = self.size.div_ceil(bs);
        let boundary = size.min(self.size);
        let bytes = self.zero_tail(session, boundary, bs, size < self.size)?;
        let start = if bytes.is_some() {
            div(boundary, bs)
        } else {
            size.div_ceil(bs).min(end)
        };
        self.replace_blocks(
            session,
            tx,
            id,
            &[BlockEdit {
                cut: start..end,
                bytes: bytes.as_deref().unwrap_or_default(),
            }],
            size,
            self.bytes_written,
            now,
        )
    }

    /// A partial EOF block may hold stale bytes beyond the logical file, especially
    /// on an inode last changed by another writer.
    fn zero_tail<D: WritableDevice + 'static>(
        &self,
        session: &mut Session<D>,
        size: u64,
        bs: u64,
        shrinking: bool,
    ) -> Result<Option<AlignedBuf>, Error> {
        let tail = size.checked_rem(bs).ok_or(Error::Overflow)?;
        if tail == 0 {
            return Ok(None);
        }
        let Some(mut block) = self.read_block(session, div(size, bs), bs)? else {
            return Ok(None);
        };
        let padding = block.get_mut(tail as usize..).ok_or(Error::Overflow)?;
        if !shrinking && padding.iter().all(|&byte| byte == 0) {
            return Ok(None);
        }
        padding.fill(0);
        Ok(Some(block))
    }

    fn read_block<D: WritableDevice + 'static>(
        &self,
        session: &mut Session<D>,
        block: u64,
        bs: u64,
    ) -> Result<Option<AlignedBuf>, Error> {
        let Some(run) = self.run_at(block) else {
            return Ok(None);
        };
        let run = run.slice(block, block.saturating_add(1));
        let old = session.read_data_for_edit(run.phys, run.crypto_id, bs as usize)?;
        if run.pending {
            let digest: [u8; 32] = Sha256::digest(&*old).into();
            if self.hashes.get(&block) != Some(&digest) {
                return Err(Error::Corrupt("staged file block failed its previous hash"));
            }
        }
        Ok(Some(old))
    }

    fn run_at(&self, block: u64) -> Option<Run> {
        let at = self.runs.partition_point(|run| run.end() <= block);
        self.runs.get(at).copied().filter(|r| r.start <= block)
    }

    /// Stage the disjoint cuts together, including a separate copy of the old EOF
    /// block when a write past EOF exposes its padding.
    #[allow(clippy::too_many_arguments)]
    fn replace_blocks<D: WritableDevice + 'static>(
        &mut self,
        session: &mut Session<D>,
        tx: &mut Txn,
        id: InodeId,
        edits: &[BlockEdit<'_>],
        size: u64,
        bytes_written: u64,
        now: u64,
    ) -> Result<(), Error> {
        let bs = tx.block_size();
        let mut boundaries = Vec::new();
        for edit in edits.iter().filter(|edit| !edit.cut.is_empty()) {
            for block in edit
                .cut
                .start
                .checked_sub(1)
                .into_iter()
                .chain([edit.cut.end])
            {
                if self.run_at(block).is_none_or(|run| run.pending)
                    || edits.iter().any(|edit| edit.cut.contains(&block))
                {
                    continue;
                }
                let offset = block.saturating_mul(bs);
                let len = size.min(self.size).saturating_sub(offset).min(bs);
                if len == 0 {
                    continue;
                }
                let data = self
                    .read_block(session, block, bs)?
                    .ok_or(Error::Corrupt("split boundary block is missing"))?;
                let prefix = data.get(..len as usize).ok_or(Error::Overflow)?;
                boundaries.push((block, (len, Sha256::digest(prefix).into())));
            }
        }
        let write: Vec<_> = edits
            .iter()
            .flat_map(|edit| {
                self.spans(edit.cut.start, edit.written_end(bs))
                    .into_iter()
                    .map(move |run| (run, edit))
            })
            .collect();
        let needs: Vec<_> = write
            .iter()
            .filter(|(run, _)| !run.pending)
            .map(|(run, _)| run.blocks)
            .collect();
        let hint = self
            .runs
            .iter()
            .rev()
            .find(|r| edits.first().is_some_and(|edit| r.start <= edit.cut.start))
            .map(|r| r.phys.saturating_add(r.blocks));
        let tail = size.checked_rem(bs).ok_or(Error::Overflow)?;
        let last = div(size, bs);
        let eof_hash = if tail == 0 {
            None
        } else if let Some(edit) = edits
            .iter()
            .find(|edit| (edit.cut.start..edit.written_end(bs)).contains(&last))
        {
            let at = bytes_for(last.saturating_sub(edit.cut.start), bs)?;
            let data = edit
                .bytes
                .get(at..at.saturating_add(tail as usize))
                .ok_or(Error::Overflow)?;
            Some(Sha256::digest(data).into())
        } else if size == self.size {
            self.eof_hash
        } else if self.hashes.contains_key(&last) && !edits.iter().any(|e| e.cut.contains(&last)) {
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

        let mut runs = self.runs.clone();
        for BlockEdit { cut, .. } in edits {
            let previous = std::mem::take(&mut runs);
            runs.reserve(previous.len());
            for run in previous {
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
        }
        let mut writes = Vec::new();
        let mut allocated = reservations.iter();
        let result = tx.edit(|tx| {
            for (run, edit) in write {
                if run.pending {
                    writes.push((run, edit));
                } else {
                    let mut at = run.start;
                    for extent in allocated
                        .next()
                        .ok_or(Error::Corrupt("missing file reservation"))?
                    {
                        let added = Run {
                            start: at,
                            phys: extent.start,
                            crypto_id: extent_crypto(tx.encrypted(), extent.start).0,
                            blocks: extent.blocks,
                            pending: true,
                        };
                        writes.push((added, edit));
                        at = added.end();
                    }
                }
            }
            runs.extend(writes.iter().map(|&(run, _)| run));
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
            let stream = self.stage(tx, id, &merged, size, bytes_written, now)?;

            let mut refs = BTreeMap::new();
            if self.stream_refs > 1 {
                for run in merged.iter().copied().filter(|r| !r.pending) {
                    cut_physical(tx, &mut refs, physical_range(run)?, -1)?;
                }
            } else {
                for edit in edits {
                    for run in self
                        .spans(edit.cut.start, edit.cut.end)
                        .into_iter()
                        .filter(|r| r.phys != 0)
                    {
                        let from = if run.pending {
                            edit.written_end(bs).max(run.start)
                        } else {
                            run.start
                        };
                        if from < run.end() {
                            cut_physical(
                                tx,
                                &mut refs,
                                physical_range(run.slice(from, run.end()))?,
                                1,
                            )?;
                        }
                    }
                }
            }
            let (mut release, mut retire) = (Vec::new(), Vec::new());
            for (start, cut) in refs {
                cut.apply(tx, start, &mut release, &mut retire)?;
            }
            for extent in reservations.iter().flatten() {
                let value = PhysicalExtentVal {
                    len_and_kind: (PHYSICAL_EXTENT_NEW | extent.blocks).into(),
                    owning_obj_id: id.0.into(),
                    refcnt: 1.into(),
                };
                tx.extentref_mut().insert(
                    &key_header(extent.start, TYPE_PHYSICAL_EXTENT),
                    Some(value.as_bytes().to_vec()),
                )?;
            }
            if !retire.is_empty() || self.original_stream.is_some() {
                let mut candidate = tx.clone();
                candidate.update_file_extents(&release, &retire)?;
                session.check_delete_fit(candidate, now)?;
            }
            // A queue or floor refusal must occur before a pending block is rewritten.
            tx.update_file_extents(&release, &retire)?;
            for (run, edit) in writes {
                write_run(session, tx, edit.bytes, edit.cut.start, run, bs)?;
            }
            Ok((merged, stream))
        });
        let (merged, stream) = match result {
            Ok(staged) => staged,
            Err(err) => {
                let unused: Vec<_> = reservations.into_iter().flatten().collect();
                if !session.is_read_only() {
                    tx.update_file_extents(&unused, &[])?;
                }
                return Err(err);
            }
        };
        // A cut can drop a large sparse range. Remove only hashes that exist.
        for edit in edits {
            let mut after = self.hashes.split_off(&edit.cut.start);
            self.hashes.append(&mut after.split_off(&edit.cut.end));
            let mut after = self.boundaries.split_off(&edit.cut.start);
            self.boundaries.append(&mut after.split_off(&edit.cut.end));
            for (block, bytes) in
                (edit.cut.start..edit.written_end(bs)).zip(edit.bytes.chunks_exact(bs as usize))
            {
                self.hashes.insert(block, Sha256::digest(bytes).into());
            }
        }
        self.boundaries.extend(boundaries);
        self.runs = merged;
        self.size = size;
        self.bytes_written = bytes_written;
        self.modified = now;
        self.stream = stream;
        self.stream_refs = u32::from(size != 0);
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
    ) -> Result<InodeId, Error> {
        let bs = tx.block_size();
        let raw = inode_record(tx, id)?;
        let (mut ino, fields) =
            InodeVal::read_from_prefix(&raw).map_err(|_| Error::Corrupt("file inode"))?;
        let original_stream_key = key_header(self.stream.0, TYPE_DSTREAM_ID);
        let mut stream_id = self.stream;
        if self.stream_refs > 1 {
            let next = &mut tx.volume_counters_mut().next_obj_id;
            stream_id = InodeId(*next);
            *next = next.checked_add(1).ok_or(Error::Overflow)?;
            ino.private_id = stream_id.0.into();
            let remaining = self.stream_refs.checked_sub(1).ok_or(Error::Overflow)?;
            tx.catalog_mut()
                .replace(&original_stream_key, Some(remaining.to_le_bytes().to_vec()))?;
        } else if self.stream_refs == 1 && size == 0 {
            tx.catalog_mut().remove(&original_stream_key)?;
        }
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
        let previous = ino.internal_flags.get() & !(INODE_IS_SPARSE | INODE_WAS_CLONED);
        ino.internal_flags = (previous | if sparse != 0 { INODE_IS_SPARSE } else { 0 }).into();
        let stream = Dstream {
            size: size.into(),
            alloced_size: allocated.into(),
            default_crypto_id: if tx.encrypted() { CRYPTO_SW_ID } else { 0 }.into(),
            total_bytes_written: bytes_written.into(),
            total_bytes_read: self.bytes_read.into(),
        };
        let mut value = ino.as_bytes().to_vec();
        value.extend(data_fields(fields, (size != 0).then_some(&stream), sparse)?);
        tx.catalog_mut()
            .replace(&key_header(id.0, TYPE_INODE), Some(value))?;
        if size != 0 && self.stream_refs != 1 {
            tx.catalog_mut().insert(
                &key_header(stream_id.0, TYPE_DSTREAM_ID),
                Some(1u32.to_le_bytes().to_vec()),
            )?;
        }

        let encrypted = tx.encrypted();
        let extents = |runs: &[Run], size: u64| {
            spans(runs, 0, size.div_ceil(bs))
                .into_iter()
                .map(|run| {
                    let (_, flag) = extent_crypto(encrypted, run.phys);
                    (
                        file_key(stream_id, run.start, bs),
                        FileExtentVal {
                            len_and_flags: (run.blocks.saturating_mul(bs) | flag).into(),
                            phys_block_num: run.phys.into(),
                            crypto_id: run.crypto_id.into(),
                        }
                        .as_bytes()
                        .to_vec(),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        };
        let mut old_extents = BTreeMap::new();
        if self.stream_refs <= 1 {
            tx.catalog().scan(&key_header(stream_id.0, TYPE_FILE_EXTENT), |record| {
                if !matches!(split_key(&record.key), Some((id, TYPE_FILE_EXTENT, _)) if id == stream_id.0) {
                    return false;
                }
                if let Some(value) = &record.value {
                    old_extents.insert(record.key.clone(), value.clone());
                }
                true
            })?;
        }
        reconcile(tx.catalog_mut(), old_extents, extents(runs, size))?;
        Ok(stream_id)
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
        for (block, (len, sha256)) in self.boundaries {
            hashes.push(WrittenRange {
                inode: id,
                offset: block.saturating_mul(bs),
                len,
                sha256,
            });
        }
        Ok(())
    }
    pub(crate) fn broke_clone(&self) -> bool {
        self.dirty && self.was_shared_clone
    }

    pub(crate) fn expectation(&self, inode: InodeId, bs: u64) -> FileUpdate {
        let as_extent = |run: Run| russet_core::data::Extent {
            logical: run.start.saturating_mul(bs),
            len: run.blocks.saturating_mul(bs),
            phys: run.phys,
            crypto_id: run.crypto_id,
        };
        FileUpdate {
            inode,
            original_stream: self.original_stream,
            broke_clone: self.broke_clone(),
            stream: self.stream.0,
            size: self.size,
            decompressed: self.decompressed,
            extents: self
                .spans(0, self.size.div_ceil(bs))
                .into_iter()
                .map(as_extent)
                .collect(),
            retained: self
                .runs
                .iter()
                .copied()
                .filter(|run| !run.pending)
                .map(as_extent)
                .collect(),
        }
    }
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

fn physical_range(run: Run) -> Result<Range<u64>, Error> {
    let end = run.phys.checked_add(run.blocks).ok_or(Error::Overflow)?;
    Ok(run.phys..end)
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
