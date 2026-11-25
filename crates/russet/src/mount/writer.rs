//! The writable side of a read-write mount (WRITE-DESIGN.md "The FUSE server" and "When
//! a commit happens"): one transaction at a time behind one lock, the commits, and the
//! view of what the open transaction has staged.
//!
//! Reads go to the committed volume in parallel, except for the inodes the open
//! transaction has touched (each new inode and its parent), which are answered from the
//! transaction's catalog so that a file just created is visible at once. Listing a
//! touched directory commits first. A commit refreshes the committed volume.
//!
//! Commits are group commits: a caller of `fsync` commits everything staged, and the
//! callers that wait on the lock meanwhile find nothing left to do. The timer thread
//! commits five seconds after the first uncommitted change and one second after writing
//! goes idle, and a transaction whose staged nodes pass 16 MiB commits at once.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fuser::Errno;
use log::{info, warn};
use russet_core::catalog::{DrecKey, decode_drec, decode_inode, key_header, split_key};
use russet_core::check::Created;
use russet_core::device::ReadWrite;
use russet_core::names::hash;
use russet_core::ondisk::catalog::{
    SYMLINK_EA_NAME, TYPE_DIR_REC, TYPE_INODE, TYPE_XATTR, XATTR_DATA_EMBEDDED, XattrVal,
};
use russet_core::{CacheSizes, DirEntry, FileDevice, Inode, InodeId, Volume};
use russet_write::commit::Session;
use russet_write::ops::{self, AttrChange, SessionCreated};
use russet_write::txn::Txn;
use zerocopy::FromBytes;

/// A commit this long after the first uncommitted change.
const AFTER_FIRST_CHANGE: Duration = Duration::from_secs(5);
/// A commit this long after the last change, once writing goes idle.
const AFTER_IDLE: Duration = Duration::from_secs(1);
/// A commit as soon as the staged catalog nodes pass this size.
const MAX_STAGED_BYTES: usize = 16 << 20;
/// How often the timer thread looks.
pub const TICK: Duration = Duration::from_millis(200);

/// What a creation makes.
pub enum Kind<'a> {
    File { mode: u16 },
    Dir { mode: u16 },
    Symlink { target: &'a [u8] },
}

pub struct Writer {
    state: Mutex<State>,
    reader: RwLock<Arc<Volume>>,
    sizes: CacheSizes,
}

struct State {
    session: Session<FileDevice<ReadWrite>>,
    tx: Option<Txn>,
    staged: Vec<Created>,
    /// Inodes the open transaction has touched: answered from it, not the volume.
    touched: HashSet<u64>,
    created: SessionCreated,
    first_change: Option<Instant>,
    last_change: Option<Instant>,
    /// Open handles for writing, by inode.
    writing: HashMap<u64, u32>,
    /// Why the mount went read-only, once it has.
    failed: Option<String>,
    closed: bool,
}

impl Writer {
    pub fn new(session: Session<FileDevice<ReadWrite>>, sizes: CacheSizes) -> Result<Self, String> {
        let reader = open_volume(&session, sizes)?;
        Ok(Self {
            state: Mutex::new(State {
                session,
                tx: None,
                staged: Vec::new(),
                touched: HashSet::new(),
                created: SessionCreated::default(),
                first_change: None,
                last_change: None,
                writing: HashMap::new(),
                failed: None,
                closed: false,
            }),
            reader: RwLock::new(Arc::new(reader)),
            sizes,
        })
    }

