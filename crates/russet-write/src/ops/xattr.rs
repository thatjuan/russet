//! User attributes: embedded up to `XATTR_MAX_EMBEDDED` bytes, in a data stream above it,
//! as macOS stores them (`docs/format/census/setxattr-*.md`, `removexattr*.md`).

use russet_core::check::WrittenAttribute;
use russet_core::ondisk::catalog::{
    CRYPTO_SW_ID, DECMPFS_EA_NAME, FileExtentVal, PHYSICAL_EXTENT_NEW, PRIV_DIR_INO_NUM,
    PhysicalExtentVal, RESOURCE_FORK_EA_NAME, TYPE_FILE_EXTENT, TYPE_PHYSICAL_EXTENT,
    XATTR_DATA_STREAM, XattrDstream,
};
use sha2::{Digest, Sha256};

use super::*;
use crate::commit::Session;

#[derive(Clone, Copy)]
pub enum XattrChange<'a> {
    Set(&'a [u8]),
    Create(&'a [u8]),
    Replace(&'a [u8]),
    Remove,
}

/// The flags macOS gives a user attribute's stream: `XATTR_DATA_STREAM` and 0x10, a bit
/// the reference does not define.
const XATTR_STREAM_FLAGS: u16 = XATTR_DATA_STREAM | 0x0010;

/// Sets or removes a user attribute and updates the inode's change time. A value too
/// large to embed goes to a fresh stream, and a stream the attribute stops using is
/// retired. Attributes the file system or compression owns are refused.
pub fn change_xattr<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    staged: &mut [Created],
    id: InodeId,
    name: &[u8],
    change: XattrChange<'_>,
    now: u64,
) -> Result<(), Error> {
    require_current(session, tx)?;
    if protected(name) {
        return Err(Error::NotPermitted);
    }
    let key = key(id, name)?;
    let old = tx.catalog().get(&key)?.and_then(|r| r.value);
    let value = match change {
        XattrChange::Create(_) if old.is_some() => return Err(Error::Exists),
        XattrChange::Replace(_) | XattrChange::Remove if old.is_none() => {
            return Err(Error::NoAttribute);
        }
        XattrChange::Set(value) | XattrChange::Create(value) | XattrChange::Replace(value) => {
            Some(value)
        }
        XattrChange::Remove => None,
    };
    let mut raw = super::names::inode_value(tx, id)?;
    let (inode, _) =
        InodeVal::mut_from_prefix(&mut raw).map_err(|_| Error::Corrupt("inode record"))?;
    if !may_modify(inode) {
        return Err(Error::NotPermitted);
    }
    inode.change_time = now.into();
    let inode = russet_core::catalog::decode_inode(id, &raw, 0)?;
    let old_stream = old.as_deref().map(stream_of).transpose()?.flatten();
    let mut edited = tx.clone();
    let record = match value {
        None => None,
        Some(value) if value.len() <= XATTR_MAX_EMBEDDED => Some(embedded(value, 0)?),
        Some(value) => Some(stream(session, &mut edited, value, now)?),
    };
    edited
        .catalog_mut()
        .replace(&key_header(id.0, TYPE_INODE), Some(raw))?;
    let catalog = edited.catalog_mut();
    match record {
        Some(record) if old.is_some() => catalog.replace(&key, Some(record)),
        Some(record) => catalog.insert(&key, Some(record)),
        None => catalog.remove(&key),
    }
    .map_err(|err| match err {
        crate::btree::Error::NodeFull => Error::AttributeTooLarge,
        err => err.into(),
    })?;
    if let Some(stream) = old_stream {
        super::delete_data::remove_streams(&mut edited, BTreeSet::from([stream]))?;
        session.check_delete_fit(edited.clone(), now)?;
    }
    let changes = &mut edited.changes;
    changes.attributed.insert(id.0);
    changes
        .attributes
        .retain(|a| !(a.inode == id && a.name == name));
    changes.attributes.push(WrittenAttribute {
        inode: id,
        name: name.to_vec(),
        sha256: value.map(|v| Sha256::digest(v).into()),
    });
    *tx = edited;
    super::names::update_staged(staged, inode);
    Ok(())
}

/// The attributes a caller may not set or remove: a symlink's target, compression's
/// attributes and the resource fork, and the rest of the file system's own.
fn protected(name: &[u8]) -> bool {
    matches!(
        name,
        SYMLINK_EA_NAME | DECMPFS_EA_NAME | RESOURCE_FORK_EA_NAME
    ) || name.starts_with(b"com.apple.fs.")
}

/// The stream an attribute record keeps its value in, if it is not embedded.
fn stream_of(value: &[u8]) -> Result<Option<u64>, Error> {
    let (head, data) =
        XattrVal::ref_from_prefix(value).map_err(|_| Error::Corrupt("attribute record"))?;
    if head.flags.get() & XATTR_DATA_EMBEDDED != 0 {
        return Ok(None);
    }
    if head.flags.get() != XATTR_STREAM_FLAGS {
        return Err(Error::NotPermitted);
    }
    let stream =
        XattrDstream::ref_from_bytes(data).map_err(|_| Error::Corrupt("attribute stream"))?;
    Ok(Some(stream.xattr_obj_id.get()))
}

/// Writes `value` to fresh blocks under a fresh stream identifier and returns the
/// attribute record naming it. As on macOS the stream has no stream-id record, its
/// physical extents belong to the stream, and the private directory's times move and its
/// generation by two.
fn stream<D: WritableDevice + 'static>(
    session: &mut Session<D>,
    tx: &mut Txn,
    value: &[u8],
    now: u64,
) -> Result<Vec<u8>, Error> {
    let bs = tx.block_size();
    let len = value.len() as u64;
    let blocks = len.div_ceil(bs);
    let stream = {
        let counters = tx.volume_counters_mut();
        let id = counters.next_obj_id;
        counters.next_obj_id = id.checked_add(1).ok_or(Error::Overflow)?;
        id
    };
    let encrypted = tx.encrypted();
    let mut logical = 0u64;
    for extent in tx.reserve_write(&[blocks], None)?.into_iter().flatten() {
        let from = usize::try_from(logical.saturating_mul(bs)).map_err(|_| Error::Overflow)?;
        let size =
            usize::try_from(extent.blocks.saturating_mul(bs)).map_err(|_| Error::Overflow)?;
        // The device takes block-aligned buffers.
        let mut buf = russet_core::device::AlignedBuf::zeroed(size);
        let part = value.get(from..).unwrap_or_default();
        let part = part.get(..size.min(part.len())).unwrap_or_default();
        buf.get_mut(..part.len())
            .ok_or(Error::Overflow)?
            .copy_from_slice(part);
        session.write_data(tx, extent.start, &buf)?;
        let (crypto_id, flag) = super::file::extent_crypto(encrypted, extent.start);
        let file_extent = FileExtentVal {
            len_and_flags: (extent.blocks.saturating_mul(bs) | flag).into(),
            phys_block_num: extent.start.into(),
            crypto_id: crypto_id.into(),
        };
        tx.catalog_mut().insert(
            &super::file::file_key(InodeId(stream), logical, bs),
            Some(file_extent.as_bytes().to_vec()),
        )?;
        let physical = PhysicalExtentVal {
            len_and_kind: (PHYSICAL_EXTENT_NEW | extent.blocks).into(),
            owning_obj_id: stream.into(),
            refcnt: 1.into(),
        };
        tx.extentref_mut().insert(
            &key_header(extent.start, TYPE_PHYSICAL_EXTENT),
            Some(physical.as_bytes().to_vec()),
        )?;
        logical = logical.checked_add(extent.blocks).ok_or(Error::Overflow)?;
    }
    if logical != blocks {
        return Err(Error::Corrupt("attribute stream reservation"));
    }
    let private = key_header(PRIV_DIR_INO_NUM, TYPE_INODE);
    let mut dir = tx
        .catalog()
        .get(&private)?
        .and_then(|r| r.value)
        .ok_or(Error::Corrupt("private directory"))?;
    let (raw, _) =
        InodeVal::mut_from_prefix(&mut dir).map_err(|_| Error::Corrupt("private directory"))?;
    raw.mod_time = now.into();
    raw.change_time = now.into();
    raw.write_generation_counter = raw
        .write_generation_counter
        .get()
        .checked_add(2)
        .ok_or(Error::Overflow)?
        .into();
    tx.catalog_mut().replace(&private, Some(dir))?;
    let head = XattrVal {
        flags: XATTR_STREAM_FLAGS.into(),
        xdata_len: (size_of::<XattrDstream>() as u16).into(),
    };
    let data = XattrDstream {
        xattr_obj_id: stream.into(),
        dstream: Dstream {
            size: len.into(),
            alloced_size: blocks.saturating_mul(bs).into(),
            default_crypto_id: if encrypted { CRYPTO_SW_ID } else { 0 }.into(),
            total_bytes_written: 0.into(),
            total_bytes_read: 0.into(),
        },
    };
    let mut record = head.as_bytes().to_vec();
    record.extend_from_slice(data.as_bytes());
    Ok(record)
}

