//! Rename and removal of directory entries created during this mount.

use russet_core::catalog::{decode_drec, decode_inode};
use russet_core::ondisk::catalog::TYPE_FILE_EXTENT;

use super::*;
use crate::btree::Record;
use crate::commit::Session;

/// The directory entry visible in the transaction, with its on-disk spelling.
pub fn lookup_entry(
    tx: &Txn,
    parent: InodeId,
    name: &[u8],
) -> Result<Option<russet_core::DirEntry>, Error> {
    find_entry(tx, parent, name)?
        .map(|r| {
            let key = DrecKey::parse(&r.key, tx.name_rule(), 0)?
                .ok_or(Error::Corrupt("directory-entry key"))?;
            Ok(decode_drec(
                key.name,
                r.value
                    .as_deref()
                    .ok_or(Error::Corrupt("directory entry"))?,
                0,
            )?)
        })
        .transpose()
}

/// The inodes whose cached views a completed rename may have changed.
pub struct Rename {
    pub inode: InodeId,
    pub replaced: Option<InodeId>,
}

/// Moves a session-created entry, replacing an eligible session-created target.
/// Renaming an entry to itself, including through a name alias, returns `None`.
pub fn rename<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    from: (InodeId, &[u8]),
    to: (InodeId, &[u8]),
    no_replace: bool,
    now: u64,
) -> Result<Option<Rename>, Error> {
    let (old_parent, old_name) = from;
    let (new_parent, new_name) = to;
    let rule = tx.name_rule();
    check_name(rule, new_name)?;
    let source = entry_to_change(session, tx, staged, old_parent, old_name)?;
    let new_key = drec_key(rule, new_parent.0, new_name)?;
    let target = find_entry(tx, new_parent, new_name)?;
    let target = match target {
        Some(record) if record.key == source.entry.key => {
            if no_replace {
                return Err(Error::Exists);
            }
            return Ok(None);
        }
        Some(record) => {
            let target = changeable_entry(session, tx, staged, new_parent, record)?;
            if no_replace {
                return Err(Error::Exists);
            }
            check_removal(&target.inode, source.inode.kind == FileKind::Dir)?;
            Some(target)
        }
        None => None,
    };
    let id = source.inode.id;
    if source.inode.kind == FileKind::Dir && old_parent != new_parent {
        check_ancestry(tx, id, new_parent)?;
    }
    let replaced = target.as_ref().map(|t| t.inode.id);
    let removal = target
        .as_ref()
        .map(|t| Removal::new(tx, &t.inode))
        .transpose()?;
    let (mut raw, old_fields) =
        InodeVal::read_from_prefix(&source.value).map_err(|_| Error::Corrupt("renamed inode"))?;
    raw.parent_id = new_parent.0.into();
    raw.change_time = now.into();
    let mut fields = inode_fields(old_fields)?;
    let mut c_name = new_name.to_vec();
    c_name.push(0);
    fields.retain(|(header, _)| header.x_type != INO_EXT_TYPE_NAME);
    push_field(&mut fields, INO_EXT_TYPE_NAME, XF_DO_NOT_COPY, &c_name);
    let mut value = raw.as_bytes().to_vec();
    value.extend(encode_fields(fields)?);
    let new_inode = decode_inode(id, &value, 0)?;
    let mut entry_value = source.entry.value.ok_or(Error::Corrupt("renamed entry"))?;
    if old_parent != new_parent || replaced.is_some() {
        let (entry, _) = DrecVal::mut_from_prefix(&mut entry_value)
            .map_err(|_| Error::Corrupt("renamed entry"))?;
        entry.date_added = now.into();
    }
    let (old_dir, new_dir) = tx.edit(|tx| {
        let old_delta = if old_parent != new_parent || replaced.is_some() {
            -1
        } else {
            0
        };
        let old_dir = update_parent(tx, old_parent, old_delta, now)?;
        let new_dir = if new_parent != old_parent {
            Some(update_parent(
                tx,
                new_parent,
                i32::from(replaced.is_none()),
                now,
            )?)
        } else {
            None
        };
        let catalog = tx.catalog_mut();
        // Keep the target key in place when possible, as macOS does.
        if target.as_ref().is_some_and(|t| t.entry.key == new_key) {
            catalog.replace(&new_key, Some(entry_value))?;
        } else {
            catalog.insert(&new_key, Some(entry_value))?;
            if let Some(target) = &target {
                catalog.remove(&target.entry.key)?;
            }
        }
        catalog.remove(&source.entry.key)?;
        catalog.replace(&key_header(id.0, TYPE_INODE), Some(value))?;
        if let Some(removal) = removal {
            removal.apply(tx)?;
        }
        Ok::<_, Error>((old_dir, new_dir))
    })?;
    if let Some(replaced) = replaced {
        staged.retain(|entry| entry.inode.id != replaced);
    }
    update_staged(staged, old_dir);
    if let Some(dir) = new_dir {
        update_staged(staged, dir);
    }
    update_staged(staged, new_inode);
    Ok(Some(Rename {
        inode: id,
        replaced,
    }))
}