    /// The committed volume, for reads of what the open transaction has not touched.
    pub fn reader(&self) -> Arc<Volume> {
        match self.reader.read() {
            Ok(volume) => Arc::clone(&volume),
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether the mount has gone read-only, and why.
    pub fn failure(&self) -> Option<String> {
        self.lock().failed.clone()
    }

    /// `name` in `dir`, when the open transaction has touched `dir`: `Some` of the entry
    /// and its inode, or of `None` when there is no such name. `None` means "ask the
    /// volume".
    pub fn staged_lookup(
        &self,
        dir: InodeId,
        name: &OsStr,
    ) -> Option<Result<Option<(DirEntry, Inode)>, Errno>> {
        let state = self.lock();
        let tx = state
            .tx
            .as_ref()
            .filter(|_| state.touched.contains(&dir.0))?;
        Some(match lookup(tx, dir, name.as_bytes()) {
            Ok(Some(entry)) => inode(tx, entry.id)
                .and_then(|i| i.ok_or(Errno::EIO))
                .map(|i| Some((entry, i))),
            Ok(None) => Ok(None),
            Err(err) => Err(err),
        })
    }

    /// The inode `id`, when the open transaction has touched it.
    pub fn staged_inode(&self, id: InodeId) -> Option<Result<Inode, Errno>> {
        let state = self.lock();
        let tx = state
            .tx
            .as_ref()
            .filter(|_| state.touched.contains(&id.0))?;
        Some(inode(tx, id).and_then(|i| i.ok_or(Errno::ENOENT)))
    }

    /// The target of symlink `id`, when the open transaction has touched it.
    pub fn staged_link(&self, id: InodeId) -> Option<Result<Vec<u8>, Errno>> {
        let state = self.lock();
        let tx = state
            .tx
            .as_ref()
            .filter(|_| state.touched.contains(&id.0))?;
        Some(read_link(tx, id))
    }

    /// Commits first when the open transaction has touched `dir`, so that its listing
    /// comes from the volume.
    pub fn before_listing(&self, dir: InodeId) -> Result<(), Errno> {
        let mut state = self.lock();
        if state.tx.is_some() && state.touched.contains(&dir.0) {
            self.commit(&mut state)?;
        }
        Ok(())
    }

    /// Creates `name` in `parent` and returns its inode.
    pub fn create(&self, parent: InodeId, name: &OsStr, kind: Kind<'_>) -> Result<Inode, Errno> {
        let mut state = self.lock();
        let now = now();
        let state = &mut *state;
        state.begin()?;
        let tx = state.tx.as_mut().ok_or(Errno::EIO)?;
        let name = name.as_bytes();
        let staged = &mut state.staged;
        let made = match kind {
            Kind::File { mode } => ops::create(tx, staged, parent, name, mode, now),
            Kind::Dir { mode } => ops::mkdir(tx, staged, parent, name, mode, now),
            Kind::Symlink { target } => ops::symlink(tx, staged, parent, name, target, now),
        };
        let id = made.map_err(|e| Errno::from_i32(e.errno()))?;
        state.touched.extend([parent.0, id.0]);
        let inode = state
            .staged
            .iter()
            .find(|c| c.inode.id == id)
            .map(|c| c.inode.clone())
            .ok_or(Errno::EIO)?;
        self.changed(state)?;
        Ok(inode)
    }

    /// Changes mode and times of an inode this mount created; `EPERM` for any other.
    pub fn setattr(&self, id: InodeId, change: AttrChange) -> Result<Inode, Errno> {
        let mut state = self.lock();
        let state = &mut *state;
        if !state.session_made(id) {
            return Err(Errno::EPERM);
        }
        state.begin()?;
        let tx = state.tx.as_mut().ok_or(Errno::EIO)?;
        let inode = ops::setattr(tx, &mut state.staged, id, change, now())
            .map_err(|e| Errno::from_i32(e.errno()))?;
        state.touched.insert(id.0);
        self.changed(state)?;
        Ok(inode)
    }

    /// Whether `id` was created by this mount, committed or staged.
    pub fn session_made(&self, id: InodeId) -> bool {
        self.lock().session_made(id)
    }

    /// Records a handle opened for writing; `EPERM` on anything this mount did not create.
    pub fn open_for_write(&self, id: InodeId) -> Result<(), Errno> {
        let mut state = self.lock();
        state.writable()?;
        if !state.session_made(id) {
            return Err(Errno::EPERM);
        }
        *state.writing.entry(id.0).or_default() += 1;
        Ok(())
    }

    pub fn release(&self, id: InodeId) {
        let mut state = self.lock();
        if let Some(n) = state.writing.get_mut(&id.0) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                state.writing.remove(&id.0);
            }
        }
    }

    /// `fsync` and `fsyncdir`: commits whatever is staged and returns once it is durable.
    pub fn sync(&self) -> Result<(), Errno> {
        let mut state = self.lock();
        if state.failed.is_some() && state.tx.is_none() {
            return Err(Errno::EIO);
        }
        self.commit(&mut state)
    }

