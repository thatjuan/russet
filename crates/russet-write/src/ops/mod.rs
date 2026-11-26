//! The catalog operations: `create`, `mkdir` and `symlink` (step A), `mknod` of FIFOs,
//! sockets and device nodes, write-through data
//! and its overwrite (step D), `unlink` and `rmdir` (step C), and `rename`, `link`,
//! `setattr` and attributes on any eligible object (step D). Each writes what macOS
//! writes for the same call, as `docs/format/census/` records it. New objects use
//! owner and group 99 by default.
//!
//! A caller begins a transaction with `commit::Session::begin` and keeps a `Vec<Created>`
//! beside it. Each operation stages its records on the transaction and pushes what the
//! reader should then find, updating a staged parent as it gains children. The caller
//! prepares the transaction with `Session::prepare`, hands the list to
//! `Session::commit`, which checks each entry before publishing, and after a successful
//! commit adds it to the mount's [`SessionCreated`].

use std::collections::BTreeSet;

use russet_core::catalog::{DrecKey, key_header, split_key};
use russet_core::check::Created;
use russet_core::names::{NameRule, hash};
use russet_core::ondisk::catalog::{
    DT_BLK, DT_CHR, DT_DIR, DT_FIFO, DT_LNK, DT_REG, DT_SOCK, DrecVal, Dstream,
    FILE_EXTENT_LEN_MASK, INO_EXT_TYPE_DSTREAM, INO_EXT_TYPE_NAME, INO_EXT_TYPE_RDEV,
    INO_EXT_TYPE_SPARSE_BYTES, INODE_NO_RSRC_FORK, InodeVal, S_IFMT, S_ISGID, SYMLINK_EA_NAME,
    TYPE_DIR_REC, TYPE_INODE, TYPE_XATTR, XATTR_DATA_EMBEDDED, XField, XattrVal, XfBlob,
};
use russet_core::{FileKind, Inode, InodeId, WritableDevice};
use zerocopy::{FromBytes, IntoBytes};

use crate::eligibility::{may_create_in, may_modify, name_ok};
use crate::txn::Txn;

mod attr;
mod decompress;
pub use decompress::compressed_size;
mod delete_data;
mod names;
pub use names::{
    Rename, RenameOptions, Unlink, link, lookup_entry, reap_unlinked, rename, rmdir, unlink,
    unlink_open,
};
mod xattr;
pub use attr::{AttrChange, setattr};
pub use xattr::{XattrChange, change_xattr, xattr, xattr_names};
pub(crate) mod file;
pub use file::{StagedData, read_staged, staged_data, truncate, write};

/// The default owner and group of a new inode: what macOS stores on a volume whose
/// ownership is ignored, and shows as the user looking at it.
pub const OWNER: u32 = 99;
/// The longest name, in bytes of UTF-8.
pub const NAME_MAX: usize = 255;
/// The largest embedded attribute value.
const XATTR_MAX_EMBEDDED: usize = 3804;
/// `XATTR_FILE_SYSTEM_OWNED`: the file system maintains the attribute.
const XATTR_FILE_SYSTEM_OWNED: u16 = 0x0004;
/// `XF_DO_NOT_COPY` on an extended field, set on every inode's name.
const XF_DO_NOT_COPY: u8 = 0x02;
/// The flags macOS gives a device node's `INO_EXT_TYPE_RDEV` field: `XF_SYSTEM_FIELD` and
/// `XF_DO_NOT_COPY` (docs/format/census/mknod-chardev.md).
const XF_RDEV: u8 = 0x22;
/// The permission bits a mode may carry besides its type.
const PERMISSIONS: u16 = 0o7777;
/// A symlink's mode on macOS, whatever the caller's umask.
const SYMLINK_MODE: u16 = 0o120_755;

