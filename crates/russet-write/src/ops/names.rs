//! Rename, hard links and removal of eligible directory entries.

use russet_core::catalog::{decode_drec, decode_inode, unlinked_name};
use russet_core::ondisk::catalog::{
    DREC_EXT_TYPE_SIBLING_ID, INO_EXT_TYPE_DIR_STATS_KEY, INO_EXT_TYPE_DOCUMENT_ID,
    PRIV_DIR_INO_NUM, ROOT_DIR_INO_NUM, TYPE_DIR_STATS, TYPE_DSTREAM_ID, TYPE_FILE_EXTENT,
    TYPE_SIBLING_LINK, TYPE_SIBLING_MAP, UF_TRACKED,
};

use super::*;
use crate::btree::Record;
use crate::commit::Session;

use super::delete_data::{records_of_type, remove_inode_data};

const PRIVATE: InodeId = InodeId(PRIV_DIR_INO_NUM);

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
    /// Whether the replaced file lost its last name and waits, for its open handles, in
    /// the private directory.
    pub retained: bool,
}

#[derive(Default)]
pub struct RenameOptions {
    pub no_replace: bool,
    /// Retain a regular replacement target for its open handles.
    pub keep_target: bool,
}

impl From<bool> for RenameOptions {
    fn from(no_replace: bool) -> Self {
        Self {
            no_replace,
            keep_target: false,
        }
    }
}