    /// The timer: commits when the open transaction is old enough or writing went idle.
    pub fn tick(&self) {
        let mut state = self.lock();
        let due = |at: Option<Instant>, after| at.is_some_and(|t| t.elapsed() >= after);
        if state.tx.is_some()
            && (due(state.first_change, AFTER_FIRST_CHANGE) || due(state.last_change, AFTER_IDLE))
        {
            let _ = self.commit(&mut state);
        }
    }

    /// The last commit and the clean unmount: commits what is staged and writes block 0.
    /// Later calls do nothing.
    pub fn close(&self) -> Result<(), String> {
        let mut state = self.lock();
        if state.closed {
            return Ok(());
        }
        let committed = self.commit(&mut state);
        state.closed = true;
        if state.failed.is_none() {
            state.session.close_clean().map_err(|e| e.to_string())?;
            info!("committed and closed the image cleanly");
        }
        committed.map_err(|_| state.failed.clone().unwrap_or_default())
    }

    /// Free blocks as `statfs` counts them, with the open transaction's allocations.
    pub fn free_blocks(&self) -> Option<u64> {
        self.lock().tx.as_ref().map(Txn::available)
    }

    /// Notes a change: the timer's clocks, and a commit at once past the size bound.
    fn changed(&self, state: &mut State) -> Result<(), Errno> {
        let now = Instant::now();
        state.first_change.get_or_insert(now);
        state.last_change = Some(now);
        let staged = state
            .tx
            .as_ref()
            .map_or(0, |tx| tx.catalog().changed_nodes().count());
        let block = state.session.committed().block_size() as usize;
        if staged.saturating_mul(block) > MAX_STAGED_BYTES {
            self.commit(state)?;
        }
        Ok(())
    }

    /// Commits the open transaction, if it has changes. A failure makes the mount
    /// read-only: what was staged is lost, and every later write answers `EROFS`.
    fn commit(&self, state: &mut State) -> Result<(), Errno> {
        let Some(tx) = state.tx.take() else {
            return Ok(());
        };
        state.first_change = None;
        state.last_change = None;
        if tx.is_empty() {
            return Ok(());
        }
        let now = now();
        let result = state
            .session
            .prepare(tx, now)
            .and_then(|prepared| state.session.commit(prepared, &state.staged, &[]));
        let staged = std::mem::take(&mut state.staged);
        match result {
            Ok(report) => {
                state.created.extend(&staged);
                match open_volume(&state.session, self.sizes) {
                    Ok(volume) => {
                        if let Ok(mut reader) = self.reader.write() {
                            *reader = Arc::new(volume);
                        }
                    }
                    Err(err) => fail(state, format!("cannot reopen the volume: {err}")),
                }
                state.touched.clear();
                log::debug!("committed checkpoint {}", report.xid);
                Ok(())
            }
            Err(err) => {
                state.touched.clear();
                fail(state, commit_failure(&err));
                Err(Errno::EIO)
            }
        }
    }
}

impl State {
    /// Begins a transaction if none is open.
    fn begin(&mut self) -> Result<(), Errno> {
        self.writable()?;
        if self.tx.is_none() {
            match self.session.begin() {
                Ok(tx) => self.tx = Some(tx),
                Err(err) => {
                    fail(self, format!("cannot begin a transaction: {err}"));
                    return Err(Errno::EROFS);
                }
            }
        }
        Ok(())
    }

    fn session_made(&self, id: InodeId) -> bool {
        self.created.contains(id) || self.staged.iter().any(|c| c.inode.id == id)
    }

    fn writable(&self) -> Result<(), Errno> {
        if self.failed.is_some() || self.closed {
            Err(Errno::EROFS)
        } else {
            Ok(())
        }
    }
}

/// Makes the mount read-only, with `why` logged and kept for `failure`.
fn fail(state: &mut State, why: String) {
    warn!("the mount is now read-only: {why}");
    eprintln!("russet: the mount is now read-only: {why}");
    state.failed = Some(why);
}

