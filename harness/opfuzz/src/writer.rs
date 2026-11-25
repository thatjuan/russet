use std::sync::Arc;

use russet_core::InodeId;
use russet_core::catalog::{DirEntry, FileKind, decode_inode, key_header};
use russet_core::check::Created;
use russet_core::ondisk::catalog::{ROOT_DIR_INO_NUM, TYPE_INODE};
use russet_model::Op;
use russet_model::content::data;
use russet_write::commit::{self, Session};
use russet_write::eligibility::{self, Refusal};
use russet_write::ops::{AttrChange, SessionCreated, XattrChange};
use russet_write::txn::{self, Txn};
use russet_write::{alloc, ops};

use crate::image::{Disk, open, show};

const ROOT: InodeId = InodeId(ROOT_DIR_INO_NUM);
const NOW: u64 = 1_795_000_000_000_000_000;
/// Linux's limit on a path, including its NUL, which a symlink's target must be under.
const PATH_MAX: usize = 4096;
/// Linux's limit on one path component, in bytes.
const NAME_MAX: usize = 255;

/// The writer's library interface driven the way a mount drives it, without FUSE.
pub(crate) struct Writer {
    session: Session<Disk>,
    tx: Option<Txn>,
    /// What the open transaction creates, for the session's commit.
    created: Vec<Created>,
    /// What earlier commits of this mount created: all the mount may change.
    made: SessionCreated,
    floor: u64,
    /// Set when the main free queue reaches its bound. The mount then drops to
    /// read-only: the open transaction is discarded and every later operation of
    /// this mount fails with `EROFS`.
    bound: Option<String>,
}

impl Writer {
    /// Mounts `disk` as `russet mount --read-write` would: the eligibility check, then a
    /// session. A main queue at its bound gives a read-only mount, as it does there.
    /// `floor` replaces the free-space floor, for fixtures smaller than it; such a
    /// fixture's `LowFreeSpace` refusal is waived to match.
    pub fn mount(disk: Arc<Disk>, floor: u64, waive_floor: bool) -> Result<Self, String> {
        let container = open(disk.clone())?;
        let infos = container.volumes().map_err(show)?;
        let [info] = infos.as_slice() else {
            return Err("expected a single volume".into());
        };
        let options = eligibility::Options {
            target: eligibility::Target::ImageFile,
            access: eligibility::Access::Exclusive,
        };
        let refusals = match eligibility::eligible(&container, info, None, &options) {
            Ok(_) => Vec::new(),
            Err(refusals) => refusals
                .into_iter()
                .filter(|r| !(waive_floor && matches!(r, Refusal::LowFreeSpace { .. })))
                .collect(),
        };
        drop(container);
        let read_only = match refusals.as_slice() {
            [] => None,
            [bound @ Refusal::MainQueueNearLimit { .. }] => Some(bound.to_string()),
            _ => {
                let reasons: Vec<_> = refusals.iter().map(ToString::to_string).collect();
                return Err(format!("not eligible: {}", reasons.join("; ")));
            }
        };
        Ok(Self {
            session: Session::test_device(disk).map_err(show)?,
            tx: None,
            created: Vec::new(),
            made: SessionCreated::default(),
            floor,
            bound: read_only,
        })
    }

    pub fn refusals(&self) -> u64 {
        self.session.guard_refusals()
    }

    /// Why this mount dropped to read-only, if it reached the main queue's bound.
    pub fn bound(&self) -> Option<&str> {
        self.bound.as_deref()
    }

    fn drop_to_read_only(&mut self, reason: String) {
        self.bound = Some(reason);
        self.tx = None;
        self.created.clear();
    }

    fn tx(&mut self) -> Result<&mut Txn, commit::Error> {
        if self.tx.is_none() {
            self.tx = Some(self.session.begin_with_floor(self.floor)?);
        }
        self.tx
            .as_mut()
            .ok_or(commit::Error::Invalid("missing current transaction"))
    }