/// Moves an eligible entry, replacing an eligible target, as macOS does
/// (`docs/format/census/rename-*.md`). A linked entry keeps its sibling id, and its
/// sibling link follows it; the inode's own parent and name follow only its primary
/// entry. A replaced target loses its name as by `unlink`. Renaming an entry to itself,
/// or to another name of its inode, returns `None`. A file or directory replacing one
/// with a document id takes the id unless it has its own. When both files have ids, the
/// target keeps its id if another hard link remains (docs/format/document-ids.md).
pub fn rename<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    from: (InodeId, &[u8]),
    to: (InodeId, &[u8]),
    options: impl Into<RenameOptions>,
    now: u64,
) -> Result<Option<Rename>, Error> {
    let (old_parent, old_name) = from;
    let (new_parent, new_name) = to;
    let RenameOptions {
        no_replace,
        keep_target,
    } = options.into();
    require_current(session, tx)?;
    let rule = tx.name_rule();
    check_name(rule, new_name)?;
    check_delete_ancestry(tx, old_parent)?;
    check_delete_ancestry(tx, new_parent)?;
    let record = find_entry(tx, old_parent, old_name)?.ok_or(Error::NotFound)?;
    let source = decode_entry(tx, old_parent, record)?;
    let id = source.inode.id;
    if id.0 <= PRIV_DIR_INO_NUM {
        return Err(Error::NotPermitted);
    }
    let new_key = drec_key(rule, new_parent.0, new_name)?;
    let target = match find_entry(tx, new_parent, new_name)? {
        Some(record) if record.key == source.entry.key => {
            if no_replace {
                return Err(Error::Exists);
            }
            return Ok(None);
        }
        Some(record) => {
            if no_replace {
                return Err(Error::Exists);
            }
            let target = decode_entry(tx, new_parent, record)?;
            if target.inode.id == id {
                return Ok(None);
            }
            if target.inode.id.0 <= PRIV_DIR_INO_NUM {
                return Err(Error::NotPermitted);
            }
            check_removal(&target.inode, source.inode.kind == FileKind::Dir)?;
            Some(target)
        }
        None => None,
    };
    if source.inode.kind == FileKind::Dir && old_parent != new_parent {
        check_ancestry(tx, id, new_parent)?;
    }
    let sibling = entry_sibling(&source)?;
    // The stored spelling, which the caller's may differ from by case or form.
    let primary = source.inode.parent == old_parent
        && source.inode.name.as_deref() == Some(source.name.as_slice());
    let replaced = target.as_ref().map(|t| t.inode.id);
    // A replaced file with other names keeps its inode and loses just this one.
    let target_linked = target
        .as_ref()
        .is_some_and(|t| t.inode.kind != FileKind::Dir && t.inode.nlink > 1);
    let (mut raw, old_fields) =
        InodeVal::read_from_prefix(&source.value).map_err(|_| Error::Corrupt("renamed inode"))?;
    raw.change_time = now.into();
    let mut value = Vec::new();
    if primary {
        raw.parent_id = new_parent.0.into();
        let mut fields = inode_fields(old_fields)?;
        let mut c_name = new_name.to_vec();
        c_name.push(0);
        fields.retain(|(header, _)| header.x_type != INO_EXT_TYPE_NAME);
        push_field(&mut fields, INO_EXT_TYPE_NAME, XF_DO_NOT_COPY, &c_name);
        value.extend_from_slice(raw.as_bytes());
        value.extend(encode_fields(fields)?);
    } else {
        value.extend_from_slice(raw.as_bytes());
        value.extend_from_slice(old_fields);
    }
    // The replacement takes the target's document id and UF_TRACKED if it has no id.
    let inherited = match &target {
        Some(target) if source.inode.document_id.is_none() => document_id(target)?,
        _ => None,
    };
    if let Some(field) = &inherited {
        value = with_document_id(&value, Some(field))?;
    }
    let new_inode = decode_inode(id, &value, 0)?;
    let mut entry_value = source
        .entry
        .value
        .clone()
        .ok_or(Error::Corrupt("renamed entry"))?;
    if old_parent != new_parent || replaced.is_some() {
        let (entry, _) = DrecVal::mut_from_prefix(&mut entry_value)
            .map_err(|_| Error::Corrupt("renamed entry"))?;
        entry.date_added = now.into();
    }
    let mut edited = tx.clone();
    let old_delta = if old_parent != new_parent || replaced.is_some() {
        -1
    } else {
        0
    };
    let old_dir = update_parent(&mut edited, old_parent, old_delta, now)?;
    let new_dir = if new_parent != old_parent {
        Some(update_parent(
            &mut edited,
            new_parent,
            i32::from(replaced.is_none()),
            now,
        )?)
    } else {
        None
    };
    // The target's links and inode go first, as by unlink, so that a linked target's
    // sibling records are its own when the source takes over its key.
    let retained = match &target {
        Some(target) => {
            let link = link_to_remove(&edited, target, new_parent)?;
            if let Some(link) = &link {
                edited.catalog_mut().remove(&link.link_key)?;
                edited.catalog_mut().remove(&link.map_key)?;
            }
            edited.deleted.insert(target.inode.id.0);
            let retained = if target_linked {
                update_links(&mut edited, target, link.and_then(|l| l.primary), now)?;
                edited.changes.relinked.insert(target.inode.id.0);
                None
            } else {
                let retained = retire_entry(&mut edited, target, keep_target, now)?;
                if target.inode.kind == FileKind::Dir {
                    touch_private_directory(&mut edited, now)?;
                }
                retained
            };
            // A target that survives by another link gives up the id it hands on, so
            // that one inode holds it; one held open until its last close gave it up
            // when it was retired.
            if inherited.is_some() && target_linked {
                let key = key_header(target.inode.id.0, TYPE_INODE);
                let value = edited
                    .catalog()
                    .get(&key)?
                    .and_then(|r| r.value)
                    .ok_or(Error::Corrupt("replaced inode"))?;
                edited
                    .catalog_mut()
                    .replace(&key, Some(with_document_id(&value, None)?))?;
            }
            retained
        }
        None => None,
    };
    // The index follows the id to its new inode (docs/format/document-ids.md).
    if let Some((_, data)) = &inherited {
        let index = edited.document_ids_mut()?;
        let key = document_key(data)?;
        let value = Some(id.0.to_le_bytes().to_vec());
        if target_linked {
            index.replace(&key, value)?;
        } else {
            index.insert(&key, value)?;
        }
    }
    let catalog = edited.catalog_mut();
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
    if let Some(sibling) = sibling {
        let key = sibling_link_key(id, sibling);
        edited
            .catalog_mut()
            .replace(&key, Some(sibling_link_value(new_parent, new_name)?))?;
    }
    edited.changes.relinked.insert(id.0);
    if target.is_some() {
        session.check_delete_fit(edited.clone(), now)?;
    }
    *tx = edited;
    let kept = retained.is_some();
    if let Some(replaced) = replaced {
        if target_linked {
            update_staged(
                staged,
                decode_inode(replaced, &inode_value(tx, replaced)?, 0)?,
            );
        } else {
            update_removed(staged, replaced, retained);
        }
    }
    update_staged(staged, old_dir);
    if let Some(dir) = new_dir {
        update_staged(staged, dir);
    }
    update_staged(staged, new_inode);
    Ok(Some(Rename {
        inode: id,
        replaced,
        retained: kept,
    }))
}

