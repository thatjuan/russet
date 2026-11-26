//! Rewriting a compressed file as an ordinary one on its first content change
//! (WRITE-DESIGN.md "Convert a compressed file", #86). The decoded content becomes an
//! ordinary data stream on fresh blocks, and `com.apple.decmpfs` and a resource fork that
//! held the payload go with their storage, all in the transaction the change is in.

use russet_core::ondisk::catalog::{CRYPTO_SW_ID, TYPE_DSTREAM_ID};
use russet_core::ondisk::catalog::{
    DECMPFS_EA_NAME, INODE_HAS_RSRC_FORK, INODE_HAS_UNCOMPRESSED_SIZE, INODE_NO_RSRC_FORK,
    INODE_WAS_CLONED, INODE_WAS_EVER_CLONED, RESOURCE_FORK_EA_NAME, UF_COMPRESSED,
};
use russet_core::{Volume, payload_in_fork};

use super::delete_data::remove_inode_data;
use super::file::FileData;
use super::*;
use crate::commit::Session;

/// The decoded bytes are read and staged this many at a time.
const CHUNK: usize = 1 << 20;

/// The size of `id`'s content if the transaction holds it as a compressed file, else
/// `None`. Every compressed inode the fixtures and captures show records the size with
/// `INODE_HAS_UNCOMPRESSED_SIZE`; one without it is not changed.
pub fn compressed_size(tx: &Txn, id: InodeId) -> Result<Option<u64>, Error> {
    let raw = names::inode_value(tx, id)?;
    let (ino, _) = InodeVal::ref_from_prefix(&raw).map_err(|_| Error::Corrupt("file inode"))?;
    if ino.bsd_flags.get() & UF_COMPRESSED == 0 {
        return Ok(None);
    }
    if ino.internal_flags.get() & INODE_HAS_UNCOMPRESSED_SIZE == 0 {
        return Err(Error::UnsupportedFileData);
    }
    Ok(Some(ino.uncompressed_size.get()))
}

/// The content change that rewrites a compressed file.
#[derive(Clone, Copy)]
pub(super) enum Change<'a> {
    Write { offset: u64, bytes: &'a [u8] },
    Resize(u64),
}

/// Replaces compressed file `id` in `tx` with an ordinary file holding its content with
/// `change` applied, and returns its staged data. The content is decoded from the
/// committed volume, which holds the compression records unchanged: they change only
/// here. The change is applied to the decoded bytes as they are staged, so the result is
/// written once; only a write or growth past the old end leaves a hole after them. Fails,
/// leaving `tx` to the caller to discard, on a type the reader does not decode, a clone,
/// a shape the reader rejects, or a lack of space.
pub(super) fn decompress<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    id: InodeId,
    change: Change<'_>,
    now: u64,
) -> Result<FileData, Error> {
    let volume = committed_volume(session)?;
    let inode = strip(&volume, tx, id, now)?;
    let mut file = FileData::load(tx, id, tx.block_size())?;
    file.mark_decompressed();
    let old = inode.size;
    // What is staged from the decoded bytes, and the write that lies beyond them.
    let (staged, beyond) = match change {
        Change::Write { offset, bytes } => {
            let end = offset
                .checked_add(bytes.len() as u64)
                .ok_or(Error::Overflow)?;
            if offset <= old {
                (old.max(end), None)
            } else {
                (old, Some((offset, end, bytes)))
            }
        }
        Change::Resize(size) => (old.min(size), None),
    };
    let mut buf = vec![0; CHUNK];
    let mut at = 0u64;
    while at < staged {
        let want = usize::try_from(staged.saturating_sub(at))
            .unwrap_or(CHUNK)
            .min(CHUNK);
        let chunk = buf.get_mut(..want).ok_or(Error::Overflow)?;
        let end = at.checked_add(want as u64).ok_or(Error::Overflow)?;
        let decoded =
            usize::try_from(old.min(end).saturating_sub(at)).map_err(|_| Error::Overflow)?;
        let (from_file, past_end) = chunk.split_at_mut(decoded);
        if volume.read(id, at, from_file)? != decoded {
            return Err(Error::Corrupt("compressed content ends before its size"));
        }
        past_end.fill(0);
        if let Change::Write { offset, bytes } = change {
            overlay(chunk, at, offset, bytes);
        }
        file.write(session, tx, id, at..end, chunk, now)?;
        at = end;
    }
    if let Some((offset, end, bytes)) = beyond {
        file.write(session, tx, id, offset..end, bytes, now)?;
    }
    if let Change::Resize(size) = change
        && size > old
    {
        file.resize(session, tx, id, size, now)?;
    }
    Ok(file)
}