/// Removes a session-created regular file or symlink and its records.
pub fn unlink<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: InodeId,
    name: &[u8],
    now: u64,
) -> Result<InodeId, Error> {
    remove(session, tx, staged, (parent, name), false, now)
}

/// Removes a session-created empty directory and its records.
pub fn rmdir<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: InodeId,
    name: &[u8],
    now: u64,
) -> Result<InodeId, Error> {
    remove(session, tx, staged, (parent, name), true, now)
}

fn remove<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    (parent, name): (InodeId, &[u8]),
    directory: bool,
    now: u64,
) -> Result<InodeId, Error> {
    let entry = entry_to_change(session, tx, staged, parent, name)?;
    let id = entry.inode.id;
    check_removal(&entry.inode, directory)?;
    let removal = Removal::new(tx, &entry.inode)?;
    let dir = tx.edit(|tx| {
        let dir = update_parent(tx, parent, -1, now)?;
        tx.catalog_mut().remove(&entry.entry.key)?;
        removal.apply(tx)?;
        Ok::<_, Error>(dir)
    })?;
    staged.retain(|entry| entry.inode.id != id);
    update_staged(staged, dir);
    Ok(id)
}

struct Entry {
    entry: Record,
    value: Vec<u8>,
    inode: Inode,
}

fn entry_to_change<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &Txn,
    staged: &[Created],
    parent: InodeId,
    name: &[u8],
) -> Result<Entry, Error> {
    let record = find_entry(tx, parent, name)?.ok_or(Error::NotFound)?;
    changeable_entry(session, tx, staged, parent, record)
}

fn changeable_entry<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &Txn,
    staged: &[Created],
    parent: InodeId,
    entry: Record,
) -> Result<Entry, Error> {
    let name = DrecKey::parse(&entry.key, tx.name_rule(), 0)?
        .ok_or(Error::Corrupt("directory entry key"))?
        .name;
    let decoded = decode_drec(
        name,
        entry
            .value
            .as_deref()
            .ok_or(Error::Corrupt("directory entry"))?,
        0,
    )?;
    let id = decoded.id;
    require_created(session, tx, staged, id)?;
    let value = inode_value(tx, id)?;
    let (raw, _) = InodeVal::ref_from_prefix(&value).map_err(|_| Error::Corrupt("inode record"))?;
    let inode = decode_inode(id, &value, 0)?;
    // A session-created inode has just its primary entry. Check its identity
    // before using membership in the session's set to authorize entry removal.
    if !may_modify(raw)
        || inode.parent != parent
        || inode.private_id != id.0
        || inode.name.as_deref() != Some(name)
        || (inode.kind != FileKind::Dir && inode.nlink != 1)
    {
        return Err(Error::NotPermitted);
    }
    Ok(Entry {
        entry,
        value,
        inode,
    })
}

fn check_removal(inode: &Inode, directory: bool) -> Result<(), Error> {
    match (directory, inode.kind) {
        (true, FileKind::Dir) if inode.nlink != 2 => Err(Error::NotEmpty),
        (true, FileKind::Dir) => Ok(()),
        (true, _) => Err(Error::NotDirectory),
        (false, FileKind::Dir) => Err(Error::NotFile),
        (false, _) => Ok(()),
    }
}