/// Adds a name `new_name` in `new_parent` for regular file `id`, with the sibling
/// records macOS writes (`docs/format/census/link.md`, `relink.md`): the first extra
/// link gives the existing entry and the new one a sibling id each, the original's
/// first; a later one gives only the new entry one. Each id has a sibling link to its
/// parent and name and a sibling map to the inode.
pub fn link<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut [Created],
    id: InodeId,
    new_parent: InodeId,
    new_name: &[u8],
    now: u64,
) -> Result<Inode, Error> {
    require_current(session, tx)?;
    let rule = tx.name_rule();
    check_name(rule, new_name)?;
    check_delete_ancestry(tx, new_parent)?;
    if id.0 <= PRIV_DIR_INO_NUM {
        return Err(Error::NotPermitted);
    }
    let value = inode_value(tx, id)?;
    let (raw, extras) =
        InodeVal::read_from_prefix(&value).map_err(|_| Error::Corrupt("linked inode"))?;
    let inode = decode_inode(id, &value, 0)?;
    if inode.kind == FileKind::Dir {
        return Err(Error::NotPermitted);
    }
    if inode.kind != FileKind::File || !may_modify(&raw) || inode.nlink == 0 {
        return Err(Error::NotPermitted);
    }
    if find_entry(tx, new_parent, new_name)?.is_some() {
        return Err(Error::Exists);
    }
    let new_key = drec_key(rule, new_parent.0, new_name)?;
    let links = records_of_type(tx, id.0, TYPE_SIBLING_LINK)?;
    let mut edited = tx.clone();
    if links.is_empty() {
        // The only entry is the primary one, which gains a sibling id first.
        let parent = inode.parent;
        let name = inode
            .name
            .clone()
            .ok_or(Error::Corrupt("linked inode name"))?;
        let record = find_entry(&edited, parent, &name)?
            .ok_or(Error::Corrupt("linked inode's primary name has no entry"))?;
        let original = decode_entry(&edited, parent, record)?;
        if original.inode.id != id || inode.nlink != 1 || entry_sibling(&original)?.is_some() {
            return Err(Error::Corrupt("unlinked inode's entry has a sibling id"));
        }
        let sibling = next_id(&mut edited)?;
        let entry = original
            .entry
            .value
            .as_deref()
            .ok_or(Error::Corrupt("directory entry"))?;
        let with_sibling = drec_with_sibling(entry, sibling)?;
        let catalog = edited.catalog_mut();
        catalog.replace(&original.entry.key, Some(with_sibling))?;
        add_sibling(&mut edited, id, sibling, parent, &name)?;
    } else if links.len() as u64 != u64::from(inode.nlink) {
        return Err(Error::Corrupt("sibling records disagree with inode"));
    }
    let sibling = next_id(&mut edited)?;
    let entry = DrecVal {
        file_id: id.0.into(),
        date_added: now.into(),
        flags: DT_REG.into(),
    };
    let entry = drec_with_sibling(entry.as_bytes(), sibling)?;
    edited.catalog_mut().insert(&new_key, Some(entry))?;
    add_sibling(&mut edited, id, sibling, new_parent, new_name)?;
    let dir = update_parent(&mut edited, new_parent, 1, now)?;
    let mut raw = raw;
    raw.nchildren_or_nlink = inode.nlink.checked_add(1).ok_or(Error::Overflow)?.into();
    raw.change_time = now.into();
    let mut value = raw.as_bytes().to_vec();
    value.extend_from_slice(extras);
    let linked = decode_inode(id, &value, 0)?;
    edited
        .catalog_mut()
        .replace(&key_header(id.0, TYPE_INODE), Some(value))?;
    edited.changes.relinked.insert(id.0);
    *tx = edited;
    update_staged(staged, dir);
    update_staged(staged, linked.clone());
    Ok(linked)
}

fn next_id(tx: &mut Txn) -> Result<u64, Error> {
    let counters = tx.volume_counters_mut();
    let id = counters.next_obj_id;
    counters.next_obj_id = id.checked_add(1).ok_or(Error::Overflow)?;
    Ok(id)
}

/// A directory entry's value with a sibling-id field, which macOS flags
/// `XF_DO_NOT_COPY`, in place of any extended fields it had.
fn drec_with_sibling(entry: &[u8], sibling: u64) -> Result<Vec<u8>, Error> {
    let (head, _) =
        DrecVal::read_from_prefix(entry).map_err(|_| Error::Corrupt("directory entry"))?;
    let id = sibling.to_le_bytes();
    let mut fields = Vec::new();
    push_field(&mut fields, DREC_EXT_TYPE_SIBLING_ID, XF_DO_NOT_COPY, &id);
    let mut value = head.as_bytes().to_vec();
    value.extend(encode_fields(fields)?);
    Ok(value)
}

fn sibling_link_key(id: InodeId, sibling: u64) -> Vec<u8> {
    let mut key = key_header(id.0, TYPE_SIBLING_LINK).to_vec();
    key.extend_from_slice(&sibling.to_le_bytes());
    key
}

/// A sibling link's value: the parent, then the name's length with its NUL, the name
/// and the NUL.
fn sibling_link_value(parent: InodeId, name: &[u8]) -> Result<Vec<u8>, Error> {
    let len = u16::try_from(name.len().checked_add(1).ok_or(Error::Overflow)?)
        .map_err(|_| Error::TooLong)?;
    let mut value = parent.0.to_le_bytes().to_vec();
    value.extend_from_slice(&len.to_le_bytes());
    value.extend_from_slice(name);
    value.push(0);
    Ok(value)
}

