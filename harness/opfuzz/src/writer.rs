use std::sync::Arc;

use russet_core::check::Created;
use russet_core::ondisk::catalog::{DREC_TYPE_MASK, DT_DIR, DT_FIFO, DT_LNK, ROOT_DIR_INO_NUM};
use russet_core::{Container, InodeId};
use russet_model::Op;
use russet_model::content::data;
use russet_write::commit::{self, Session};
use russet_write::eligibility::{self, Refusal};
use russet_write::txn::{self, Txn};
use russet_write::{alloc, ops};

use crate::image::{Disk, open, show};

const ROOT: InodeId = InodeId(ROOT_DIR_INO_NUM);
const NOW: u64 = 1_795_000_000_000_000_000;
/// Linux's limit on a path, including its NUL, which a symlink's target must be under.
const PATH_MAX: usize = 4096;

/// The writer's library interface driven the way a mount drives it, without FUSE.
pub(crate) struct Writer {
    session: Session<Disk>,
    tx: Option<Txn>,
    created: Vec<Created>,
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
            floor,
            bound: read_only,
        })
    }

    pub fn container(&self) -> &Arc<Container> {
        self.session.committed()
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

    fn stage(&mut self, op: &Op, plant: bool) -> Result<(), Refused> {
        self.tx().map_err(|e| {
            if commit_at_bound(&e) {
                Refused::Bound(e.to_string())
            } else {
                Refused::Errno(libc::EIO)
            }
        })?;
        let tx = self.tx.as_mut().ok_or(libc::EIO)?;
        let errno = |e: ops::Error| Refused::from(e);
        match op {
            Op::Create { path, mode } => {
                let (dir, name) = new_entry(tx, path)?;
                ops::create(tx, &mut self.created, dir, name, *mode, NOW).map_err(errno)?;
                if plant {
                    // Simulate forgetting the file counter while staging a create.
                    tx.volume_counters_mut().files -= 1;
                }
                Ok(())
            }
            Op::Mkdir { path, mode } => {
                let (dir, name) = new_entry(tx, path)?;
                ops::mkdir(tx, &mut self.created, dir, name, *mode, NOW)
                    .map_err(errno)
                    .map(drop)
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
                ops::symlink(tx, &mut self.created, dir, name, target.as_bytes(), NOW)
                    .map_err(errno)
                    .map(drop)
            }
            Op::Write {
                path,
                offset,
                len,
                seed,
            } => {
                let (id, kind) = resolve(tx, path)?;
                match kind {
                    DT_DIR => return Err(libc::EISDIR.into()),
                    DT_LNK => return Err(libc::ELOOP.into()),
                    DT_FIFO => return Err(libc::EINVAL.into()),
                    _ => {}
                }
                let bytes = data(*seed, *len);
                let count = ops::write(
                    &mut self.session,
                    tx,
                    &mut self.created,
                    id,
                    *offset,
                    &bytes,
                    NOW,
                )
                .map_err(errno)?;
                if count == bytes.len() {
                    Ok(())
                } else {
                    Err(libc::EIO.into())
                }
            }
            Op::Fsync { path } => {
                let (_, kind) = resolve(tx, path)?;
                if kind == DT_LNK {
                    Err(libc::ELOOP.into())
                } else {
                    Ok(())
                }
            }
            // The operations of #69 (rename, unlink, rmdir, truncate, attributes and
            // overwriting committed data) go here once the writer has them, and into
            // `OPERATIONS` in lib.rs so that sequences generate them.
            _ => Err(libc::EOPNOTSUPP.into()),
        }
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
        return Ok((ROOT, path.as_bytes()));
    };
    let (id, kind) = resolve(tx, parent)?;
    if kind != DT_DIR {
        return Err(libc::ENOTDIR.into());
    }
    Ok((id, name.as_bytes()))
}

/// The directory and name of an entry to create, after the kernel's lookup of both:
/// an existing name fails with `EEXIST` before the filesystem sees the request.
fn new_entry<'path>(tx: &Txn, path: &'path str) -> Result<(InodeId, &'path [u8]), Refused> {
    let (dir, name) = split(tx, path)?;
    if let Ok(Some(_)) = ops::lookup(tx, dir, name) {
        return Err(libc::EEXIST.into());
    }
    Ok((dir, name))
}

fn resolve(tx: &Txn, path: &str) -> Result<(InodeId, u16), Refused> {
    let (mut id, mut kind) = (ROOT, DT_DIR);
    for name in path.split('/') {
        if kind != DT_DIR {
            return Err(libc::ENOTDIR.into());
        }
        let entry = ops::lookup(tx, id, name.as_bytes())?.ok_or(Refused::Errno(libc::ENOENT))?;
        id = InodeId(entry.file_id.get());
        kind = entry.flags.get() & DREC_TYPE_MASK;
    }
    Ok((id, kind))
}
