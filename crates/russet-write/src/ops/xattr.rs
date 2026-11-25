//! Embedded extended attributes belonging to session-created inodes.

use russet_core::ondisk::catalog::{DECMPFS_EA_NAME, RESOURCE_FORK_EA_NAME};

use super::*;
use crate::commit::Session;

#[derive(Clone, Copy)]
pub enum XattrChange<'a> {
    Set(&'a [u8]),
    Create(&'a [u8]),
    Replace(&'a [u8]),
    Remove,
}

/// Sets or removes an embedded attribute and updates the inode's change time.
pub fn change_xattr<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut [Created],
    id: InodeId,
    name: &[u8],
    change: XattrChange<'_>,
    now: u64,
) -> Result<(), Error> {
    require_created(session, tx, staged, id)?;
    if matches!(
        name,
        SYMLINK_EA_NAME | DECMPFS_EA_NAME | RESOURCE_FORK_EA_NAME
    ) {
        return Err(Error::NotPermitted);
    }
    let key = key(id, name)?;
    let exists = tx.catalog().get(&key)?.is_some();
    let value = match change {
        XattrChange::Create(_) if exists => return Err(Error::Exists),
        XattrChange::Replace(_) | XattrChange::Remove if !exists => return Err(Error::NoAttribute),
        XattrChange::Set(value) | XattrChange::Create(value) | XattrChange::Replace(value) => {
            Some(embedded(value, 0)?)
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
    tx.edit(|tx| {
        tx.catalog_mut()
            .replace(&key_header(id.0, TYPE_INODE), Some(raw))?;
        let catalog = tx.catalog_mut();
        match value {
            Some(value) if exists => catalog.replace(&key, Some(value)),
            Some(value) => catalog.insert(&key, Some(value)),
            None => catalog.remove(&key),
        }
        .map_err(|err| match err {
            crate::btree::Error::NodeFull => Error::AttributeTooLarge,
            err => err.into(),
        })
    })?;
    super::names::update_staged(staged, inode);
    Ok(())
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

/// Reads an embedded attribute of a session-created inode in the open transaction.
pub fn xattr(tx: &Txn, id: InodeId, name: &[u8]) -> Result<Option<Vec<u8>>, Error> {
    if name == DECMPFS_EA_NAME {
        return Ok(None);
    }
    let record = tx.catalog().get(&key(id, name)?)?;
    record
        .and_then(|r| r.value)
        .map(|value| {
            let (head, data) = XattrVal::ref_from_prefix(&value)
                .map_err(|_| Error::Corrupt("attribute record"))?;
            if head.flags.get() & XATTR_DATA_EMBEDDED == 0 {
                return Err(Error::AttributeTooLarge);
            }
            data.get(..usize::from(head.xdata_len.get()))
                .map(<[u8]>::to_vec)
                .ok_or(Error::Corrupt("attribute length"))
        })
        .transpose()
}

/// Lists visible attributes of a session-created inode in the open transaction.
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