fn add_sibling(
    tx: &mut Txn,
    id: InodeId,
    sibling: u64,
    parent: InodeId,
    name: &[u8],
) -> Result<(), Error> {
    let link = sibling_link_value(parent, name)?;
    let catalog = tx.catalog_mut();
    catalog.insert(&sibling_link_key(id, sibling), Some(link))?;
    catalog.insert(
        &key_header(sibling, TYPE_SIBLING_MAP),
        Some(id.0.to_le_bytes().to_vec()),
    )?;
    Ok(())
}

/// The sibling id of a directory entry, if it has one.
fn entry_sibling(entry: &Entry) -> Result<Option<u64>, Error> {
    let raw = entry
        .entry
        .value
        .as_deref()
        .ok_or(Error::Corrupt("directory entry"))?;
    let (_, fields) =
        DrecVal::ref_from_prefix(raw).map_err(|_| Error::Corrupt("directory entry"))?;
    inode_fields(fields)?
        .into_iter()
        .find(|(f, _)| f.x_type == DREC_EXT_TYPE_SIBLING_ID)
        .map(|(_, bytes)| {
            bytes
                .try_into()
                .map(u64::from_le_bytes)
                .map_err(|_| Error::Corrupt("sibling id"))
        })
        .transpose()
}

/// An inode's `INO_EXT_TYPE_DOCUMENT_ID` field, header and value, if it has one.
fn document_id(entry: &Entry) -> Result<Option<(XField, Vec<u8>)>, Error> {
    let (_, fields) =
        InodeVal::ref_from_prefix(&entry.value).map_err(|_| Error::Corrupt("inode record"))?;
    Ok(inode_fields(fields)?
        .into_iter()
        .find(|(f, _)| f.x_type == INO_EXT_TYPE_DOCUMENT_ID)
        .map(|(f, data)| (f, data.to_vec())))
}

/// The document-id index key of an `INO_EXT_TYPE_DOCUMENT_ID` field's `data`: the id.
fn document_key(data: &[u8]) -> Result<[u8; 4], Error> {
    data.first_chunk::<4>()
        .copied()
        .ok_or(Error::Corrupt("document id field"))
}

/// Drops document id `id` from the volume's index, as its inode goes or gives it up.
fn unindex(tx: &mut Txn, id: Option<u32>) -> Result<(), Error> {
    match id {
        Some(id) => Ok(tx.document_ids_mut()?.remove(&id.to_le_bytes())?),
        None => Ok(()),
    }
}

/// An inode record `value` with document id `field` and UF_TRACKED, or, for `None`,
/// without either.
fn with_document_id(value: &[u8], field: Option<&(XField, Vec<u8>)>) -> Result<Vec<u8>, Error> {
    let (mut raw, old) =
        InodeVal::read_from_prefix(value).map_err(|_| Error::Corrupt("inode record"))?;
    let mut fields = inode_fields(old)?;
    fields.retain(|(f, _)| f.x_type != INO_EXT_TYPE_DOCUMENT_ID);
    let flags = raw.bsd_flags.get();
    raw.bsd_flags = match field {
        Some((header, data)) => {
            fields.push((*header, data.as_slice()));
            flags | UF_TRACKED
        }
        None => flags & !UF_TRACKED,
    }
    .into();
    let mut out = raw.as_bytes().to_vec();
    out.extend(encode_fields(fields)?);
    Ok(out)
}

/// Removes one name of a regular file, symlink or special file. A file whose removal
/// does not fit one commit comes back `deferred`, waiting in the private directory for
/// the caller to finish it with `reap_unlinked`.
pub fn unlink<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: InodeId,
    name: &[u8],
    now: u64,
) -> Result<Unlink, Error> {
    remove(session, tx, staged, (parent, name), Remove::File, now)
}

/// Unlinks a regular file whose handles still need its inode and data.
pub fn unlink_open<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: InodeId,
    name: &[u8],
    now: u64,
) -> Result<Unlink, Error> {
    remove(session, tx, staged, (parent, name), Remove::OpenFile, now)
}

#[derive(Debug)]
pub struct Unlink {
    pub inode: InodeId,
    /// The file waits in the private directory: for its open handles, or, when
    /// `deferred`, for the caller to remove it with `reap_unlinked`, a commit at a time.
    pub retained: bool,
    /// The removal did not fit one commit, so only the name went (docs/format/large-delete.md).
    pub deferred: bool,
}

/// Removes an eligible empty directory and its records.
pub fn rmdir<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: InodeId,
    name: &[u8],
    now: u64,
) -> Result<InodeId, Error> {
    remove(session, tx, staged, (parent, name), Remove::Directory, now).map(|r| r.inode)
}