    /// Applies one operation and returns its errno, as the mount would reply.
    pub fn apply(&mut self, op: &Op, plant: bool) -> Result<(), i32> {
        if self.bound.is_some() {
            return Err(libc::EROFS);
        }
        let result = self.stage(op, plant);
        if let Err(Refused::Bound(reason)) = result {
            self.drop_to_read_only(reason);
            return Err(libc::EROFS);
        }
        result.map_err(|refusal| match refusal {
            Refused::Errno(errno) => errno,
            Refused::Bound(_) => libc::EROFS,
        })
    }

    /// Stages `op` as the kernel and the mount would: the kernel's lookups and checks
    /// first, then the mount's, then the writer's operation.
    fn stage(&mut self, op: &Op, plant: bool) -> Result<(), Refused> {
        self.tx().map_err(|e| {
            if commit_at_bound(&e) {
                Refused::Bound(e.to_string())
            } else {
                Refused::Errno(libc::EIO)
            }
        })?;
        let tx = self.tx.as_mut().ok_or(libc::EIO)?;
        let session = &mut self.session;
        let staged = &mut self.created;
        let made = |id: InodeId, staged: &[Created]| {
            self.made.contains(id) || staged.iter().any(|c| c.inode.id == id)
        };
        match op {
            Op::Create { path, mode } => {
                let (dir, name) = new_entry(tx, path)?;
                ops::create(tx, staged, dir, name, *mode, NOW)?;
                if plant {
                    // Simulate forgetting the file counter while staging a create.
                    tx.volume_counters_mut().files -= 1;
                }
            }
            Op::Mkdir { path, mode } => {
                let (dir, name) = new_entry(tx, path)?;
                ops::mkdir(tx, staged, dir, name, *mode, NOW)?;
            }
            Op::Symlink { path, target } => {
                // The kernel copies the target in before it looks up the new path.
                if target.is_empty() {
                    return Err(libc::ENOENT.into());
                }
                if target.len() >= PATH_MAX {
                    return Err(libc::ENAMETOOLONG.into());
                }
                let (dir, name) = new_entry(tx, path)?;
                ops::symlink(tx, staged, dir, name, target.as_bytes(), NOW)?;
            }
            Op::Write {
                path,
                offset,
                len,
                seed,
            } => {
                let id = regular(tx, path)?;
                let bytes = data(*seed, *len);
                let count = ops::write(session, tx, staged, id, *offset, &bytes, NOW)?;
                if count != bytes.len() {
                    return Err(libc::EIO.into());
                }
            }
            Op::Truncate { path, size } => {
                let id = regular(tx, path)?;
                ops::truncate(session, tx, staged, id, *size, NOW)?;
            }
            Op::Setxattr {
                path,
                name,
                len,
                seed,
            } => {
                let id = xattr_target(tx, path)?;
                let value = data(*seed, *len);
                let change = XattrChange::Set(&value);
                ops::change_xattr(session, tx, staged, id, name.as_bytes(), change, NOW)?;
            }
            Op::Removexattr { path, name } => {
                let id = xattr_target(tx, path)?;
                let change = XattrChange::Remove;
                ops::change_xattr(session, tx, staged, id, name.as_bytes(), change, NOW)?;
            }
            Op::Chmod { path, mode } => {
                let (id, kind) = resolve(tx, path)?;
                // fchmodat with AT_SYMLINK_NOFOLLOW: Linux has no mode for a symlink.
                if kind == FileKind::Symlink {
                    return Err(libc::EOPNOTSUPP.into());
                }
                if !made(id, staged) {
                    return Err(libc::EPERM.into());
                }
                let change = AttrChange {
                    mode: Some(mode & 0o7777),
                    ..AttrChange::default()
                };
                ops::setattr(tx, staged, id, change, NOW)?;
            }
            Op::Utimens {
                path,
                atime_ns,
                mtime_ns,
            } => {
                let (id, _) = resolve(tx, path)?;
                if !made(id, staged) {
                    return Err(libc::EPERM.into());
                }
                let time = |ns: i64| u64::try_from(ns).map_err(|_| Refused::Errno(libc::EINVAL));
                let change = AttrChange {
                    mode: None,
                    atime: Some(time(*atime_ns)?),
                    mtime: Some(time(*mtime_ns)?),
                };
                ops::setattr(tx, staged, id, change, NOW)?;
            }
            Op::Rename { from, to } => {
                let (src_dir, src_name) = split(tx, from)?;
                let src = entry(tx, src_dir, src_name)?.ok_or(Refused::Errno(libc::ENOENT))?;
                let (dst_dir, dst_name) = split(tx, to)?;
                let dst = entry(tx, dst_dir, dst_name)?;
                let src_is_dir = src.kind == FileKind::Dir;
                // The kernel refuses moving a directory below itself, and takes two
                // names of one inode as done.
                if src_is_dir && within(tx, dst_dir, src.id)? {
                    return Err(libc::EINVAL.into());
                }
                if let Some(dst) = &dst {
                    if dst.id == src.id {
                        return Ok(());
                    }
                    match (src_is_dir, dst.kind == FileKind::Dir) {
                        (true, false) => return Err(libc::ENOTDIR.into()),
                        (false, true) => return Err(libc::EISDIR.into()),
                        _ => {}
                    }
                }
                let from = (src_dir, src_name);
                let to = (dst_dir, dst_name);
                ops::rename(session, tx, staged, from, to, false, NOW)?;
            }
            Op::Unlink { path } => {
                let (dir, name) = split(tx, path)?;
                let found = entry(tx, dir, name)?.ok_or(Refused::Errno(libc::ENOENT))?;
                if found.kind == FileKind::Dir {
                    return Err(libc::EISDIR.into());
                }
                ops::unlink(session, tx, staged, dir, name, NOW)?;
            }
            Op::Rmdir { path } => {
                let (dir, name) = split(tx, path)?;
                let found = entry(tx, dir, name)?.ok_or(Refused::Errno(libc::ENOENT))?;
                if found.kind != FileKind::Dir {
                    return Err(libc::ENOTDIR.into());
                }
                ops::rmdir(session, tx, staged, dir, name, NOW)?;
            }
            Op::Link { from, to } => {
                // The kernel refuses a link to a directory, and the mount any other.
                resolve(tx, from)?;
                new_entry(tx, to)?;
                return Err(libc::EPERM.into());
            }
            Op::Fsync { path } => {
                if resolve(tx, path)?.1 == FileKind::Symlink {
                    return Err(libc::ELOOP.into());
                }
            }
            Op::Commit | Op::Remount => {}
        }
        Ok(())
    }

