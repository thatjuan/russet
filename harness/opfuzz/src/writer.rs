use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use russet_core::catalog::{DirEntry, FileKind, decode_inode, key_header};
use russet_core::check::Created;
use russet_core::ondisk::catalog::{ROOT_DIR_INO_NUM, TYPE_INODE};
use russet_core::{InodeId, VolumeKey};
use russet_model::content::data;
use russet_model::ops::NodeKind;
use russet_model::{Op, Step};
use russet_write::commit::{self, Session};
use russet_write::eligibility::{self, Refusal};
use russet_write::ops::{self, AttrChange, RenameOptions, SessionCreated, XattrChange};
use russet_write::txn::Txn;

use russet_core::WritableDevice;

use crate::image::{open, show};

const ROOT: InodeId = InodeId(ROOT_DIR_INO_NUM);
const NOW: u64 = 1_795_000_000_000_000_000;
/// Linux's limit on a path, including its NUL, which a symlink's target must be under.
const PATH_MAX: usize = 4096;
/// Linux's limit on one path component, in bytes.
const NAME_MAX: usize = 255;
/// The largest attribute value stored embedded, which is all a mount stores before
/// step D.
const EMBEDDED_MAX: u64 = 3804;
/// Linux's largest attribute value.
const XATTR_SIZE_MAX: u64 = 65536;

/// The writer's library interface driven the way `russet mount --read-write` drives
/// it, without FUSE: the kernel's lookups and checks, then the mount's, then the
/// writer's operations.
pub(crate) struct Writer<D> {
    session: Session<D>,
    tx: Option<Txn>,
    /// What the open transaction creates, for the session's commit.
    created: Vec<Created>,
    /// What earlier commits of this mount created: all the mount may change.
    made: SessionCreated,
    floor: u64,
    /// Why the mount is read-only. It stops before the main queue's bound or the floor
    /// would refuse a commit, having committed everything it answered, and every later
    /// change fails with `EROFS`.
    read_only: Option<String>,
    /// Open descriptors by number, and the inode each holds, numbered as the model
    /// numbers them.
    fds: BTreeMap<u32, InodeId>,
    next_fd: u32,
    /// Open descriptors on files this mount made, which unlink must keep.
    open: HashMap<InodeId, u32>,
    /// Files this mount made that lost their last name while open, held in the
    /// private directory until their last descriptor closes or the mount ends.
    unlinked: BTreeSet<InodeId>,
    /// Whether the last operation committed early, for room.
    committed_early: bool,
    /// The write-design step whose changes to pre-existing objects the mount makes.
    step: Step,
    /// The orphan the operation must finish deleting, and whether it staged a batch.
    reaping: Option<(InodeId, bool)>,
    /// Whether creation and `chown` use stored ownership, as under `--owner=disk`.
    stores_owner: bool,
}

/// A failure of the writer itself, rather than an errno to compare.
pub(crate) type Broken = String;