enum Remove {
    File,
    OpenFile,
    Directory,
}

fn remove<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    (parent, name): (InodeId, &[u8]),
    removal: Remove,
    now: u64,
) -> Result<Unlink, Error> {
    require_current(session, tx)?;
    check_delete_ancestry(tx, parent)?;
    let record = find_entry(tx, parent, name)?.ok_or(Error::NotFound)?;
    let entry = decode_entry(tx, parent, record)?;
    let id = entry.inode.id;
    if id.0 <= PRIV_DIR_INO_NUM {
        return Err(Error::NotPermitted);
    }
    check_removal(&entry.inode, matches!(removal, Remove::Directory))?;
    let sibling = link_to_remove(tx, &entry, parent)?;
    let linked = entry.inode.kind != FileKind::Dir && entry.inode.nlink > 1;
    let stage = |keep: bool| {
        let mut edited = tx.clone();
        let dir = update_parent(&mut edited, parent, -1, now)?;
        edited.catalog_mut().remove(&entry.entry.key)?;
        if let Some(sibling) = &sibling {
            edited.catalog_mut().remove(&sibling.link_key)?;
            edited.catalog_mut().remove(&sibling.map_key)?;
        }
        let retained = if linked {
            update_links(
                &mut edited,
                &entry,
                sibling.as_ref().and_then(|s| s.primary.clone()),
                now,
            )?;
            None
        } else {
            retire_entry(&mut edited, &entry, keep, now)?
        };
        edited.deleted.insert(id.0);
        Ok::<_, Error>((edited, dir, retained))
    };
    let keep_open = matches!(removal, Remove::OpenFile);
    let (mut edited, dir, mut retained) = stage(keep_open)?;
    let deferred = if keep_open && retained.is_some() {
        // An open descriptor still needs the entire stream. Rehearse cleanup on a
        // copy before the public entry goes.
        let mut cleanup = edited.clone();
        reap_unlinked(session, &mut cleanup, &mut Vec::new(), id, now)?;
        session.check_delete_fit(edited.clone(), now)?;
        false
    } else {
        match session.check_delete_fit(edited.clone(), now) {
            Ok(()) => false,
            Err(Error::DeleteTooLarge)
                if tx.is_empty() && !linked && entry.inode.kind == FileKind::File =>
            {
                (edited, _, retained) = stage(true)?;
                // Admit the orphan and its first batch together. If even one extent
                // cannot fit, the original transaction and public name remain intact.
                if reap_unlinked(session, &mut edited, &mut Vec::new(), id, now)? {
                    retained = None;
                    false
                } else {
                    true
                }
            }
            Err(err) => return Err(err),
        }
    };
    *tx = edited;
    let result = Unlink {
        inode: id,
        retained: retained.is_some(),
        deferred,
    };
    update_removed(staged, id, retained);
    update_staged(staged, dir);
    Ok(result)
}

/// Removes what is left of a file waiting in the private directory: all of it when that
/// fits one commit, and `true`; otherwise the last extents of its data, as many as fit
/// (at most `TRIM_MAX`), and `false`, for the caller to commit and call again. Each
/// intermediate state is one macOS writes and finishes (docs/format/large-delete.md).
/// The data a batch frees leaves the main queue two commits later (#168), so the
/// queue stays bounded however many batches there are.
pub fn reap_unlinked<D: WritableDevice + 'static>(
    session: &Session<D>,
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    id: InodeId,
    now: u64,
) -> Result<bool, Error> {
    require_current(session, tx)?;
    let mut edited = tx.clone();
    reap(&mut edited, id, now)?;
    match session.check_delete_fit(edited.clone(), now) {
        Ok(()) => {
            *tx = edited;
            staged.retain(|entry| entry.inode.id != id);
            return Ok(true);
        }
        Err(Error::DeleteTooLarge) if session.releases_main_queue() => {}
        Err(err) => return Err(err),
    }
    let room = tx.headroom()?;
    // Two batches can be queued together before the first can be released. Budget
    // two one-block entries for a run that also stores its length.
    let budget = room
        .queue_room
        .unwrap_or_default()
        .saturating_sub(room.retired)
        / 4;
    let mut batch = usize::try_from(budget)
        .unwrap_or(TRIM_MAX)
        .clamp(1, TRIM_MAX);
    loop {
        let mut edited = tx.clone();
        if !super::delete_data::trim_tail(&mut edited, id, batch)? {
            return Err(Error::DeleteTooLarge);
        }
        match session.check_delete_fit(edited.clone(), now) {
            Ok(()) => {
                *tx = edited;
                return Ok(false);
            }
            Err(Error::DeleteTooLarge) if batch > 1 => batch /= 2,
            Err(err) => return Err(err),
        }
    }
}