    /// Commits the open transaction. `Ok(false)` when there was nothing to commit, or
    /// when the main queue's bound turned the mount read-only instead.
    pub fn commit(&mut self) -> Result<bool, commit::Error> {
        if self.bound.is_some() {
            return Ok(false);
        }
        let Some(tx) = self.tx.take().filter(|tx| !tx.is_empty()) else {
            return Ok(false);
        };
        let result = self
            .session
            .prepare(tx, NOW)
            .and_then(|prepared| self.session.commit(prepared, &self.created, &[]));
        match result {
            Ok(_) => {
                self.made.extend(&self.created);
                self.created.clear();
                Ok(true)
            }
            Err(e) if commit_at_bound(&e) => {
                self.drop_to_read_only(e.to_string());
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Unmounts. A session that latched read-only after a failed commit is dropped
    /// without the clean-unmount write, as the mount does.
    pub fn close(&mut self) -> Result<(), commit::Error> {
        if self.session.is_read_only() {
            return Ok(());
        }
        self.session.close_clean()
    }
}

/// Why the writer refused an operation: an errno for the reply, or the main queue's
/// bound, which turns the mount read-only.
enum Refused {
    Errno(i32),
    Bound(String),
}

impl From<i32> for Refused {
    fn from(errno: i32) -> Self {
        Self::Errno(errno)
    }
}

impl From<ops::Error> for Refused {
    fn from(e: ops::Error) -> Self {
        let bound = match &e {
            ops::Error::Allocation(a) => queue_at_bound(a),
            ops::Error::Transaction(t) => txn_at_bound(t),
            ops::Error::Commit(c) => commit_at_bound(c),
            _ => false,
        };
        if bound {
            Self::Bound(e.to_string())
        } else {
            Self::Errno(e.errno())
        }
    }
}

fn queue_at_bound(e: &alloc::Error) -> bool {
    matches!(e, alloc::Error::MainQueueLimit { .. })
}

fn txn_at_bound(e: &txn::Error) -> bool {
    matches!(e, txn::Error::Allocation(a) if queue_at_bound(a))
}

fn commit_at_bound(e: &commit::Error) -> bool {
    match e {
        commit::Error::Allocation(a) => queue_at_bound(a),
        commit::Error::Transaction(t) => txn_at_bound(t),
        _ => false,
    }
}

fn split<'path>(tx: &Txn, path: &'path str) -> Result<(InodeId, &'path [u8]), Refused> {
    if path.is_empty() {
        return Err(libc::ENOENT.into());
    }
    let Some((parent, name)) = path.rsplit_once('/') else {
        kernel_name(path)?;
        return Ok((ROOT, path.as_bytes()));
    };
    let (id, kind) = resolve(tx, parent)?;
    if kind != FileKind::Dir {
        return Err(libc::ENOTDIR.into());
    }
    kernel_name(name)?;
    Ok((id, name.as_bytes()))
}

/// The kernel's refusals of a path component, met as the walk reaches it.
fn kernel_name(name: &str) -> Result<(), Refused> {
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return Err(libc::EINVAL.into());
    }
    if name.len() > NAME_MAX {
        return Err(libc::ENAMETOOLONG.into());
    }
    Ok(())
}

/// The directory and name of an entry to create, after the kernel's lookup of both:
/// an existing name fails with `EEXIST` before the filesystem sees the request.
fn new_entry<'path>(tx: &Txn, path: &'path str) -> Result<(InodeId, &'path [u8]), Refused> {
    let (dir, name) = split(tx, path)?;
    if let Ok(Some(_)) = ops::lookup_entry(tx, dir, name) {
        return Err(libc::EEXIST.into());
    }
    Ok((dir, name))
}