/// Truncates compressed file `id` to zero in `tx` without decoding it (#160), and returns
/// its staged data. As macOS does (docs/format/census/compressed-truncate-zero-lzvn.md),
/// the inode is left an ordinary file with a data stream of size 0 and no extents, whose
/// `total_bytes_written` is the old size, and a stream-id record with one reference.
pub(super) fn empty<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    id: InodeId,
    now: u64,
) -> Result<FileData, Error> {
    let volume = committed_volume(session)?;
    let inode = strip(&volume, tx, id, now)?;
    let key = key_header(id.0, TYPE_INODE);
    let raw = names::inode_value(tx, id)?;
    let (mut ino, extras) =
        InodeVal::read_from_prefix(&raw).map_err(|_| Error::Corrupt("compressed inode"))?;
    ino.mod_time = now.into();
    ino.write_generation_counter = ino
        .write_generation_counter
        .get()
        .checked_add(1)
        .ok_or(Error::Overflow)?
        .into();
    let stream = Dstream {
        size: 0.into(),
        alloced_size: 0.into(),
        default_crypto_id: if tx.encrypted() { CRYPTO_SW_ID } else { 0 }.into(),
        total_bytes_written: inode.size.into(),
        total_bytes_read: 0.into(),
    };
    let mut value = ino.as_bytes().to_vec();
    value.extend(data_fields(extras, Some(&stream), 0)?);
    tx.catalog_mut().replace(&key, Some(value))?;
    tx.catalog_mut().insert(
        &key_header(ino.private_id.get(), TYPE_DSTREAM_ID),
        Some(1u32.to_le_bytes().to_vec()),
    )?;
    let mut file = FileData::load(tx, id, tx.block_size())?;
    file.mark_decompressed();
    Ok(file)
}

/// Removes compressed file `id`'s compression from `tx`: `com.apple.decmpfs`, the resource
/// fork when it held the payload, both with their storage, and the compression flags and
/// size, leaving an ordinary inode with no data stream. Returns the file as the
/// committed volume `volume` reads it.
fn strip(volume: &Volume, tx: &mut Txn, id: InodeId, now: u64) -> Result<Inode, Error> {
    let raw = names::inode_value(tx, id)?;
    let (ino, extras) =
        InodeVal::read_from_prefix(&raw).map_err(|_| Error::Corrupt("compressed inode"))?;
    let internal = ino.internal_flags.get();
    let fields = inode_fields(extras)?;
    // A compressed clone needs format evidence of its own (WRITE-DESIGN.md "Refusals").
    if internal & (INODE_WAS_CLONED | INODE_WAS_EVER_CLONED) != 0
        || ino.private_id.get() != id.0
        || fields.iter().any(|(f, _)| f.x_type == INO_EXT_TYPE_DSTREAM)
    {
        return Err(Error::UnsupportedFileData);
    }
    let inode = volume.inode(id)?;
    let kind = inode
        .compression
        .ok_or(Error::Corrupt("compressed inode"))?;
    let in_fork = payload_in_fork(kind).map_err(|_| Error::UnsupportedFileData)?;
    if ino.uncompressed_size.get() != inode.size {
        return Err(Error::Corrupt("compressed size disagrees with its header"));
    }
    let mut attrs = Vec::new();
    for name in std::iter::once(DECMPFS_EA_NAME).chain(in_fork.then_some(RESOURCE_FORK_EA_NAME)) {
        let key = super::xattr::key(id, name)?;
        attrs.push(tx.catalog().get(&key)?.ok_or(Error::Corrupt(
            "compressed file without its payload attribute",
        ))?);
    }
    for attr in &attrs {
        tx.catalog_mut().remove(&attr.key)?;
    }
    remove_inode_data(tx, &inode, false, &attrs)?;

    let mut ordinary = ino;
    ordinary.bsd_flags = (ino.bsd_flags.get() & !UF_COMPRESSED).into();
    let mut flags = internal & !INODE_HAS_UNCOMPRESSED_SIZE;
    if in_fork {
        flags = (flags & !INODE_HAS_RSRC_FORK) | INODE_NO_RSRC_FORK;
    }
    ordinary.internal_flags = flags.into();
    ordinary.uncompressed_size = 0.into();
    ordinary.change_time = now.into();
    let mut value = ordinary.as_bytes().to_vec();
    value.extend_from_slice(extras);
    tx.catalog_mut()
        .replace(&key_header(id.0, TYPE_INODE), Some(value))?;
    Ok(inode)
}

/// Copies the part of `bytes`, written at file offset `offset`, that falls in `chunk`,
/// which starts at file offset `at`.
fn overlay(chunk: &mut [u8], at: u64, offset: u64, bytes: &[u8]) {
    let end = at.saturating_add(chunk.len() as u64);
    let from = offset.max(at);
    let to = offset.saturating_add(bytes.len() as u64).min(end);
    if from >= to {
        return;
    }
    let (Ok(src), Ok(dst), Ok(len)) = (
        usize::try_from(from.saturating_sub(offset)),
        usize::try_from(from.saturating_sub(at)),
        usize::try_from(to.saturating_sub(from)),
    ) else {
        return;
    };
    if let (Some(dst), Some(src)) = (
        chunk.get_mut(dst..dst.saturating_add(len)),
        bytes.get(src..src.saturating_add(len)),
    ) {
        dst.copy_from_slice(src);
    }
}

fn committed_volume<D: WritableDevice + 'static>(session: &Session<D>) -> Result<Volume, Error> {
    let container = session.committed().clone();
    let infos = container.volumes()?;
    let [info] = infos.as_slice() else {
        return Err(Error::Corrupt("expected a single volume"));
    };
    Ok(Volume::open(
        container.clone(),
        info,
        session.reader_key(),
        None,
    )?)
}