/// The most file extents one batch of a large delete removes, as macOS's largest.
const TRIM_MAX: usize = 5000;

fn reap(tx: &mut Txn, id: InodeId, now: u64) -> Result<(), Error> {
    let name = unlinked_name(id);
    let key = drec_key(tx.name_rule(), PRIVATE.0, name.as_bytes())?;
    let record = tx.catalog().get(&key)?.ok_or(Error::NotFound)?;
    let entry = decode_entry(tx, PRIVATE, record)?;
    if entry.inode.id != id || entry.inode.kind != FileKind::File || entry.inode.nlink != 0 {
        return Err(Error::NotPermitted);
    }
    update_parent(tx, PRIVATE, -1, now)?;
    tx.catalog_mut().remove(&key)?;
    tx.deleted.insert(id.0);
    delete_inode(tx, &entry)
}

fn check_delete_ancestry(tx: &Txn, mut parent: InodeId) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    loop {
        if parent == PRIVATE || !seen.insert(parent) {
            return Err(Error::NotPermitted);
        }
        let value = inode_value(tx, parent)?;
        let (raw, fields) =
            InodeVal::ref_from_prefix(&value).map_err(|_| Error::Corrupt("ancestor inode"))?;
        if (raw.mode.get() & S_IFMT) >> 12 != DT_DIR {
            return Err(Error::NotDirectory);
        }
        check_stats(tx, parent, raw, fields)?;
        if parent.0 == ROOT_DIR_INO_NUM {
            return Ok(());
        }
        parent = InodeId(raw.parent_id.get());
    }
}

fn check_stats(tx: &Txn, id: InodeId, raw: &InodeVal, fields: &[u8]) -> Result<(), Error> {
    if !may_create_in(raw)
        || inode_fields(fields)?
            .iter()
            .any(|(f, _)| f.x_type == INO_EXT_TYPE_DIR_STATS_KEY)
        || tx
            .catalog()
            .get(&key_header(id.0, TYPE_DIR_STATS))?
            .is_some()
    {
        return Err(Error::NotPermitted);
    }
    Ok(())
}

struct Entry {
    entry: Record,
    value: Vec<u8>,
    inode: Inode,
    name: Vec<u8>,
}

fn decode_entry(tx: &Txn, parent: InodeId, entry: Record) -> Result<Entry, Error> {
    let key = DrecKey::parse(&entry.key, tx.name_rule(), 0)?
        .filter(|k| k.dir == parent.0)
        .ok_or(Error::Corrupt("directory entry key"))?;
    let name = key.name.to_vec();
    let decoded = decode_drec(
        &name,
        entry
            .value
            .as_deref()
            .ok_or(Error::Corrupt("directory entry"))?,
        0,
    )?;
    let value = inode_value(tx, decoded.id)?;
    let (raw, fields) =
        InodeVal::ref_from_prefix(&value).map_err(|_| Error::Corrupt("inode record"))?;
    let inode = decode_inode(decoded.id, &value, 0)?;
    if decoded.kind != inode.kind || !may_modify(raw) {
        return Err(Error::NotPermitted);
    }
    if inode.kind == FileKind::Dir {
        check_stats(tx, inode.id, raw, fields)?;
    }
    Ok(Entry {
        entry,
        value,
        inode,
        name,
    })
}

struct Sibling {
    link_key: Vec<u8>,
    map_key: [u8; 8],
    primary: Option<(InodeId, Vec<u8>)>,
}

fn link_to_remove(tx: &Txn, entry: &Entry, parent: InodeId) -> Result<Option<Sibling>, Error> {
    let inode = &entry.inode;
    let is_primary = inode.parent == parent && inode.name.as_deref() == Some(entry.name.as_slice());
    let raw = entry
        .entry
        .value
        .as_deref()
        .ok_or(Error::Corrupt("directory entry"))?;
    let (_, fields) =
        DrecVal::ref_from_prefix(raw).map_err(|_| Error::Corrupt("directory entry"))?;
    let sibling = inode_fields(fields)?
        .into_iter()
        .find(|(f, _)| f.x_type == DREC_EXT_TYPE_SIBLING_ID);
    let Some((_, bytes)) = sibling else {
        if !is_primary || (inode.kind != FileKind::Dir && inode.nlink != 1) {
            return Err(Error::Corrupt(
                "directory entry has no matching inode primary name",
            ));
        }
        return Ok(None);
    };
    if inode.kind == FileKind::Dir || inode.nlink == 0 {
        return Err(Error::NotPermitted);
    }
    let sibling_id =
        u64::from_le_bytes(bytes.try_into().map_err(|_| Error::Corrupt("sibling id"))?);
    let mut link_key = key_header(inode.id.0, TYPE_SIBLING_LINK).to_vec();
    link_key.extend_from_slice(&sibling_id.to_le_bytes());
    let map_key = key_header(sibling_id, TYPE_SIBLING_MAP);
    let links = records_of_type(tx, inode.id.0, TYPE_SIBLING_LINK)?;
    if links.len() as u64 != u64::from(inode.nlink)
        || links
            .first()
            .is_some_and(|first| (first.key == link_key) != is_primary)
        || tx.catalog().get(&map_key)?.and_then(|r| r.value).as_deref()
            != Some(inode.id.0.to_le_bytes().as_slice())
    {
        return Err(Error::Corrupt("sibling records disagree with inode"));
    }
    let link = links
        .iter()
        .find(|r| r.key == link_key)
        .ok_or(Error::Corrupt("missing sibling link"))?;
    let (link_parent, link_name) = sibling_name(link)?;
    if link_parent != parent || link_name != entry.name {
        return Err(Error::Corrupt(
            "sibling link disagrees with directory entry",
        ));
    }
    let primary = if is_primary {
        links
            .get(1)
            .map(sibling_name)
            .transpose()?
            .map(|(parent, name)| (parent, name.to_vec()))
    } else {
        None
    };
    Ok(Some(Sibling {
        link_key,
        map_key,
        primary,
    }))
}