/// Why an operation was refused, with the errno the FUSE server answers.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the name exists in the directory")]
    Exists,
    #[error("the name holds a character whose folding russet cannot reproduce exactly")]
    Unrepresentable,
    #[error("the name or symlink target is too long")]
    TooLong,
    #[error("the name is empty, `.` or `..`, or holds '/' or NUL, or the target holds NUL")]
    Invalid,
    #[error("the removal cannot fit in one checkpoint")]
    DeleteTooLarge,
    #[error("the object may not be changed by this version")]
    NotPermitted,
    #[error("the parent is not a directory")]
    NotDirectory,
    #[error("the object does not exist")]
    NotFound,
    #[error("the directory is not empty")]
    NotEmpty,
    #[error("the attribute does not exist")]
    NoAttribute,
    #[error("the attribute value cannot fit inline")]
    AttributeTooLarge,
    #[error(transparent)]
    Tree(#[from] crate::btree::Error),
    #[error("corrupt catalog: {0}")]
    Corrupt(&'static str),
    #[error("identifier or counter overflow")]
    Overflow,
    #[error("data may only be written to a regular file")]
    NotFile,
    #[error("write range is too large")]
    FileTooLarge,
    #[error("this file data layout is not supported for writes")]
    UnsupportedFileData,
    #[error("russet has not verified how macOS records {0}")]
    Unverified(&'static str),
    #[error(transparent)]
    Allocation(#[from] crate::alloc::Error),
    #[error(transparent)]
    Commit(#[from] crate::commit::Error),
    #[error(transparent)]
    Read(#[from] russet_core::Error),
    #[error(transparent)]
    Transaction(#[from] crate::txn::Error),
}

impl Error {
    /// The errno for the FUSE reply.
    pub fn errno(&self) -> i32 {
        match self {
            Error::Exists => libc::EEXIST,
            Error::Unrepresentable => libc::EILSEQ,
            Error::TooLong => libc::ENAMETOOLONG,
            Error::Invalid => libc::EINVAL,
            Error::NotPermitted => libc::EPERM,
            Error::NotDirectory => libc::ENOTDIR,
            Error::NotFound => libc::ENOENT,
            Error::NotEmpty => libc::ENOTEMPTY,
            Error::NoAttribute => libc::ENODATA,
            Error::AttributeTooLarge => libc::E2BIG,
            Error::DeleteTooLarge => libc::ENOSPC,
            Error::NotFile => libc::EISDIR,
            Error::FileTooLarge => libc::EFBIG,
            Error::UnsupportedFileData | Error::Unverified(_) => libc::EOPNOTSUPP,
            Error::Allocation(
                crate::alloc::Error::NoSpace { .. }
                | crate::alloc::Error::FreeSpaceFloor { .. }
                | crate::alloc::Error::MainQueueLimit { .. },
            ) => libc::ENOSPC,
            Error::Commit(crate::commit::Error::ReadOnly) => libc::EROFS,
            _ => libc::EIO,
        }
    }
}

fn require_current<D: WritableDevice + 'static>(
    session: &crate::commit::Session<D>,
    tx: &Txn,
) -> Result<(), Error> {
    if session.is_read_only() {
        return Err(crate::commit::Error::ReadOnly.into());
    }
    if tx.xid() != session.committed().superblock().next_xid.get() {
        return Err(crate::commit::Error::Invalid("stale catalog transaction").into());
    }
    Ok(())
}

/// The inodes a mount has created, by identifier. The operations of #69 change only
/// these. It starts empty at every mount: after a remount everything is pre-existing.
#[derive(Debug, Default)]
pub struct SessionCreated(BTreeSet<u64>);

impl SessionCreated {
    /// Records the creations of a commit that has returned successfully.
    pub fn extend(&mut self, created: &[Created]) {
        self.0.extend(created.iter().map(|c| c.inode.id.0));
    }

    pub fn contains(&self, id: InodeId) -> bool {
        self.0.contains(&id.0)
    }

    pub(crate) fn ids(&self) -> &BTreeSet<u64> {
        &self.0
    }
}

/// The parent of a new inode and the creator's ids when the mount stores ownership.
#[derive(Clone, Copy)]
pub struct CreateIn {
    pub directory: InodeId,
    /// The creator's `(uid, gid)` for `--owner=disk`. `None` stores 99:99.
    pub owner: Option<(u32, u32)>,
}

impl From<InodeId> for CreateIn {
    fn from(directory: InodeId) -> Self {
        Self {
            directory,
            owner: None,
        }
    }
}

/// Stages a new empty regular file `name` in `parent`, with permission bits `mode`.
/// An empty file has no data stream until its first data.
pub fn create(
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: impl Into<CreateIn>,
    name: &[u8],
    mode: u16,
    now: u64,
) -> Result<InodeId, Error> {
    let mode = (mode & PERMISSIONS) | (DT_REG << 12);
    stage(tx, staged, parent.into(), name, mode, Special::None, now)
}

/// What `mknod` makes. A device's number is in macOS's encoding, major << 24 | minor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecialNode {
    Fifo,
    Socket,
    CharDev(u32),
    BlockDev(u32),
}

/// Stages a new FIFO, socket, or character or block device node `name` in `parent`, with
/// permission bits `mode`.
/// macOS 27 and 26 give each no data stream, `default_protection_class` 4 and, for a
/// device, an `INO_EXT_TYPE_RDEV` field after the name, and count it in
/// `num_other_fsobjects` (docs/format/census/mkfifo.md, mknod-chardev.md,
/// mknod-blockdev.md, socket.md), on an encrypted volume too, whose catalog nodes the
/// transaction encrypts (enc-mkfifo.md and the other enc-* censuses).
pub fn mknod(
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: impl Into<CreateIn>,
    name: &[u8],
    node: SpecialNode,
    mode: u16,
    now: u64,
) -> Result<InodeId, Error> {
    let (dt, special) = match node {
        SpecialNode::Fifo => (DT_FIFO, Special::Node),
        SpecialNode::Socket => (DT_SOCK, Special::Node),
        SpecialNode::CharDev(rdev) => (DT_CHR, Special::Device(rdev)),
        SpecialNode::BlockDev(rdev) => (DT_BLK, Special::Device(rdev)),
    };
    let mode = (mode & PERMISSIONS) | (dt << 12);
    stage(tx, staged, parent.into(), name, mode, special, now)
}

/// What sets a new inode apart from a file or directory, beyond its mode.
#[derive(Clone, Copy)]
enum Special<'a> {
    None,
    /// A symlink, and its target.
    Link(&'a [u8]),
    /// A FIFO or socket.
    Node,
    /// A device node, and its number in macOS's encoding.
    Device(u32),
}

/// Stages a new empty directory `name` in `parent`, with permission bits `mode`.
pub fn mkdir(
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: impl Into<CreateIn>,
    name: &[u8],
    mode: u16,
    now: u64,
) -> Result<InodeId, Error> {
    let mode = (mode & PERMISSIONS) | (DT_DIR << 12);
    stage(tx, staged, parent.into(), name, mode, Special::None, now)
}

/// Stages a new symlink `name` in `parent` pointing at `target`, stored with a NUL in
/// the embedded `com.apple.fs.symlink` attribute. macOS returns stream metadata for
/// a streamed target (docs/format/census/symlink.md).
pub fn symlink(
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    parent: impl Into<CreateIn>,
    name: &[u8],
    target: &[u8],
    now: u64,
) -> Result<InodeId, Error> {
    if target.is_empty() {
        return Err(Error::NotFound);
    }
    if target.contains(&0) {
        return Err(Error::Invalid);
    }
    // The target and its terminating NUL must fit in the embedded value.
    if target.len() >= XATTR_MAX_EMBEDDED {
        return Err(Error::TooLong);
    }
    stage(
        tx,
        staged,
        parent.into(),
        name,
        SYMLINK_MODE,
        Special::Link(target),
        now,
    )
}

fn stage(
    tx: &mut Txn,
    staged: &mut Vec<Created>,
    location: CreateIn,
    name: &[u8],
    mode: u16,
    special: Special<'_>,
    now: u64,
) -> Result<InodeId, Error> {
    let parent = location.directory;
    let target = match special {
        Special::Link(target) => Some(target),
        _ => None,
    };
    let rdev = match special {
        Special::Device(rdev) => Some(rdev),
        _ => None,
    };
    let rule = tx.name_rule();
    check_name(rule, name)?;
    let parent_key = key_header(parent.0, TYPE_INODE);
    let mut parent_value = tx
        .catalog()
        .get(&parent_key)?
        .and_then(|r| r.value)
        .ok_or(Error::NotFound)?;
    let (dir, _) = InodeVal::mut_from_prefix(&mut parent_value)
        .map_err(|_| Error::Corrupt("parent inode record"))?;
    if (dir.mode.get() & S_IFMT) >> 12 != DT_DIR {
        return Err(Error::NotDirectory);
    }
    if !may_create_in(dir) || !may_modify(dir) {
        return Err(Error::NotPermitted);
    }
    let entry_key = drec_key(rule, parent.0, name)?;
    if find_entry(tx, parent, name)?.is_some() {
        return Err(Error::Exists);
    }

    let dt = (mode & S_IFMT) >> 12;
    let setgid = dir.mode.get() & S_ISGID != 0;
    let mode = if setgid && dt == DT_DIR {
        mode | S_ISGID
    } else {
        mode
    };
    let (uid, gid) = location.owner.map_or((OWNER, OWNER), |(uid, gid)| {
        (uid, if setgid { dir.group.get() } else { gid })
    });
    let counters = tx.volume_counters_mut();
    let id = counters.next_obj_id;
    counters.next_obj_id = id.checked_add(1).ok_or(Error::Overflow)?;
    let count = match dt {
        DT_DIR => &mut counters.directories,
        DT_LNK => &mut counters.symlinks,
        DT_REG => &mut counters.files,
        _ => &mut counters.other_objects,
    };
    *count = count.checked_add(1).ok_or(Error::Overflow)?;

    // A directory's count is of its entries; anything else counts its one link.
    let links = u32::from(dt != DT_DIR);
    let inode = InodeVal {
        parent_id: parent.0.into(),
        private_id: id.into(),
        create_time: now.into(),
        mod_time: now.into(),
        change_time: now.into(),
        access_time: now.into(),
        internal_flags: INODE_NO_RSRC_FORK.into(),
        nchildren_or_nlink: links.into(),
        // macOS gives a regular file class 3 on a volume created encrypted, and a FIFO,
        // socket or device node class 4.
        default_protection_class: match special {
            Special::Node | Special::Device(_) => 4,
            _ if dt == DT_REG && tx.encrypted() => 3,
            _ => 0,
        }
        .into(),
        write_generation_counter: 1.into(),
        bsd_flags: 0.into(),
        owner: uid.into(),
        group: gid.into(),
        mode: mode.into(),
        pad1: 0.into(),
        uncompressed_size: 0.into(),
    };
    let mut value = inode.as_bytes().to_vec();
    match rdev {
        None => value.extend(name_field(name)?),
        Some(rdev) => {
            let mut named = name.to_vec();
            named.push(0);
            let number = rdev.to_le_bytes();
            let mut fields = Vec::new();
            push_field(&mut fields, INO_EXT_TYPE_NAME, XF_DO_NOT_COPY, &named);
            push_field(&mut fields, INO_EXT_TYPE_RDEV, XF_RDEV, &number);
            value.extend(encode_fields(fields)?);
        }
    }
    let catalog = tx.catalog_mut();
    catalog.insert(&key_header(id, TYPE_INODE), Some(value))?;
    let entry = DrecVal {
        file_id: id.into(),
        date_added: now.into(),
        flags: dt.into(),
    };
    catalog.insert(&entry_key, Some(entry.as_bytes().to_vec()))?;
    if let Some(target) = target {
        let (key, value) = symlink_record(id, target)?;
        catalog.insert(&key, Some(value))?;
    }

    let (dir, _) = InodeVal::mut_from_prefix(&mut parent_value)
        .map_err(|_| Error::Corrupt("parent inode record"))?;
    let children = dir.nchildren_or_nlink.get().checked_add(1);
    let generation = dir.write_generation_counter.get().checked_add(1);
    dir.nchildren_or_nlink = children.ok_or(Error::Overflow)?.into();
    dir.write_generation_counter = generation.ok_or(Error::Overflow)?.into();
    dir.mod_time = now.into();
    dir.change_time = now.into();
    catalog.replace(&parent_key, Some(parent_value))?;

    let time = i64::try_from(now).map_err(|_| Error::Overflow)?;
    let kind = match dt {
        DT_DIR => FileKind::Dir,
        DT_LNK => FileKind::Symlink,
        DT_FIFO => FileKind::Fifo,
        DT_SOCK => FileKind::Socket,
        DT_CHR => FileKind::CharDev,
        DT_BLK => FileKind::BlockDev,
        _ => FileKind::File,
    };
    // A parent created in this transaction is read back with its new child.
    if let Some(dir) = staged.iter_mut().find(|c| c.inode.id == parent) {
        dir.inode.nlink = dir.inode.nlink.checked_add(1).ok_or(Error::Overflow)?;
        dir.inode.mtime_ns = time;
        dir.inode.ctime_ns = time;
    }
    staged.push(Created {
        parent,
        name: name.to_vec(),
        inode: Inode {
            id: InodeId(id),
            parent,
            kind,
            mode,
            uid,
            gid,
            nlink: if kind == FileKind::Dir { 2 } else { 1 },
            size: 0,
            allocated: 0,
            atime_ns: time,
            mtime_ns: time,
            ctime_ns: time,
            crtime_ns: time,
            bsd_flags: 0,
            rdev,
            document_id: None,
            sparse_bytes: 0,
            private_id: id,
            name: Some(name.to_vec()),
            compression: None,
        },
        symlink: target.map(<[u8]>::to_vec),
    });
    Ok(InodeId(id))
}

/// The refusals a name meets before the directory is looked at.
fn check_name(rule: NameRule, name: &[u8]) -> Result<(), Error> {
    if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') || name.contains(&0)
    {
        return Err(Error::Invalid);
    }
    if name.len() > NAME_MAX {
        return Err(Error::TooLong);
    }
    if !name_ok(rule, name) {
        return Err(Error::Unrepresentable);
    }
    Ok(())
}

/// The directory-entry key of `name` in `dir`: on a hashed volume the length (with the
/// NUL) and the hash of the name's canonical form, otherwise the length alone.
fn drec_key(rule: NameRule, dir: u64, name: &[u8]) -> Result<Vec<u8>, Error> {
    let len = name.len().checked_add(1).ok_or(Error::Overflow)?;
    let mut key = key_header(dir, TYPE_DIR_REC).to_vec();
    if rule.hashed() {
        let canonical = rule.canonical(name).ok_or(Error::Unrepresentable)?;
        let word = (hash(&canonical) << 10) | u32::try_from(len).map_err(|_| Error::TooLong)?;
        key.extend_from_slice(&word.to_le_bytes());
    } else {
        let len = u16::try_from(len).map_err(|_| Error::TooLong)?;
        key.extend_from_slice(&len.to_le_bytes());
    }
    key.extend_from_slice(name);
    key.push(0);
    Ok(key)
}

/// Finds the actual on-disk key for a name, including case and normalization aliases.
fn find_entry(tx: &Txn, dir: InodeId, name: &[u8]) -> Result<Option<crate::btree::Record>, Error> {
    let rule = tx.name_rule();
    if !rule.hashed() {
        return Ok(tx.catalog().get(&drec_key(rule, dir.0, name)?)?);
    }
    let Some(canonical) = rule.canonical(name) else {
        return Ok(None);
    };
    let hash_bits = hash(&canonical);
    let mut from = key_header(dir.0, TYPE_DIR_REC).to_vec();
    from.extend_from_slice(&(hash_bits << 10).to_le_bytes());
    let mut found = None;
    let mut bad = false;
    tx.catalog().scan(&from, |record| {
        if !matches!(split_key(&record.key), Some((id, TYPE_DIR_REC, _)) if id == dir.0) {
            return false;
        }
        match DrecKey::parse(&record.key, rule, 0) {
            Ok(Some(entry)) if entry.field >> 10 == hash_bits => {
                if rule.canonical(entry.name).as_ref() == Some(&canonical) {
                    found = Some(record.clone());
                }
                found.is_none()
            }
            Ok(Some(_)) => false,
            _ => {
                bad = true;
                false
            }
        }
    })?;
    if bad {
        return Err(Error::Corrupt("directory-entry key"));
    }
    Ok(found)
}

/// The name extended field every inode carries: one field, `INO_EXT_TYPE_NAME` with
/// `XF_DO_NOT_COPY`, holding the name and a NUL, padded to eight bytes.
fn name_field(name: &[u8]) -> Result<Vec<u8>, Error> {
    let len = name.len().checked_add(1).ok_or(Error::Overflow)?;
    let padded = len.checked_next_multiple_of(8).ok_or(Error::Overflow)?;
    let len16 = u16::try_from(len).map_err(|_| Error::TooLong)?;
    let padded16 = u16::try_from(padded).map_err(|_| Error::TooLong)?;
    let mut field = Vec::with_capacity(padded.saturating_add(8));
    field.extend_from_slice(&1u16.to_le_bytes());
    field.extend_from_slice(&padded16.to_le_bytes());
    field.extend_from_slice(&[INO_EXT_TYPE_NAME, XF_DO_NOT_COPY]);
    field.extend_from_slice(&len16.to_le_bytes());
    field.extend_from_slice(name);
    field.resize(
        field
            .len()
            .saturating_add(padded.saturating_sub(name.len())),
        0,
    );
    Ok(field)
}

fn inode_fields(bytes: &[u8]) -> Result<Vec<(XField, &[u8])>, crate::txn::Error> {
    use crate::txn::Error::Corrupt;

    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let (blob, rest) =
        XfBlob::ref_from_prefix(bytes).map_err(|_| Corrupt("inode extended fields"))?;
    let (headers, mut data) =
        <[XField]>::ref_from_prefix_with_elems(rest, usize::from(blob.num_exts.get()))
            .map_err(|_| Corrupt("inode extended-field headers"))?;
    headers
        .iter()
        .map(|field| {
            let size = usize::from(field.x_size.get());
            let value = data
                .get(..size)
                .ok_or(Corrupt("inode extended-field value"))?;
            data = data.get(size.next_multiple_of(8)..).unwrap_or_default();
            Ok((*field, value))
        })
        .collect()
}

/// Keep unrelated inode fields and insert the stream and optional sparse-byte count.
fn data_fields(
    old: &[u8],
    stream: Option<&Dstream>,
    sparse: u64,
) -> Result<Vec<u8>, crate::txn::Error> {
    let mut fields = inode_fields(old)?;
    fields.retain(|(field, _)| {
        !matches!(
            field.x_type,
            INO_EXT_TYPE_DSTREAM | INO_EXT_TYPE_SPARSE_BYTES
        )
    });
    let sparse_bytes = sparse.to_le_bytes();
    if let Some(stream) = stream {
        push_field(&mut fields, INO_EXT_TYPE_DSTREAM, 0x20, stream.as_bytes());
    }
    if sparse != 0 {
        push_field(&mut fields, INO_EXT_TYPE_SPARSE_BYTES, 0x28, &sparse_bytes);
    }
    encode_fields(fields)
}

fn push_field<'a>(fields: &mut Vec<(XField, &'a [u8])>, kind: u8, flags: u8, value: &'a [u8]) {
    fields.push((
        XField {
            x_type: kind,
            x_flags: flags,
            x_size: (value.len() as u16).into(),
        },
        value,
    ));
}

fn encode_fields(mut fields: Vec<(XField, &[u8])>) -> Result<Vec<u8>, crate::txn::Error> {
    use crate::txn::Error::Overflow;

    fields.sort_unstable_by_key(|(field, _)| field.x_type);
    let used = fields
        .iter()
        .map(|(_, value)| value.len().next_multiple_of(8))
        .sum::<usize>();
    let mut out = XfBlob {
        num_exts: u16::try_from(fields.len()).map_err(|_| Overflow)?.into(),
        used_data: u16::try_from(used).map_err(|_| Overflow)?.into(),
    }
    .as_bytes()
    .to_vec();
    for (header, _) in &fields {
        out.extend_from_slice(header.as_bytes());
    }
    for (_, value) in fields {
        out.extend_from_slice(value);
        let pad = value.len().next_multiple_of(8).saturating_sub(value.len());
        out.resize(out.len().saturating_add(pad), 0);
    }
    Ok(out)
}

/// The `com.apple.fs.symlink` record of symlink `id`: embedded and owned by the file
/// system, the target and a NUL.
fn symlink_record(id: u64, target: &[u8]) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let key = xattr::key(InodeId(id), SYMLINK_EA_NAME)?;
    let mut data = target.to_vec();
    data.push(0);
    let value = xattr::embedded(&data, XATTR_FILE_SYSTEM_OWNED)?;
    Ok((key, value))
}

#[cfg(test)]
mod tests;