fn check_ancestry(tx: &Txn, moving: InodeId, mut parent: InodeId) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    while parent != InodeId(2) {
        if parent == moving {
            return Err(Error::Invalid);
        }
        if !seen.insert(parent.0) {
            return Err(Error::Corrupt("directory ancestry cycle"));
        }
        let value = inode_value(tx, parent)?;
        let (raw, _) =
            InodeVal::ref_from_prefix(&value).map_err(|_| Error::Corrupt("ancestor inode"))?;
        parent = InodeId(raw.parent_id.get());
    }
    Ok(())
}

pub(super) fn inode_value(tx: &Txn, id: InodeId) -> Result<Vec<u8>, Error> {
    tx.catalog()
        .get(&key_header(id.0, TYPE_INODE))?
        .and_then(|r| r.value)
        .ok_or(Error::NotFound)
}

fn update_parent(tx: &mut Txn, id: InodeId, delta: i32, now: u64) -> Result<Inode, Error> {
    let mut value = inode_value(tx, id)?;
    let (dir, _) =
        InodeVal::mut_from_prefix(&mut value).map_err(|_| Error::Corrupt("parent inode"))?;
    if (dir.mode.get() & S_IFMT) >> 12 != DT_DIR {
        return Err(Error::NotDirectory);
    }
    if !may_create_in(dir) || !may_modify(dir) {
        return Err(Error::NotPermitted);
    }
    dir.nchildren_or_nlink = dir
        .nchildren_or_nlink
        .get()
        .checked_add_signed(delta)
        .ok_or(Error::Overflow)?
        .into();
    dir.write_generation_counter = dir
        .write_generation_counter
        .get()
        .checked_add(1)
        .ok_or(Error::Overflow)?
        .into();
    dir.mod_time = now.into();
    dir.change_time = now.into();
    let inode = decode_inode(id, &value, 0)?;
    tx.catalog_mut()
        .replace(&key_header(id.0, TYPE_INODE), Some(value))?;
    Ok(inode)
}

pub(super) fn update_staged(staged: &mut [Created], inode: Inode) {
    if let Some(entry) = staged.iter_mut().find(|entry| entry.inode.id == inode.id) {
        entry.parent = inode.parent;
        if let Some(name) = &inode.name {
            entry.name.clone_from(name);
        }
        entry.inode = inode;
    }
}

struct Removal {
    id: InodeId,
    kind: FileKind,
    keys: Vec<Vec<u8>>,
    data: Option<file::FileRemoval>,
}

impl Removal {
    fn new(tx: &Txn, inode: &Inode) -> Result<Self, Error> {
        let id = inode.id;
        let kind = inode.kind;
        let mut keys = Vec::new();
        let mut unexpected = false;
        tx.catalog().scan(&key_header(id.0, 0), |r| {
            let Some((oid, kind, _)) = split_key(&r.key) else {
                return false;
            };
            if oid != id.0 {
                return false;
            }
            if !matches!(
                kind,
                TYPE_INODE | TYPE_XATTR | TYPE_FILE_EXTENT | file::TYPE_DSTREAM_ID
            ) {
                unexpected = true;
                return false;
            }
            keys.push(r.key.clone());
            true
        })?;
        if unexpected {
            return Err(Error::NotPermitted);
        }
        let data = (kind == FileKind::File)
            .then(|| file::remove_data(tx, id))
            .transpose()?;
        Ok(Self {
            id,
            kind,
            keys,
            data,
        })
    }

    fn apply(self, tx: &mut Txn) -> Result<(), Error> {
        let counters = tx.volume_counters_mut();
        let count = match self.kind {
            FileKind::Dir => &mut counters.directories,
            FileKind::Symlink => &mut counters.symlinks,
            _ => &mut counters.files,
        };
        *count = count.checked_sub(1).ok_or(Error::Overflow)?;
        for key in self.keys {
            tx.catalog_mut().remove(&key)?;
        }
        if let Some(data) = self.data {
            data.apply(tx, self.id)?;
        }
        Ok(())
    }
}