fn sibling_name(record: &Record) -> Result<(InodeId, &[u8]), Error> {
    let bad = Error::Corrupt("sibling link value");
    let value = record
        .value
        .as_deref()
        .ok_or(Error::Corrupt("missing sibling link value"))?;
    let (parent, rest) = value
        .split_first_chunk::<8>()
        .ok_or(Error::Corrupt("sibling parent"))?;
    let (len, name) = rest
        .split_first_chunk::<2>()
        .ok_or(Error::Corrupt("sibling name length"))?;
    let name = name
        .strip_suffix(&[0])
        .filter(|n| n.len().checked_add(1) == Some(usize::from(u16::from_le_bytes(*len))))
        .ok_or(bad)?;
    Ok((InodeId(u64::from_le_bytes(*parent)), name))
}

fn update_links(
    tx: &mut Txn,
    entry: &Entry,
    primary: Option<(InodeId, Vec<u8>)>,
    now: u64,
) -> Result<(), Error> {
    let (mut raw, extras) =
        InodeVal::read_from_prefix(&entry.value).map_err(|_| Error::Corrupt("linked inode"))?;
    raw.nchildren_or_nlink = entry
        .inode
        .nlink
        .checked_sub(1)
        .ok_or(Error::Overflow)?
        .into();
    raw.change_time = now.into();
    let mut value = Vec::new();
    if let Some((parent, mut name)) = primary {
        raw.parent_id = parent.0.into();
        value.extend_from_slice(raw.as_bytes());
        let mut fields = inode_fields(extras)?;
        name.push(0);
        let Some((field, data)) = fields
            .iter_mut()
            .find(|(f, _)| f.x_type == INO_EXT_TYPE_NAME)
        else {
            return Err(Error::Corrupt("linked inode name"));
        };
        field.x_size = u16::try_from(name.len())
            .map_err(|_| Error::Overflow)?
            .into();
        *data = &name;
        value.extend(encode_fields(fields)?);
    } else {
        value.extend_from_slice(raw.as_bytes());
        value.extend_from_slice(extras);
    }
    tx.catalog_mut()
        .replace(&key_header(entry.inode.id.0, TYPE_INODE), Some(value))?;
    Ok(())
}