pub(super) fn key(id: InodeId, name: &[u8]) -> Result<Vec<u8>, Error> {
    if name.is_empty() || name.contains(&0) {
        return Err(Error::Invalid);
    }
    if name.len() > NAME_MAX {
        return Err(Error::TooLong);
    }
    let len = u16::try_from(name.len().saturating_add(1)).map_err(|_| Error::Overflow)?;
    let mut key = key_header(id.0, TYPE_XATTR).to_vec();
    key.extend_from_slice(&len.to_le_bytes());
    key.extend_from_slice(name);
    key.push(0);
    Ok(key)
}

pub(super) fn embedded(data: &[u8], flags: u16) -> Result<Vec<u8>, Error> {
    if data.len() > XATTR_MAX_EMBEDDED {
        return Err(Error::AttributeTooLarge);
    }
    let head = XattrVal {
        flags: (flags | XATTR_DATA_EMBEDDED).into(),
        xdata_len: (data.len() as u16).into(),
    };
    let mut value = head.as_bytes().to_vec();
    value.extend_from_slice(data);
    Ok(value)
}

/// Reads an attribute of an inode in the open transaction, from its stream when it has
/// one. Compression's attribute reads as absent, as the reader hides it.
pub fn xattr<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &Txn,
    id: InodeId,
    name: &[u8],
) -> Result<Option<Vec<u8>>, Error> {
    if name == DECMPFS_EA_NAME {
        return Ok(None);
    }
    let Some(value) = tx.catalog().get(&key(id, name)?)?.and_then(|r| r.value) else {
        return Ok(None);
    };
    let (head, data) =
        XattrVal::ref_from_prefix(&value).map_err(|_| Error::Corrupt("attribute record"))?;
    if head.flags.get() & XATTR_DATA_EMBEDDED != 0 {
        return data
            .get(..usize::from(head.xdata_len.get()))
            .map(|d| Some(d.to_vec()))
            .ok_or(Error::Corrupt("attribute length"));
    }
    let ds = XattrDstream::ref_from_bytes(data).map_err(|_| Error::Corrupt("attribute stream"))?;
    let stream = ds.xattr_obj_id.get();
    let size = usize::try_from(ds.dstream.size.get()).map_err(|_| Error::Overflow)?;
    let mut out = Vec::with_capacity(size);
    let mut bad = false;
    let mut extents = Vec::new();
    tx.catalog()
        .scan(&key_header(stream, TYPE_FILE_EXTENT), |r| {
            if !matches!(split_key(&r.key), Some((oid, TYPE_FILE_EXTENT, _)) if oid == stream) {
                return false;
            }
            match r.value.as_deref().map(FileExtentVal::read_from_bytes) {
                Some(Ok(e)) => extents.push(e),
                _ => bad = true,
            }
            !bad
        })?;
    if bad {
        return Err(Error::Corrupt("attribute stream extent"));
    }
    for e in extents {
        let len = usize::try_from(e.len_and_flags.get() & FILE_EXTENT_LEN_MASK)
            .map_err(|_| Error::Overflow)?;
        let bytes = session.read_data(e.phys_block_num.get(), e.crypto_id.get(), len)?;
        out.extend_from_slice(&bytes);
    }
    if out.len() < size {
        return Err(Error::Corrupt("attribute stream is short"));
    }
    out.truncate(size);
    Ok(Some(out))
}

/// Lists visible attributes of an inode in the open transaction.
pub fn xattr_names(tx: &Txn, id: InodeId) -> Result<Vec<Vec<u8>>, Error> {
    let mut names = Vec::new();
    let mut bad = false;
    tx.catalog().scan(&key_header(id.0, TYPE_XATTR), |r| {
        let Some((oid, TYPE_XATTR, tail)) = split_key(&r.key) else {
            return false;
        };
        if oid != id.0 {
            return false;
        }
        let Some((length, rest)) = tail.split_first_chunk::<2>() else {
            bad = true;
            return false;
        };
        if rest.len() != usize::from(u16::from_le_bytes(*length)) {
            bad = true;
            return false;
        }
        let Some(name) = rest.strip_suffix(&[0]) else {
            bad = true;
            return false;
        };
        if !matches!(name, SYMLINK_EA_NAME | DECMPFS_EA_NAME) {
            names.push(name.to_vec());
        }
        true
    })?;
    if bad {
        return Err(Error::Corrupt("attribute key"));
    }
    Ok(names)
}
