//! Rewriting a compressed file as an ordinary one on its first content change
//! (WRITE-DESIGN.md "Convert a compressed file", #86). The decoded content becomes an
//! ordinary data stream on fresh blocks, and `com.apple.decmpfs` and a resource fork that
//! held the payload go with their storage, all in the transaction the change is in.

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

/// Replaces compressed file `id` in `tx` with an ordinary file of the same content and
/// returns its staged data, ready for the change that asked for it. The content is
/// decoded from the committed volume, which holds the compression records unchanged:
/// they change only here. Fails, leaving `tx` to the caller to discard, on a type the
/// reader does not decode, a clone, a shape the reader rejects, or a lack of space.
pub(super) fn decompress<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    id: InodeId,
    now: u64,
) -> Result<FileData, Error> {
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
    let volume = committed_volume(session)?;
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

    let mut file = FileData::load(tx, id, tx.block_size())?;
    file.mark_decompressed();
    let mut buf = vec![0; CHUNK];
    let mut at = 0u64;
    while at < inode.size {
        let want = usize::try_from(inode.size.saturating_sub(at))
            .unwrap_or(CHUNK)
            .min(CHUNK);
        let chunk = buf.get_mut(..want).ok_or(Error::Overflow)?;
        if volume.read(id, at, chunk)? != want {
            return Err(Error::Corrupt("compressed content ends before its size"));
        }
        let end = at.checked_add(want as u64).ok_or(Error::Overflow)?;
        file.write_decoded(session, tx, id, at..end, chunk, now)?;
        at = end;
    }
    Ok(file)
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