/// Whether an entry of `inode`'s kind may go by `rmdir` (`directory`) or `unlink`. The
/// special kinds are those whose unlink the census covers (`docs/format/census/`).
fn check_removal(inode: &Inode, directory: bool) -> Result<(), Error> {
    match (directory, inode.kind) {
        (true, FileKind::Dir) if inode.nlink != 2 => Err(Error::NotEmpty),
        (true, FileKind::Dir) => Ok(()),
        (true, _) => Err(Error::NotDirectory),
        (false, FileKind::Dir) => Err(Error::NotFile),
        (
            false,
            FileKind::File
            | FileKind::Symlink
            | FileKind::Fifo
            | FileKind::Socket
            | FileKind::CharDev
            | FileKind::BlockDev,
        ) => Ok(()),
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

/// Updates the private directory's times and advances its generation twice, as in the
/// directory replacement and streamed attribute censuses.
pub(super) fn touch_private_directory(tx: &mut Txn, now: u64) -> Result<(), Error> {
    let mut value = inode_value(tx, PRIVATE).map_err(|err| match err {
        Error::NotFound => Error::Corrupt("private directory"),
        err => err,
    })?;
    let (raw, _) =
        InodeVal::mut_from_prefix(&mut value).map_err(|_| Error::Corrupt("private directory"))?;
    raw.mod_time = now.into();
    raw.change_time = now.into();
    raw.write_generation_counter = raw
        .write_generation_counter
        .get()
        .checked_add(2)
        .ok_or(Error::Overflow)?
        .into();
    tx.catalog_mut()
        .replace(&key_header(PRIVATE.0, TYPE_INODE), Some(value))?;
    Ok(())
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
        if inode.nlink != 0 {
            entry.parent = inode.parent;
            if let Some(name) = &inode.name {
                entry.name.clone_from(name);
            }
        }
        entry.inode = inode;
    }
}

fn update_removed(staged: &mut Vec<Created>, id: InodeId, retained: Option<Inode>) {
    if let Some(inode) = retained {
        if let Some(entry) = staged.iter_mut().find(|entry| entry.inode.id == id) {
            entry.parent = PRIVATE;
            entry.name = unlinked_name(id).into_bytes();
            entry.inode = inode;
        }
    } else {
        staged.retain(|entry| entry.inode.id != id);
    }
}

fn retire_entry(
    tx: &mut Txn,
    entry: &Entry,
    keep_open: bool,
    now: u64,
) -> Result<Option<Inode>, Error> {
    if !keep_open {
        delete_inode(tx, entry)?;
        return Ok(None);
    }
    if entry.inode.kind != FileKind::File {
        return Err(Error::NotFile);
    }
    let id = entry.inode.id;
    // A tracked file gives up its id in the same checkpoint that adds its private name
    // (docs/format/census/docid-unlink-open.md).
    let mut value = match entry.inode.document_id {
        Some(_) => with_document_id(&entry.value, None)?,
        None => entry.value.clone(),
    };
    unindex(tx, entry.inode.document_id)?;
    let (raw, _) =
        InodeVal::mut_from_prefix(&mut value).map_err(|_| Error::Corrupt("unlinked inode"))?;
    raw.nchildren_or_nlink = 0.into();
    raw.change_time = now.into();
    let inode = decode_inode(id, &value, 0)?;
    let name = unlinked_name(id);
    let key = drec_key(tx.name_rule(), PRIVATE.0, name.as_bytes())?;
    let drec = DrecVal {
        file_id: id.0.into(),
        date_added: now.into(),
        flags: DT_REG.into(),
    };
    let count = &mut tx.volume_counters_mut().files;
    *count = count.checked_sub(1).ok_or(Error::Overflow)?;
    update_parent(tx, PRIVATE, 1, now)?;
    tx.catalog_mut()
        .insert(&key, Some(drec.as_bytes().to_vec()))?;
    tx.catalog_mut()
        .replace(&key_header(id.0, TYPE_INODE), Some(value))?;
    Ok(Some(inode))
}

fn delete_inode(tx: &mut Txn, entry: &Entry) -> Result<(), Error> {
    let inode = &entry.inode;
    let mut unexpected = false;
    tx.catalog().scan(&key_header(inode.id.0, 0), |record| {
        let Some((id, kind, _)) = split_key(&record.key) else {
            unexpected = true;
            return false;
        };
        if id != inode.id.0 {
            return false;
        }
        unexpected = !matches!(
            kind,
            TYPE_INODE | TYPE_XATTR | TYPE_DSTREAM_ID | TYPE_FILE_EXTENT
        );
        !unexpected
    })?;
    if unexpected {
        return Err(Error::NotPermitted);
    }
    let (_, fields) =
        InodeVal::ref_from_prefix(&entry.value).map_err(|_| Error::Corrupt("deleted inode"))?;
    let has_stream = inode_fields(fields)?
        .into_iter()
        .any(|(f, _)| f.x_type == INO_EXT_TYPE_DSTREAM);
    let attrs = records_of_type(tx, inode.id.0, TYPE_XATTR)?;
    if inode.kind != FileKind::File || inode.nlink != 0 {
        let counters = tx.volume_counters_mut();
        let count = match inode.kind {
            FileKind::File => &mut counters.files,
            FileKind::Dir => &mut counters.directories,
            FileKind::Symlink => &mut counters.symlinks,
            FileKind::Fifo | FileKind::Socket | FileKind::CharDev | FileKind::BlockDev => {
                &mut counters.other_objects
            }
        };
        *count = count.checked_sub(1).ok_or(Error::Overflow)?;
    }
    tx.catalog_mut()
        .remove(&key_header(inode.id.0, TYPE_INODE))?;
    unindex(tx, inode.document_id)?;
    for attr in &attrs {
        tx.catalog_mut().remove(&attr.key)?;
    }
    // Attributes set earlier in the transaction go with the inode.
    tx.changes.attributes.retain(|a| a.inode != inode.id);
    remove_inode_data(tx, inode, has_stream, &attrs)
}