/// The entry `name` in `dir`, as the kernel's lookup finds it.
fn entry(tx: &Txn, dir: InodeId, name: &[u8]) -> Result<Option<DirEntry>, Refused> {
    Ok(ops::lookup_entry(tx, dir, name)?)
}

/// The inode at `path` and its kind, without following a final symlink.
fn resolve(tx: &Txn, path: &str) -> Result<(InodeId, FileKind), Refused> {
    let (dir, name) = split(tx, path)?;
    let found = entry(tx, dir, name)?.ok_or(Refused::Errno(libc::ENOENT))?;
    Ok((found.id, found.kind))
}

/// The regular file at `path`, opened as the model opens it, with `O_NOFOLLOW`.
fn regular(tx: &Txn, path: &str) -> Result<InodeId, Refused> {
    let (id, kind) = resolve(tx, path)?;
    match kind {
        FileKind::File => Ok(id),
        FileKind::Dir => Err(libc::EISDIR.into()),
        FileKind::Symlink => Err(libc::ELOOP.into()),
        _ => Err(libc::EINVAL.into()),
    }
}

/// The file or directory at `path`: Linux refuses user attributes on anything else.
fn xattr_target(tx: &Txn, path: &str) -> Result<InodeId, Refused> {
    match resolve(tx, path)? {
        (id, FileKind::File | FileKind::Dir) => Ok(id),
        _ => Err(libc::EPERM.into()),
    }
}

/// Whether directory `dir` is `ancestor` or below it, walking up its parents.
fn within(tx: &Txn, mut dir: InodeId, ancestor: InodeId) -> Result<bool, Refused> {
    loop {
        if dir == ancestor {
            return Ok(true);
        }
        if dir == ROOT {
            return Ok(false);
        }
        let record = tx
            .catalog()
            .get(&key_header(dir.0, TYPE_INODE))
            .map_err(|_| Refused::Errno(libc::EIO))?;
        let value = record
            .and_then(|r| r.value)
            .ok_or(Refused::Errno(libc::EIO))?;
        dir = decode_inode(dir, &value, 0)
            .map_err(|_| Refused::Errno(libc::EIO))?
            .parent;
    }
}