/// What a failed commit tells the user. At the main free queue's bound or the
/// free-space floor, one mount on macOS releases the queue and writing can resume.
fn commit_failure(err: &russet_write::commit::Error) -> String {
    let text = err.to_string();
    if text.contains("main free queue") || text.contains("below the floor") {
        format!(
            "{text}. Mount the volume on a Mac once, which releases the blocks queued for \
             freeing; writing can then resume"
        )
    } else {
        format!("the commit failed: {text}")
    }
}

fn open_volume(
    session: &Session<FileDevice<ReadWrite>>,
    sizes: CacheSizes,
) -> Result<Volume, String> {
    let container = Arc::clone(session.committed());
    let info = container
        .volumes()
        .map_err(|e| e.to_string())?
        .into_iter()
        .next()
        .ok_or("the container has no volume")?;
    Volume::open_sized(container, &info, None, None, sizes).map_err(|e| e.to_string())
}

fn now() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
}

/// The entry `name` in `dir` in the transaction's catalog, compared as the volume
/// compares names.
fn lookup(tx: &Txn, dir: InodeId, name: &[u8]) -> Result<Option<DirEntry>, Errno> {
    let rule = tx.name_rule();
    let len = u16::try_from(name.len().saturating_add(1)).map_err(|_| Errno::ENAMETOOLONG)?;
    let mut from = key_header(dir.0, TYPE_DIR_REC).to_vec();
    let wanted = if rule.hashed() {
        let Some(canonical) = rule.canonical(name) else {
            return Ok(None);
        };
        from.extend_from_slice(&(hash(&canonical) << 10).to_le_bytes());
        Some((hash(&canonical), canonical))
    } else {
        from.extend_from_slice(&len.to_le_bytes());
        from.extend_from_slice(name);
        from.push(0);
        None
    };
    let mut found = None;
    let mut bad = false;
    tx.catalog()
        .scan(&from, |record| {
            if !matches!(split_key(&record.key), Some((id, TYPE_DIR_REC, _)) if id == dir.0) {
                return false;
            }
            let Ok(Some(key)) = DrecKey::parse(&record.key, rule, 0) else {
                bad = true;
                return false;
            };
            let matched = match &wanted {
                Some((h, canonical)) => {
                    if key.field >> 10 != *h {
                        return false;
                    }
                    rule.canonical(key.name).as_ref() == Some(canonical)
                }
                None => {
                    if key.name != name {
                        return false;
                    }
                    true
                }
            };
            if matched {
                found = record
                    .value
                    .as_deref()
                    .map(|v| decode_drec(key.name, v, 0).map_err(|_| Errno::EIO));
            }
            !matched
        })
        .map_err(|_| Errno::EIO)?;
    if bad {
        return Err(Errno::EIO);
    }
    found.transpose()
}

/// Inode `id` from the transaction's catalog.
fn inode(tx: &Txn, id: InodeId) -> Result<Option<Inode>, Errno> {
    let record = tx
        .catalog()
        .get(&key_header(id.0, TYPE_INODE))
        .map_err(|_| Errno::EIO)?;
    record
        .and_then(|r| r.value)
        .map(|v| decode_inode(id, &v, 0).map_err(|_| Errno::EIO))
        .transpose()
}

/// The target of symlink `id` from the transaction's catalog.
fn read_link(tx: &Txn, id: InodeId) -> Result<Vec<u8>, Errno> {
    let len = u16::try_from(SYMLINK_EA_NAME.len().saturating_add(1)).map_err(|_| Errno::EIO)?;
    let mut key = key_header(id.0, TYPE_XATTR).to_vec();
    key.extend_from_slice(&len.to_le_bytes());
    key.extend_from_slice(SYMLINK_EA_NAME);
    key.push(0);
    let value = tx
        .catalog()
        .get(&key)
        .map_err(|_| Errno::EIO)?
        .and_then(|r| r.value)
        .ok_or(Errno::EINVAL)?;
    let (head, data) = XattrVal::ref_from_prefix(&value).map_err(|_| Errno::EIO)?;
    if head.flags.get() & XATTR_DATA_EMBEDDED == 0 {
        return Err(Errno::EIO);
    }
    let data = data
        .get(..usize::from(head.xdata_len.get()))
        .ok_or(Errno::EIO)?;
    Ok(data.strip_suffix(&[0]).unwrap_or(data).to_vec())
}