impl<D: WritableDevice + 'static> Writer<D> {
    /// Mounts `disk`: the eligibility check, then a session. A volume without room for
    /// another change mounts read-only, as it does there. `floor` replaces the
    /// free-space floor, for fixtures smaller than it; such a fixture's `LowFreeSpace`
    /// refusal is waived to match, and its room is measured against `floor`.
    pub fn mount(
        disk: Arc<D>,
        floor: u64,
        waive_floor: bool,
        key: Option<VolumeKey>,
    ) -> Result<Self, String> {
        Self::mount_with_options(
            disk,
            floor,
            waive_floor,
            commit::Options {
                release_session_blocks: false,
            },
            key,
            Step::A,
        )
    }

    /// `mount` with the session's policy; `key` is an encrypted volume's key.
    pub fn mount_with_options(
        disk: Arc<D>,
        floor: u64,
        waive_floor: bool,
        options: commit::Options,
        key: Option<VolumeKey>,
        step: Step,
    ) -> Result<Self, String> {
        let container = open(disk.clone())?;
        let infos = container.volumes().map_err(show)?;
        let [info] = infos.as_slice() else {
            return Err("expected a single volume".into());
        };
        let eligibility_options = eligibility::Options {
            target: eligibility::Target::ImageFile,
            access: eligibility::Access::Exclusive,
            allow_untested_writer: false,
        };
        let refusals =
            match eligibility::eligible(&container, info, key.as_ref(), &eligibility_options) {
                Ok(_) => Vec::new(),
                Err(refusals) => refusals
                    .into_iter()
                    .filter(|r| !(waive_floor && matches!(r, Refusal::LowFreeSpace { .. })))
                    .collect(),
            };
        drop(container);
        let full = |r: &Refusal| {
            matches!(
                r,
                Refusal::MainQueueNearLimit { .. } | Refusal::LowFreeSpace { .. }
            )
        };
        let read_only = if refusals.iter().all(full) {
            let reasons: Vec<_> = refusals.iter().map(ToString::to_string).collect();
            (!reasons.is_empty()).then(|| reasons.join("; "))
        } else {
            let reasons: Vec<_> = refusals.iter().map(ToString::to_string).collect();
            return Err(format!("not eligible: {}", reasons.join("; ")));
        };
        let mut writer = Self {
            session: Session::test_device_keyed(disk, options, key).map_err(show)?,
            tx: None,
            created: Vec::new(),
            made: SessionCreated::default(),
            floor,
            read_only,
            fds: BTreeMap::new(),
            next_fd: 0,
            open: HashMap::new(),
            unlinked: BTreeSet::new(),
            committed_early: false,
            step,
            stores_owner: false,
            reaping: None,
        };
        if writer.read_only.is_none() {
            writer.measure_room()?;
        }
        Ok(writer)
    }

    /// The mount with `--owner=disk`'s ownership rule, or the default one.
    pub fn storing_owners(mut self, stores: bool) -> Self {
        self.stores_owner = stores;
        self
    }

    pub fn refusals(&self) -> u64 {
        self.session.guard_refusals()
    }

    /// Why this mount is read-only, once it is.
    pub fn read_only(&self) -> Option<&str> {
        self.read_only.as_deref()
    }

    /// Whether the last operation committed for room, which the caller verifies.
    pub fn committed_early(&self) -> bool {
        self.committed_early
    }

    fn tx(&mut self) -> Result<&mut Txn, commit::Error> {
        if self.tx.is_none() {
            self.tx = Some(self.session.begin_with_floor(self.floor)?);
        }
        self.tx
            .as_mut()
            .ok_or(commit::Error::Invalid("missing current transaction"))
    }

    /// Applies one operation and returns its errno, as the mount would reply, or what
    /// broke in the writer.
    pub fn apply(&mut self, op: &Op, plant: bool) -> Result<Result<(), i32>, Broken> {
        self.committed_early = false;
        if self.read_only.is_some() && changes(op) {
            return Ok(Err(libc::EROFS));
        }
        let result = match self.stage(op, plant)? {
            Err(Refused(libc::ENOSPC))
                if matches!(op, Op::Unlink { .. })
                    && self.tx.as_ref().is_some_and(|tx| !tx.is_empty()) =>
            {
                self.commit().map_err(show)?;
                self.committed_early = true;
                self.stage(op, plant)?
            }
            result => result,
        };
        self.finish_reaping()?;
        // A close can reclaim a file, which is a change too.
        if result.is_ok() && (changes(op) || matches!(op, Op::Close { .. })) {
            self.changed()?;
        }
        Ok(result.map_err(|Refused(errno)| errno))
    }

    /// `apply` without the mount's room check after the change, for a template that must
    /// hold a main queue closer to its limit than a mount lets one grow: the check makes
    /// the mount read-only when the next operation might not fit, which on `plain-ci-1g`
    /// is at about 91 of its 116 nodes. The caller commits often enough that the commit's
    /// own limits are never reached.
    pub fn apply_unchecked(&mut self, op: &Op) -> Result<Result<(), i32>, Broken> {
        self.committed_early = false;
        let result = self.stage(op, false)?;
        self.finish_reaping()?;
        Ok(result.map_err(|Refused(errno)| errno))
    }

    /// The mount's check after every change: when one more operation might leave the
    /// next commit no room, it commits now; when even an empty transaction then has
    /// none, the mount goes read-only (issue 127).
    fn changed(&mut self) -> Result<(), Broken> {
        if self.read_only.is_some() || self.tx.as_ref().is_none_or(has_room) {
            return Ok(());
        }
        self.commit()
            .map_err(|e| format!("commit for room: {}", show(e)))?;
        self.committed_early = true;
        self.measure_room()
    }

    /// Begins the next transaction, or turns the mount read-only if it has no room.
    fn measure_room(&mut self) -> Result<(), Broken> {
        let tx = self.session.begin_with_floor(self.floor).map_err(show)?;
        match tx.headroom() {
            Ok(room) if room.fits_another() => self.tx = Some(tx),
            Ok(room) => {
                self.read_only = Some(format!("no room for another change: {room:?}"));
            }
            Err(e) => return Err(format!("cannot project the next commit: {e}")),
        }
        Ok(())
    }

    /// Stages `op` as the kernel and the mount would: the kernel's lookups and checks
    /// first, then the mount's, then the writer's operation.
    fn stage(&mut self, op: &Op, plant: bool) -> Result<Result<(), Refused>, Broken> {
        self.tx()
            .map_err(|e| format!("cannot begin a transaction: {e}"))?;
        Ok(self.stage_in_tx(op, plant))
    }

    fn stage_in_tx(&mut self, op: &Op, plant: bool) -> Result<(), Refused> {
        let tx = self.tx.as_mut().ok_or(Refused(libc::EIO))?;
        let session = &mut self.session;
        let staged = &mut self.created;
        let made = |id: InodeId, staged: &[Created]| {
            self.made.contains(id) || staged.iter().any(|c| c.inode.id == id)
        };
        let read_only = self.read_only.is_some();
        let create_in = |directory| ops::CreateIn {
            directory,
            // The operation language leaves the caller's ids unspecified.
            owner: self.stores_owner.then_some((ops::OWNER, ops::OWNER)),
        };
        let (delete, overwrite, metadata) = (
            self.step >= Step::C,
            self.step >= Step::Overwrite,
            self.step >= Step::D,
        );
        match op {
            Op::Create { path, mode } => {
                let (dir, name) = new_entry(tx, path)?;
                ops::create(tx, staged, create_in(dir), name, *mode, NOW)?;
                if plant {
                    // Simulate forgetting the file counter while staging a create.
                    tx.volume_counters_mut().files -= 1;
                }
            }
            Op::Mkdir { path, mode } => {
                let (dir, name) = new_entry(tx, path)?;
                ops::mkdir(tx, staged, create_in(dir), name, *mode, NOW)?;
            }
            Op::Mknod {
                path,
                kind,
                mode,
                major,
                minor,
            } => {
                // The mount refuses a device number macOS's dev_t cannot hold.
                if *major > 0xff || *minor > 0x00ff_ffff {
                    return Err(libc::EINVAL.into());
                }
                let rdev = (major << 24) | minor;
                let node = match kind {
                    NodeKind::Fifo => ops::SpecialNode::Fifo,
                    NodeKind::Socket => ops::SpecialNode::Socket,
                    NodeKind::Chardev => ops::SpecialNode::CharDev(rdev),
                    NodeKind::Blockdev => ops::SpecialNode::BlockDev(rdev),
                };
                let (dir, name) = new_entry(tx, path)?;
                ops::mknod(tx, staged, create_in(dir), name, node, *mode, NOW)?;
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
                ops::symlink(tx, staged, create_in(dir), name, target.as_bytes(), NOW)?;
            }
            Op::Write {
                path,
                offset,
                len,
                seed,
            } => {
                let id = regular(tx, path)?;
                if !overwrite && !made(id, staged) {
                    return Err(libc::EPERM.into());
                }
                let bytes = data(*seed, *len);
                let count = ops::write(session, tx, staged, id, *offset, &bytes, NOW)?;
                if count != bytes.len() {
                    return Err(libc::EIO.into());
                }
            }
            Op::Truncate { path, size } => {
                let id = regular(tx, path)?;
                // Step C truncates a pre-existing compressed file to zero (#160).
                let compressed_to_zero =
                    delete && *size == 0 && ops::compressed_size(tx, id).is_ok_and(|s| s.is_some());
                if !overwrite && !made(id, staged) && !compressed_to_zero {
                    return Err(libc::EPERM.into());
                }
                ops::truncate(session, tx, staged, id, *size, NOW)?;
            }
            Op::Setxattr {
                path,
                name,
                len,
                seed,
            } => {
                // The kernel refuses a value over XATTR_SIZE_MAX before the lookup.
                if *len > XATTR_SIZE_MAX {
                    return Err(libc::E2BIG.into());
                }
                let id = xattr_target(tx, path)?;
                // Before step D only what the mount made, and only embedded values.
                if !metadata && !made(id, staged) {
                    return Err(libc::EPERM.into());
                }
                if !metadata && *len > EMBEDDED_MAX {
                    return Err(libc::E2BIG.into());
                }
                let value = data(*seed, *len);
                let change = XattrChange::Set(&value);
                ops::change_xattr(session, tx, staged, id, name.as_bytes(), change, NOW)?;
            }
            Op::Removexattr { path, name } => {
                let id = xattr_target(tx, path)?;
                if !metadata && !made(id, staged) {
                    return Err(libc::EPERM.into());
                }
                let change = XattrChange::Remove;
                ops::change_xattr(session, tx, staged, id, name.as_bytes(), change, NOW)?;
            }
            Op::Chmod { path, mode } => {
                let (id, kind) = resolve(tx, path)?;
                // fchmodat with AT_SYMLINK_NOFOLLOW: Linux has no mode for a symlink.
                if kind == FileKind::Symlink {
                    return Err(libc::EOPNOTSUPP.into());
                }
                if !metadata && !made(id, staged) {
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
                if !metadata && !made(id, staged) {
                    return Err(libc::EPERM.into());
                }
                let time = |ns: i64| u64::try_from(ns).map_err(|_| Refused(libc::EINVAL));
                let change = AttrChange {
                    atime: Some(time(*atime_ns)?),
                    mtime: Some(time(*mtime_ns)?),
                    ..AttrChange::default()
                };
                ops::setattr(tx, staged, id, change, NOW)?;
            }
            Op::Chown { path, uid, gid } => {
                let (id, kind) = resolve(tx, path)?;
                if !metadata && !made(id, staged) {
                    return Err(libc::EPERM.into());
                }
                // The kernel drops set-user-ID, and set-group-ID with group execute, from
                // all but a directory, and FUSE passes that on as a mode change.
                let record = tx.catalog().get(&key_header(id.0, TYPE_INODE));
                let value = record
                    .ok()
                    .flatten()
                    .and_then(|r| r.value)
                    .ok_or(Refused(libc::EIO))?;
                let inode = decode_inode(id, &value, 0).map_err(|_| Refused(libc::EIO))?;
                let mode = inode.mode & 0o7777;
                let kept = if kind == FileKind::Dir {
                    mode
                } else {
                    let mode = mode & !0o4000;
                    if mode & 0o2010 == 0o2010 {
                        mode & !0o2000
                    } else {
                        mode
                    }
                };
                // As the mount's setattr: by default the ids stay, and an empty change
                // changes nothing.
                let stores = self.stores_owner;
                let change = AttrChange {
                    mode: (kept != mode).then_some(kept),
                    uid: uid.filter(|_| stores),
                    gid: gid.filter(|_| stores),
                    ..AttrChange::default()
                };
                if change != AttrChange::default() {
                    ops::setattr(tx, staged, id, change, NOW)?;
                }
            }
            Op::Rename { from, to } => {
                let (src_dir, src_name) = split(tx, from)?;
                let src = entry(tx, src_dir, src_name)?.ok_or(Refused(libc::ENOENT))?;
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
                // Before step D the mount renames only what it made, over what it made.
                if !metadata
                    && (!made(src.id, staged) || dst.as_ref().is_some_and(|d| !made(d.id, staged)))
                {
                    return Err(libc::EPERM.into());
                }
                // The mount keeps a replaced file that is still open.
                let keep_target = dst.as_ref().is_some_and(|d| self.open.contains_key(&d.id));
                let options = RenameOptions {
                    no_replace: false,
                    keep_target,
                };
                let from = (src_dir, src_name);
                let to = (dst_dir, dst_name);
                let moved = ops::rename(session, tx, staged, from, to, options, NOW)?;
                if let Some(moved) = moved.filter(|m| m.retained)
                    && let Some(replaced) = moved.replaced
                {
                    self.unlinked.insert(replaced);
                }
            }
            Op::Unlink { path } => {
                let (dir, name) = split(tx, path)?;
                let found = entry(tx, dir, name)?.ok_or(Refused(libc::ENOENT))?;
                if found.kind == FileKind::Dir {
                    return Err(libc::EISDIR.into());
                }
                if !delete && !made(found.id, staged) {
                    return Err(libc::EPERM.into());
                }
                if self.open.contains_key(&found.id) {
                    let unlinked = ops::unlink_open(session, tx, staged, dir, name, NOW)?;
                    if unlinked.retained {
                        self.unlinked.insert(unlinked.inode);
                    }
                } else if ops::unlink(session, tx, staged, dir, name, NOW)?.deferred {
                    self.reaping = Some((found.id, true));
                }
            }
            Op::Rmdir { path } => {
                let (dir, name) = split(tx, path)?;
                let found = entry(tx, dir, name)?.ok_or(Refused(libc::ENOENT))?;
                if found.kind != FileKind::Dir {
                    return Err(libc::ENOTDIR.into());
                }
                if !delete && !made(found.id, staged) {
                    return Err(libc::EPERM.into());
                }
                ops::rmdir(session, tx, staged, dir, name, NOW)?;
            }
            Op::Link { from, to } => {
                // linkat without AT_SYMLINK_FOLLOW names the final component itself. The
                // kernel refuses a link to a directory, and before step D the mount any.
                let (id, kind) = resolve(tx, from)?;
                let (dir, name) = new_entry(tx, to)?;
                if !metadata || kind == FileKind::Dir {
                    return Err(libc::EPERM.into());
                }
                ops::link(session, tx, staged, id, dir, name, NOW)?;
            }
            Op::Fsync { path } => {
                if resolve(tx, path)?.1 == FileKind::Symlink {
                    return Err(libc::ELOOP.into());
                }
            }
            Op::Open { path } => {
                let (id, kind) = resolve(tx, path)?;
                if kind == FileKind::Symlink {
                    return Err(libc::ELOOP.into());
                }
                self.fds.insert(self.next_fd, id);
                self.next_fd = self.next_fd.wrapping_add(1);
                // Only regular files need retention on unlink.
                if kind == FileKind::File && (delete || made(id, staged)) {
                    *self.open.entry(id).or_default() += 1;
                }
            }
            Op::Close { handle } => {
                let id = self.fds.remove(handle).ok_or(Refused(libc::EBADF))?;
                let Some(count) = self.open.get_mut(&id) else {
                    return Ok(());
                };
                *count -= 1;
                if *count == 0 {
                    self.open.remove(&id);
                    // The last close reclaims a file that lost its name, unless the
                    // mount is read-only, when it waits for macOS.
                    if !read_only && self.unlinked.remove(&id) {
                        self.reaping = Some((id, false));
                    }
                }
            }
            Op::Commit | Op::Remount => {}
        }
        Ok(())
    }

    /// Finishes the large deletes the last operation began, a batch per commit, as the
    /// mount does before it answers (docs/format/large-delete.md).
    fn finish_reaping(&mut self) -> Result<(), Broken> {
        let Some((id, mut batched)) = self.reaping.take() else {
            return Ok(());
        };
        if batched {
            self.commit().map_err(show)?;
            self.committed_early = true;
        }
        loop {
            self.tx().map_err(show)?;
            let tx = self.tx.as_mut().ok_or("missing transaction")?;
            let done = ops::reap_unlinked(&self.session, tx, &mut self.created, id, NOW)
                .map_err(|e| format!("next batch of inode {}'s delete: {e}", id.0))?;
            if done {
                if batched {
                    self.commit().map_err(show)?;
                }
                return Ok(());
            }
            self.commit().map_err(show)?;
            self.committed_early = true;
            batched = true;
        }
    }

    /// Commits the open transaction. `Ok(false)` when there was nothing to commit or
    /// the mount is read-only.
    pub fn commit(&mut self) -> Result<bool, commit::Error> {
        if self.read_only.is_some() {
            return Ok(false);
        }
        let Some(tx) = self.tx.take().filter(|tx| !tx.is_empty()) else {
            return Ok(false);
        };
        let prepared = self.session.prepare(tx, NOW)?;
        self.session.commit(prepared, &self.created, &[])?;
        self.made.extend(&self.created);
        self.created.clear();
        Ok(true)
    }

    /// Unmounts: a clean unmount ends every descriptor, so the files kept for them are
    /// reclaimed and committed first, unless the mount is read-only.
    pub fn close(&mut self) -> Result<(), Broken> {
        if self.read_only.is_none() && !self.unlinked.is_empty() {
            for id in std::mem::take(&mut self.unlinked) {
                self.reaping = Some((id, false));
                self.finish_reaping()?;
            }
            self.commit().map_err(show)?;
        }
        self.session.close_clean().map_err(show)
    }
}

/// Whether `op` changes the volume, so a read-only mount refuses it.
pub(crate) fn changes(op: &Op) -> bool {
    !matches!(
        op,
        Op::Fsync { .. } | Op::Open { .. } | Op::Close { .. } | Op::Commit | Op::Remount
    )
}

/// Whether a commit after one more operation on `tx` would still pass the main queue's
/// bound and the floor, as the mount asks. A projection that fails counts as no room.
fn has_room(tx: &Txn) -> bool {
    tx.headroom().is_ok_and(|room| room.fits_another())
}

/// An errno the writer or the stand-in kernel answered with.
struct Refused(i32);

impl From<i32> for Refused {
    fn from(errno: i32) -> Self {
        Self(errno)
    }
}

impl From<ops::Error> for Refused {
    fn from(e: ops::Error) -> Self {
        Self(e.errno())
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
    let found = entry(tx, dir, name)?.ok_or(Refused(libc::ENOENT))?;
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
            .map_err(|_| Refused(libc::EIO))?;
        let value = record.and_then(|r| r.value).ok_or(Refused(libc::EIO))?;
        dir = decode_inode(dir, &value, 0)
            .map_err(|_| Refused(libc::EIO))?
            .parent;
    }
}
