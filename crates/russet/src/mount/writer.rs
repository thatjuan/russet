//! The writable side of a read-write mount (WRITE-DESIGN.md "The FUSE server" and "When
//! a commit happens"): one transaction at a time behind one lock, the commits, and the
//! view of what the open transaction has staged.
//!
//! Reads go to the committed volume in parallel, except for the inodes the open
//! transaction has touched (each new inode and its parent), which are answered from the
//! transaction's catalog, listings of touched directories included, so that a file just
//! created is visible at once. A commit refreshes the committed volume.
//!
//! Commits are group commits: a caller of `fsync` commits everything staged, and the
//! callers that wait on the lock meanwhile find nothing left to do. The timer thread
//! commits five seconds after the first uncommitted change and one second after writing
//! goes idle, and a transaction whose staged nodes pass 16 MiB commits at once.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fuser::{Errno, INodeNo, Notifier};
use log::{info, warn};
use russet_core::catalog::{DrecKey, decode_drec, decode_inode, key_header, split_key};
use russet_core::check::Created;
use russet_core::device::ReadWrite;
use russet_core::ondisk::catalog::{PRIV_DIR_INO_NUM, SYMLINK_EA_NAME, TYPE_DIR_REC, TYPE_INODE};
use russet_core::{
    BlockDevice, CacheSizes, DirCursor, DirEntry, FileDevice, FileKind, Inode, InodeId, Volume,
    VolumeKey, WritableDevice,
};
use russet_write::commit::{DeviceJournal, Options, Session};
use russet_write::ops::{self, AttrChange, RenameOptions, SessionCreated, XattrChange};
use russet_write::txn::Txn;

/// The root's FUSE node and its inode on disk.
const ROOT_NODE: u64 = 1;
const ROOT_INODE: u64 = 2;
/// A commit this long after the first uncommitted change.
const AFTER_FIRST_CHANGE: Duration = Duration::from_secs(5);
/// A commit this long after the last change, once writing goes idle.
const AFTER_IDLE: Duration = Duration::from_secs(1);
/// A commit as soon as the staged catalog nodes pass this size.
const MAX_STAGED_BYTES: usize = 16 << 20;
/// The most entries one staged listing returns; the kernel asks again for more.
const MAX_LISTED: usize = 1024;
/// How often the timer thread looks.
pub const TICK: Duration = Duration::from_millis(200);
/// Writes that reached the commit-and-retry fallback for space or queue room.
pub(super) static WRITE_ROOM_RETRIES: AtomicU64 = AtomicU64::new(0);

/// What a creation makes.
pub enum Kind<'a> {
    File {
        mode: u16,
        writing: bool,
    },
    Dir {
        mode: u16,
    },
    Symlink {
        target: &'a [u8],
    },
    /// A FIFO, socket or device node.
    Node {
        node: ops::SpecialNode,
        mode: u16,
    },
}

#[derive(Default)]
struct OpenHandles {
    readers: u32,
    writers: u32,
    /// The attributes of an open directory displaced by rename.
    detached_directory: Option<Box<Inode>>,
}

impl OpenHandles {
    fn count(&mut self, writing: bool) -> &mut u32 {
        if writing {
            &mut self.writers
        } else {
            &mut self.readers
        }
    }

    fn is_empty(&self) -> bool {
        self.readers == 0 && self.writers == 0
    }
}

pub struct Writer {
    state: Mutex<State>,
    reader: RwLock<Arc<Volume>>,
    sizes: CacheSizes,
    /// Tells the kernel to forget what a failed commit lost.
    notifier: Mutex<Option<Notifier>>,
    fatal_log: Option<UnixDatagram>,
}

pub enum Rollback {
    Image(PathBuf),
    Block(DeviceJournal),
}

/// The writer owns the file descriptors. The commit session and its readers borrow
/// them, so destroy can release them while their cached volumes are still alive.
struct MountDevice {
    file: Weak<FileDevice<ReadWrite>>,
    len: u64,
    /// The first I/O failure of a block device, including a read during a write.
    failed: Option<OnceLock<String>>,
}

impl MountDevice {
    fn run(
        &self,
        operation: &str,
        op: impl FnOnce(&FileDevice<ReadWrite>) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.failure().is_some() {
            return Err(io::Error::other("the block device failed earlier"));
        }
        let file = self
            .file
            .upgrade()
            .ok_or_else(|| io::Error::other("the mount has closed the device"))?;
        op(&file).inspect_err(|err| {
            if let Some(failed) = &self.failed {
                failed.get_or_init(|| format!("{operation}: {err}"));
            }
        })
    }

    fn failure(&self) -> Option<&String> {
        self.failed.as_ref().and_then(OnceLock::get)
    }
}

impl BlockDevice for MountDevice {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.run("reading the block device", |file| file.read_at(offset, buf))
    }
}

impl WritableDevice for MountDevice {
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.run("writing the block device", |file| {
            file.write_at(offset, buf)
        })
    }

    fn flush(&self) -> io::Result<()> {
        self.run("flushing the block device", FileDevice::flush)
    }
}

struct State {
    device: Option<Arc<FileDevice<ReadWrite>>>,
    io: Arc<MountDevice>,
    journal_lock: Option<DeviceJournal>,
    session: Session<MountDevice>,
    tx: Option<Txn>,
    staged: Vec<Created>,
    /// Inodes the open transaction has touched: answered from it, not the volume.
    touched: HashSet<u64>,
    /// Names that must be forgotten if the transaction fails to commit.
    names: HashSet<(InodeId, Vec<u8>)>,
    created: SessionCreated,
    first_change: Option<Instant>,
    last_change: Option<Instant>,
    /// Open file and directory handles, by inode.
    handles: HashMap<InodeId, OpenHandles>,
    /// Files retained in the APFS private directory after unlink or replacement.
    unlinked: HashSet<InodeId>,
    /// Whether ownership changes and new files store the caller's ids (`--owner=disk`);
    /// otherwise owners stay as they are on disk and new files get 99.
    store_owner: bool,
    /// Why the mount went read-only, once it has.
    failed: Option<String>,
    /// Whether a failure lost staged changes; stopping at the queue's bound loses none.
    lost: bool,
    closed: Option<Result<(), String>>,
}

impl Writer {
    /// The writer of a read-write mount on `device`; `key` is the volume key of an
    /// unlocked encrypted volume.
    pub fn new(
        device: Arc<FileDevice<ReadWrite>>,
        rollback: Rollback,
        key: Option<VolumeKey>,
        sizes: CacheSizes,
        detached: bool,
        store_owner: bool,
    ) -> Result<Self, String> {
        let (rollback, journal_lock) = match rollback {
            Rollback::Image(path) => (path, None),
            Rollback::Block(journal) => (journal.path().to_owned(), Some(journal)),
        };
        let device_mount = journal_lock.is_some();
        // Connect before Landlock and avoid blocking the server on the system log.
        let fatal_log = (device_mount && detached)
            .then(|| {
                let socket = UnixDatagram::unbound().ok()?;
                socket.set_nonblocking(true).ok()?;
                socket.connect("/dev/log").ok()?;
                Some(socket)
            })
            .flatten();
        let io = Arc::new(MountDevice {
            file: Arc::downgrade(&device),
            len: device.len(),
            failed: device_mount.then(OnceLock::new),
        });
        let mut session =
            Session::with_rollback_keyed(Arc::clone(&io), rollback, Options::default(), key)
                .map_err(|e| e.to_string())?;
        session.start_rollback().map_err(|e| e.to_string())?;
        let reader = open_volume(&session, sizes)?;
        Ok(Self {
            state: Mutex::new(State {
                device: Some(device),
                io,
                journal_lock,
                session,
                tx: None,
                staged: Vec::new(),
                touched: HashSet::new(),
                names: HashSet::new(),
                created: SessionCreated::default(),
                first_change: None,
                last_change: None,
                handles: HashMap::new(),
                unlinked: HashSet::new(),
                store_owner,
                failed: None,
                lost: false,
                closed: None,
            }),
            reader: RwLock::new(Arc::new(reader)),
            sizes,
            notifier: Mutex::new(None),
            fatal_log,
        })
    }

    pub fn io_failed(&self) -> bool {
        self.lock().io.failure().is_some()
    }

    pub fn keep_stderr(&self) -> bool {
        self.lock().io.failed.is_some() && self.fatal_log.is_none()
    }

    /// The mount's notifier, once the FUSE session exists.
    pub fn set_notifier(&self, notifier: Notifier) {
        if let Ok(mut slot) = self.notifier.lock() {
            *slot = Some(notifier);
        }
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
        Some(
            match ops::lookup_entry(tx, dir, name.as_bytes()).map_err(op_errno) {
                Ok(Some(entry)) => self
                    .inode_in_tx(tx, entry.id)
                    .and_then(|i| i.ok_or(Errno::EIO))
                    .map(|i| Some((entry, i))),
                Ok(None) => Ok(None),
                Err(err) => Err(err),
            },
        )
    }

    /// The inode `id` from the open transaction, or from a retained directory handle.
    pub fn staged_inode(&self, id: InodeId) -> Option<Result<Inode, Errno>> {
        let state = self.lock();
        if let Some(directory) = state
            .handles
            .get(&id)
            .and_then(|handles| handles.detached_directory.as_deref())
        {
            return Some(Ok(directory.clone()));
        }
        let tx = state
            .tx
            .as_ref()
            .filter(|_| state.touched.contains(&id.0))?;
        Some(
            self.inode_in_tx(tx, id)
                .and_then(|i| i.ok_or(Errno::ENOENT)),
        )
    }

    fn inode_in_tx(&self, tx: &Txn, id: InodeId) -> Result<Option<Inode>, Errno> {
        use russet_core::ondisk::catalog::UF_COMPRESSED;

        let found = inode(tx, id)?;
        Ok(found.map(|mut staged| {
            // Step C edits the link count on compressed files, leaving their
            // compression attributes and their reader's size calculation intact.
            if staged.bsd_flags & UF_COMPRESSED != 0
                && let Ok(committed) = self.reader().inode(id)
            {
                staged.size = committed.size;
                staged.allocated = committed.allocated;
                staged.compression = committed.compression;
            }
            staged
        }))
    }

    /// Reads data written to `id` since the last commit; `None` when there is none and
    /// the volume has the file's content.
    pub fn read_staged(
        &self,
        id: InodeId,
        offset: u64,
        buf: &mut [u8],
    ) -> Option<Result<usize, Errno>> {
        let state = self.lock();
        let tx = state.tx.as_ref()?;
        ops::read_staged(&state.session, tx, id, offset, buf)
            .map_err(op_errno)
            .transpose()
    }

    /// Writes data at the requested offset, using the current EOF when appending.
    /// The data goes to the device now and its records wait for the commit.
    ///
    /// A write reserves, beside its data, room for what the open transaction's metadata
    /// may cost at the commit, which grows with the transaction. When that refuses the
    /// write at the floor or the main free queue's bound, the transaction is committed
    /// and the write tried once more in a new one; only then is the refusal `ENOSPC`.
    pub fn write(&self, id: InodeId, offset: Option<u64>, data: &[u8]) -> Result<usize, Errno> {
        let mut state = self.lock();
        let state = &mut *state;
        let written = match state.write(id, offset, data)? {
            Err(err)
                if refused_for_room(&err) && state.tx.as_ref().is_some_and(|tx| !tx.is_empty()) =>
            {
                WRITE_ROOM_RETRIES.fetch_add(1, Ordering::Relaxed);
                log::debug!("committing for a write refused for room: {err}");
                self.commit(state)?;
                self.measure_room(state);
                state.write(id, offset, data)?
            }
            other => other,
        }
        .map_err(|err| state.data_error(err))?;
        state.touched.insert(id.0);
        self.changed(state)?;
        Ok(written)
    }

    /// The target of symlink `id`, when the open transaction has touched it.
    pub fn staged_link(&self, id: InodeId) -> Option<Result<Vec<u8>, Errno>> {
        let state = self.lock();
        let tx = state
            .tx
            .as_ref()
            .filter(|_| state.touched.contains(&id.0))?;
        Some(
            ops::xattr(&state.session, tx, id, SYMLINK_EA_NAME)
                .map_err(op_errno)
                .and_then(|target| {
                    let mut target = target.ok_or(Errno::EINVAL)?;
                    if target.last() == Some(&0) {
                        target.pop();
                    }
                    Ok(target)
                }),
        )
    }

    /// Up to `MAX_LISTED` entries of `dir` after `after`, from the transaction's catalog,
    /// when the open transaction has touched `dir`; `None` means "list the volume".
    /// Cursors are those `Volume::read_dir` gives, so a listing that a commit interrupts
    /// goes on where it was.
    pub fn staged_listing(
        &self,
        dir: InodeId,
        after: Option<DirCursor>,
    ) -> Option<Result<Vec<(DirEntry, DirCursor)>, Errno>> {
        let state = self.lock();
        let tx = state
            .tx
            .as_ref()
            .filter(|_| state.touched.contains(&dir.0))?;
        Some(list(tx, dir, after))
    }

    /// Creates `name` in `parent` for the caller `owner`, when the kernel knows it, and
    /// returns its inode. Under `--owner=disk` it stores the caller's ids; otherwise
    /// macOS's unknown owner, 99.
    pub fn create(
        &self,
        parent: InodeId,
        name: &OsStr,
        kind: Kind<'_>,
        owner: Option<(u32, u32)>,
    ) -> Result<Inode, Errno> {
        let mut state = self.lock();
        let now = now();
        let state = &mut *state;
        state.begin()?;
        let tx = state.tx.as_mut().ok_or(Errno::EIO)?;
        let name = name.as_bytes();
        let staged = &mut state.staged;
        let made = match kind {
            Kind::File { mode, .. } => ops::create(tx, staged, parent, name, mode, now),
            Kind::Dir { mode } => ops::mkdir(tx, staged, parent, name, mode, now),
            Kind::Symlink { target } => ops::symlink(tx, staged, parent, name, target, now),
            Kind::Node { node, mode } => ops::mknod(tx, staged, parent, name, node, mode, now),
        };
        let id = made.map_err(op_errno)?;
        if state.store_owner
            && let Some((uid, gid)) = owner
        {
            let change = AttrChange {
                uid: Some(uid),
                gid: Some(gid),
                ..AttrChange::default()
            };
            ops::setattr(tx, &mut state.staged, id, change, now).map_err(op_errno)?;
        }
        state.touched.extend([parent.0, id.0]);
        state.names.insert((parent, name.to_vec()));
        let inode = state
            .staged
            .iter()
            .find(|c| c.inode.id == id)
            .map(|c| c.inode.clone())
            .ok_or(Errno::EIO)?;
        self.changed(state)?;
        if let Kind::File { writing, .. } = kind {
            state.count_open(id, writing)?;
        }
        Ok(inode)
    }

    /// Resizes eligible files and changes their mode, times and, under `--owner=disk`,
    /// ownership. Otherwise an ownership change is accepted and the stored ids kept.
    pub fn setattr(
        &self,
        id: InodeId,
        size: Option<u64>,
        mut change: AttrChange,
    ) -> Result<Inode, Errno> {
        let mut state = self.lock();
        let state = &mut *state;
        state.writable()?;
        if !state.store_owner {
            change.uid = None;
            change.gid = None;
        }
        let now = now();
        if let Some(size) = size {
            let resized = match state.resize(id, size, now)? {
                Err(err)
                    if refused_for_room(&err)
                        && state.tx.as_ref().is_some_and(|tx| !tx.is_empty()) =>
                {
                    self.commit(state)?;
                    self.measure_room(state);
                    state.resize(id, size, now)?
                }
                other => other,
            };
            resized.map_err(|err| state.data_error(err))?;
        }
        state.begin()?;
        let tx = state.tx.as_mut().ok_or(Errno::EIO)?;
        let inode = if change == AttrChange::default() {
            inode(tx, id)?.ok_or(Errno::ENOENT)?
        } else {
            ops::setattr(tx, &mut state.staged, id, change, now).map_err(op_errno)?
        };
        state.touched.insert(id.0);
        self.changed(state)?;
        Ok(inode)
    }

    pub fn rename(
        &self,
        old_parent: InodeId,
        old_name: &OsStr,
        new_parent: InodeId,
        new_name: &OsStr,
        no_replace: bool,
    ) -> Result<(), Errno> {
        let mut state = self.lock();
        let state = &mut *state;
        state.begin()?;
        let tx = state.tx.as_mut().ok_or(Errno::EIO)?;
        let open_target = if no_replace {
            None
        } else {
            open_entry(tx, &state.handles, new_parent, new_name)?
        };
        let directory = open_target
            .as_ref()
            .filter(|entry| entry.kind == FileKind::Dir)
            .map(|entry| inode(tx, entry.id)?.ok_or(Errno::EIO))
            .transpose()?;
        let now = now();
        let moved = ops::rename(
            &state.session,
            tx,
            &mut state.staged,
            (old_parent, old_name.as_bytes()),
            (new_parent, new_name.as_bytes()),
            RenameOptions {
                no_replace,
                keep_target: open_target.is_some() && directory.is_none(),
            },
            now,
        )
        .map_err(op_errno)?;
        if let Some(moved) = moved {
            state
                .touched
                .extend([old_parent.0, new_parent.0, moved.inode.0]);
            state.touched.extend(moved.replaced.map(|id| id.0));
            if let Some(mut directory) = directory
                && moved.replaced == Some(directory.id)
                && let Some(handles) = state.handles.get_mut(&directory.id)
            {
                directory.nlink = 0;
                directory.ctime_ns = i64::try_from(now).unwrap_or(i64::MAX);
                handles.detached_directory = Some(Box::new(directory));
            }
            if moved.retained
                && let Some(id) = moved.replaced
            {
                state.unlinked.insert(id);
                state.touched.insert(PRIV_DIR_INO_NUM);
            }
            state.names.extend([
                (old_parent, old_name.as_bytes().to_vec()),
                (new_parent, new_name.as_bytes().to_vec()),
            ]);
            self.changed(state)?;
        }
        Ok(())
    }

    pub fn remove(&self, parent: InodeId, name: &OsStr, directory: bool) -> Result<(), Errno> {
        let mut state = self.lock();
        let state = &mut *state;
        let unlinked = match state.remove(parent, name, directory)? {
            Err(err)
                if refused_for_room(&err) && state.tx.as_ref().is_some_and(|tx| !tx.is_empty()) =>
            {
                self.commit(state)?;
                state.remove(parent, name, directory)?
            }
            other => other,
        }
        .map_err(op_errno)?;
        let id = unlinked.inode;
        state.touched.extend([parent.0, id.0]);
        if unlinked.retained {
            state.unlinked.insert(id);
            state.touched.insert(PRIV_DIR_INO_NUM);
        }
        state.names.insert((parent, name.as_bytes().to_vec()));
        if unlinked.deferred {
            // Publish the name move and first batch, then finish the delete.
            self.commit(state)?;
            self.reap_with_retry(state, id)?;
            return self.commit(state);
        }
        self.changed(state)
    }

    /// Adds the name `new_name` in `new_parent` for inode `id`.
    pub fn link(&self, id: InodeId, new_parent: InodeId, new_name: &OsStr) -> Result<Inode, Errno> {
        let mut state = self.lock();
        let state = &mut *state;
        state.begin()?;
        let tx = state.tx.as_mut().ok_or(Errno::EIO)?;
        let name = new_name.as_bytes();
        let inode = ops::link(
            &state.session,
            tx,
            &mut state.staged,
            id,
            new_parent,
            name,
            now(),
        )
        .map_err(op_errno)?;
        state.touched.extend([new_parent.0, id.0]);
        state.names.insert((new_parent, name.to_vec()));
        self.changed(state)?;
        Ok(inode)
    }

    pub fn change_xattr(
        &self,
        id: InodeId,
        name: &OsStr,
        change: XattrChange<'_>,
    ) -> Result<(), Errno> {
        let mut state = self.lock();
        let state = &mut *state;
        state.begin()?;
        let tx = state.tx.as_mut().ok_or(Errno::EIO)?;
        ops::change_xattr(
            &mut state.session,
            tx,
            &mut state.staged,
            id,
            name.as_bytes(),
            change,
            now(),
        )
        .map_err(op_errno)?;
        state.touched.insert(id.0);
        self.changed(state)
    }

    /// An attribute of an inode the open transaction has touched, from its catalog and,
    /// for a streamed value, the device; `None` means "ask the volume".
    pub fn staged_xattr(
        &self,
        id: InodeId,
        name: &OsStr,
    ) -> Option<Result<Option<Vec<u8>>, Errno>> {
        let state = self.lock();
        let tx = state
            .tx
            .as_ref()
            .filter(|_| state.touched.contains(&id.0))?;
        Some(ops::xattr(&state.session, tx, id, name.as_bytes()).map_err(op_errno))
    }

    pub fn staged_xattr_names(&self, id: InodeId) -> Option<Result<Vec<Vec<u8>>, Errno>> {
        let state = self.lock();
        let tx = state
            .tx
            .as_ref()
            .filter(|_| state.touched.contains(&id.0))?;
        Some(ops::xattr_names(tx, id).map_err(op_errno))
    }

    /// Reads of existing files also keep the inode alive across unlink.
    pub fn open(&self, id: InodeId, writing: bool) -> Result<(), Errno> {
        let mut state = self.lock();
        if writing {
            state.writable()?;
        }
        if state.touched.contains(&id.0)
            && let Some(tx) = &state.tx
            && inode(tx, id)?.is_none()
        {
            return Err(Errno::ENOENT);
        }
        state.count_open(id, writing)
    }

    pub fn open_directory(&self, id: InodeId) -> Result<(), Errno> {
        let mut state = self.lock();
        let directory = match &state.tx {
            Some(tx) => inode(tx, id)?.ok_or(Errno::ENOENT)?,
            None => self.reader().inode(id).map_err(|err| match err {
                russet_core::Error::NotFound => Errno::ENOENT,
                _ => Errno::EIO,
            })?,
        };
        if directory.kind != FileKind::Dir {
            return Err(Errno::ENOTDIR);
        }
        state.count_open(id, false)
    }

    pub fn release(&self, id: InodeId, writing: bool) {
        let mut state = self.lock();
        if let Some(handles) = state.handles.get_mut(&id) {
            let n = handles.count(writing);
            *n = n.saturating_sub(1);
            if handles.is_empty() {
                state.handles.remove(&id);
                if state.unlinked.contains(&id) {
                    let result = self
                        .reap_with_retry(&mut state, id)
                        .and_then(|()| self.changed(&mut state));
                    if let Err(err) = result {
                        warn!(
                            "cannot reclaim unlinked inode {} on release: {err:?}; a writable macOS mount can recover its private entry",
                            id.0
                        );
                    }
                }
            }
        }
    }

    /// Removes a file waiting in the private directory, committing after each batch of a
    /// large delete (docs/format/large-delete.md); a batch refused for room in a busy
    /// transaction is tried once more after a commit.
    fn reap_with_retry(&self, state: &mut State, id: InodeId) -> Result<(), Errno> {
        loop {
            let step = match state.reap_unlinked(id) {
                Err(Errno::ENOSPC) if state.tx.as_ref().is_some_and(|tx| !tx.is_empty()) => {
                    self.commit(state)?;
                    state.reap_unlinked(id)
                }
                other => other,
            };
            if step? {
                return Ok(());
            }
            self.commit(state)?;
        }
    }

    /// Commits whatever is staged and returns once it is durable.
    pub fn sync(&self) -> Result<(), Errno> {
        let mut state = self.lock();
        // After a failure that lost changes nothing is durable that was not before;
        // stopping at the bound committed everything first.
        if state.lost {
            return Err(Errno::EIO);
        }
        self.commit(&mut state)
    }

    /// The timer: commits when the open transaction is old enough or writing went idle,
    /// unless a file still open for writing has data in it. That file's records wait
    /// for its `release` or `fsync`, so that a program which goes back to patch what it
    /// wrote never meets a committed block of its own.
    pub fn tick(&self) {
        let mut state = self.lock();
        let due = |at: Option<Instant>, after| at.is_some_and(|t| t.elapsed() >= after);
        let Some(tx) = &state.tx else { return };
        let open = state
            .handles
            .iter()
            .any(|(&id, handles)| handles.writers != 0 && ops::staged_data(tx, id).is_some());
        if !open
            && (due(state.first_change, AFTER_FIRST_CHANGE) || due(state.last_change, AFTER_IDLE))
        {
            let _ = self.commit(&mut state);
        }
    }

    /// The last commit and the clean unmount: commits what is staged and writes block 0.
    /// Later calls return the result of the first close.
    pub fn close(&self) -> Result<(), String> {
        let mut state = self.lock();
        if let Some(result) = &state.closed {
            return result.clone();
        }
        let started = Instant::now();
        let result = if state.io.failure().is_some() {
            Ok(())
        } else {
            self.final_commit(&mut state)
        };
        let result = if let Some(err) = state.io.failure() {
            let xid = state.session.committed().xid();
            let message = format!("fatal write error: {err}. Last known durable checkpoint: {xid}");
            if let Some(log) = &self.fatal_log {
                let _ =
                    log.send(format!("<11>russet[{}]: {message}", std::process::id()).as_bytes());
            } else {
                eprintln!("russet: {message}");
            }
            Err(message)
        } else {
            result
        };
        state.closed = Some(result.clone());
        info!("final commit took {:.3} s", started.elapsed().as_secs_f64());
        result
    }

    /// By destroy all FUSE handlers have quiesced. Release the writer's descriptors
    /// before fuser answers FUSE_DESTROY, including if the commit failed.
    pub fn destroy(&self) -> Result<(), String> {
        let result = self.close();
        let mut state = self.lock();
        drop(state.device.take());
        drop(state.journal_lock.take());
        result
    }

    fn final_commit(&self, state: &mut State) -> Result<(), String> {
        // A clean unmount ends all handles, including ones whose release has
        // not reached the server yet.
        let unlinked: Vec<_> = state.unlinked.iter().copied().collect();
        let cleanup = unlinked.into_iter().try_for_each(|id| {
            self.reap_with_retry(state, id).map_err(|err| {
                format!("cannot reclaim unlinked inode {} at unmount: {err:?}", id.0)
            })
        });
        let committed = self.commit(state);
        // A commit refused before it wrote anything, at the main free queue's bound or
        // the floor, leaves the session writable: block 0 still follows the last commit.
        if !state.session.is_read_only() {
            state.session.close_clean().map_err(|e| e.to_string())?;
            info!("closed the container cleanly");
        }
        match (&state.failed, committed) {
            (_, Ok(())) if !state.lost => Ok(()),
            (failed, _) => Err(failed.clone().unwrap_or_default()),
        }
        .and(cleanup)
    }

    /// Free blocks as `statfs` counts them, with the open transaction's allocations.
    pub fn free_blocks(&self) -> Option<u64> {
        self.lock().tx.as_ref().map(Txn::available)
    }

    /// Notes a change: the timer's clocks, and a commit at once past the size bound or
    /// when the next commit would have no room for another operation.
    fn changed(&self, state: &mut State) -> Result<(), Errno> {
        let now = Instant::now();
        state.first_change.get_or_insert(now);
        state.last_change = Some(now);
        let staged = state
            .tx
            .as_ref()
            .map_or(0, |tx| tx.catalog().changed_nodes().count());
        let block = state.session.committed().block_size() as usize;
        if staged.saturating_mul(block) > MAX_STAGED_BYTES || !has_room(state.tx.as_ref()) {
            self.commit(state)?;
            self.measure_room(state);
        }
        Ok(())
    }

    /// After a commit made for room: when even an empty transaction leaves no room for
    /// another operation, the main free queue's bound or the floor is reached, and the
    /// mount goes read-only having committed everything it answered (issue 127).
    fn measure_room(&self, state: &mut State) {
        if state.failed.is_some() {
            return;
        }
        match state.session.begin() {
            Ok(tx) if has_room(Some(&tx)) => state.tx = Some(tx),
            Ok(_) => fail(
                state,
                "the main free queue or the free-space floor leaves no room for another \
                 change. Everything written so far is committed. Mount the volume on a Mac \
                 once, which releases the blocks queued for freeing; writing can then resume"
                    .into(),
            ),
            Err(err) => fail(state, format!("cannot begin a transaction: {err}")),
        }
    }

    /// Commits the open transaction, if it has changes. A failure makes the mount
    /// read-only: what was staged is lost, and every later write answers `EROFS`.
    fn commit(&self, state: &mut State) -> Result<(), Errno> {
        if state.io.failure().is_some() {
            return Err(Errno::EIO);
        }
        let Some(tx) = state.tx.take() else {
            return Ok(());
        };
        state.first_change = None;
        state.last_change = None;
        if tx.is_empty() {
            state.touched.clear();
            state.names.clear();
            return Ok(());
        }
        let now = now();
        let result = state
            .session
            .prepare(tx, now)
            .and_then(|prepared| state.session.commit(prepared, &state.staged, &[]));
        let staged = std::mem::take(&mut state.staged);
        let names = std::mem::take(&mut state.names);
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
                // What was staged is gone: the kernel must forget the names it was told
                // of and the attributes it cached for the touched inodes.
                for &id in &state.touched {
                    if let Some(handles) = state.handles.get_mut(&InodeId(id)) {
                        handles.detached_directory = None;
                    }
                }
                let touched = std::mem::take(&mut state.touched).into_iter().collect();
                self.forget(names.into_iter().collect(), touched);
                state.lost = true;
                fail(state, commit_failure(&err));
                Err(Errno::EIO)
            }
        }
    }
}

impl Writer {
    /// Invalidates `names` and the attributes of `inodes` in the kernel, from a thread
    /// of its own: a notification sent while a request on the same inode is in flight
    /// would wait for it.
    fn forget(&self, names: Vec<(InodeId, Vec<u8>)>, inodes: Vec<u64>) {
        let Some(notifier) = self.notifier.lock().ok().and_then(|n| n.clone()) else {
            return;
        };
        let node = |id: u64| INodeNo(if id == ROOT_INODE { ROOT_NODE } else { id });
        let spawned = std::thread::Builder::new()
            .name("forget".into())
            .spawn(move || {
                for (parent, name) in names {
                    let _ = notifier.inval_entry(node(parent.0), OsStr::from_bytes(&name));
                }
                for id in inodes {
                    let _ = notifier.inval_inode(node(id), 0, 0);
                }
            });
        if let Err(err) = spawned {
            warn!("cannot invalidate the kernel's caches: {err}");
        }
    }
}

impl State {
    fn count_open(&mut self, id: InodeId, writing: bool) -> Result<(), Errno> {
        let n = self.handles.entry(id).or_default().count(writing);
        *n = n.checked_add(1).ok_or(Errno::EMFILE)?;
        Ok(())
    }

    fn remove(
        &mut self,
        parent: InodeId,
        name: &OsStr,
        directory: bool,
    ) -> Result<Result<ops::Unlink, ops::Error>, Errno> {
        self.begin()?;
        let tx = self.tx.as_mut().ok_or(Errno::EIO)?;
        let name_bytes = name.as_bytes();
        let result = if directory {
            ops::rmdir(
                &self.session,
                tx,
                &mut self.staged,
                parent,
                name_bytes,
                now(),
            )
            .map(|inode| ops::Unlink {
                inode,
                retained: false,
                deferred: false,
            })
        } else if open_entry(tx, &self.handles, parent, name)?.is_some() {
            ops::unlink_open(
                &self.session,
                tx,
                &mut self.staged,
                parent,
                name_bytes,
                now(),
            )
        } else {
            ops::unlink(
                &self.session,
                tx,
                &mut self.staged,
                parent,
                name_bytes,
                now(),
            )
        };
        Ok(result)
    }

    /// One step of removing a file waiting in the private directory: `true` once it is
    /// gone, `false` after a batch of a large delete, which the caller commits.
    fn reap_unlinked(&mut self, id: InodeId) -> Result<bool, Errno> {
        self.begin()?;
        let tx = self.tx.as_mut().ok_or(Errno::EIO)?;
        let done =
            ops::reap_unlinked(&self.session, tx, &mut self.staged, id, now()).map_err(op_errno)?;
        if done {
            self.unlinked.remove(&id);
        }
        self.touched.extend([id.0, PRIV_DIR_INO_NUM]);
        Ok(done)
    }

    /// Stages a write in the open transaction, beginning one if none is. The outer
    /// error is the mount's; the inner one is the write's.
    fn write(
        &mut self,
        id: InodeId,
        offset: Option<u64>,
        data: &[u8],
    ) -> Result<Result<usize, ops::Error>, Errno> {
        self.begin()?;
        let tx = self.tx.as_mut().ok_or(Errno::EIO)?;
        let offset = match offset {
            Some(offset) => offset,
            // A compressed file's record holds no data stream; its size is elsewhere.
            None => match ops::compressed_size(tx, id).map_err(op_errno)? {
                Some(size) => size,
                None => inode(tx, id)?.ok_or(Errno::ENOENT)?.size,
            },
        };
        Ok(ops::write(
            &mut self.session,
            tx,
            &mut self.staged,
            id,
            offset,
            data,
            now(),
        ))
    }

    fn resize(
        &mut self,
        id: InodeId,
        size: u64,
        now: u64,
    ) -> Result<Result<(), ops::Error>, Errno> {
        self.begin()?;
        let tx = self.tx.as_mut().ok_or(Errno::EIO)?;
        Ok(ops::truncate(
            &mut self.session,
            tx,
            &mut self.staged,
            id,
            size,
            now,
        ))
    }

    fn data_error(&mut self, err: ops::Error) -> Errno {
        if self.session.is_read_only() {
            self.tx = None;
            self.staged.clear();
            self.touched.clear();
            self.names.clear();
            fail(self, format!("cannot stage file data: {err}"));
        }
        op_errno(err)
    }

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

    fn writable(&self) -> Result<(), Errno> {
        if self.io.failure().is_some() {
            Err(Errno::EIO)
        } else if self.failed.is_some() || self.closed.is_some() {
            Err(Errno::EROFS)
        } else {
            Ok(())
        }
    }
}

/// Whether a commit after one more operation on `tx` would still pass the main free
/// queue's bound and the floor. A projection that fails to read counts as no room.
fn has_room(tx: Option<&Txn>) -> bool {
    tx.is_none_or(|tx| match tx.headroom() {
        Ok(room) => room.fits_another(),
        Err(err) => {
            warn!("cannot project the next commit: {err}");
            false
        }
    })
}

/// Whether an operation was refused by the free-space floor or the main free queue's
/// bound, which a commit of the open transaction may lift.
fn refused_for_room(err: &ops::Error) -> bool {
    use russet_write::alloc::Error as Alloc;
    matches!(
        err,
        ops::Error::DeleteTooLarge
            | ops::Error::Allocation(Alloc::FreeSpaceFloor { .. } | Alloc::MainQueueLimit { .. })
    )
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
    use russet_write::alloc::Error as Alloc;
    use russet_write::commit::Error as Commit;
    use russet_write::txn::Error as Txn;
    let full = matches!(
        err,
        Commit::Allocation(Alloc::MainQueueLimit { .. } | Alloc::FreeSpaceFloor { .. })
            | Commit::Transaction(Txn::Allocation(
                Alloc::MainQueueLimit { .. } | Alloc::FreeSpaceFloor { .. }
            ))
    );
    if full {
        format!(
            "{err}. Mount the volume on a Mac once, which releases the blocks queued for \
             freeing; writing can then resume"
        )
    } else {
        format!("the commit failed: {err}")
    }
}

fn open_volume(session: &Session<MountDevice>, sizes: CacheSizes) -> Result<Volume, String> {
    let container = Arc::clone(session.committed());
    let info = container
        .volumes()
        .map_err(|e| e.to_string())?
        .into_iter()
        .next()
        .ok_or("the container has no volume")?;
    Volume::open_sized(container, &info, session.reader_key(), None, sizes)
        .map_err(|e| e.to_string())
}

fn now() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
}

fn op_errno(err: ops::Error) -> Errno {
    log::debug!("catalog operation refused: {err}");
    Errno::from_i32(err.errno())
}

fn open_entry(
    tx: &Txn,
    handles: &HashMap<InodeId, OpenHandles>,
    dir: InodeId,
    name: &OsStr,
) -> Result<Option<DirEntry>, Errno> {
    if handles.is_empty() {
        return Ok(None);
    }
    Ok(ops::lookup_entry(tx, dir, name.as_bytes())
        .map_err(op_errno)?
        .filter(|entry| handles.contains_key(&entry.id)))
}

/// The entries of `dir` after `after` in the transaction's catalog, with the cursors
/// `Volume::read_dir` gives: on a hashed volume the length-and-hash word and the
/// position among entries with that word, otherwise the position in the directory.
fn list(
    tx: &Txn,
    dir: InodeId,
    after: Option<DirCursor>,
) -> Result<Vec<(DirEntry, DirCursor)>, Errno> {
    let rule = tx.name_rule();
    let after = after.map_or(0, |c| c.0);
    let skip_word = u32::try_from(after >> 16).unwrap_or(u32::MAX);
    let mut from = key_header(dir.0, TYPE_DIR_REC).to_vec();
    if rule.hashed() {
        from.extend_from_slice(&skip_word.to_le_bytes());
    } else {
        from.extend_from_slice(&[0, 0]);
    }
    let (mut word, mut position) = (None, 0u64);
    let mut out = Vec::new();
    let mut bad = false;
    tx.catalog()
        .scan(&from, |record| {
            if !matches!(split_key(&record.key), Some((id, TYPE_DIR_REC, _)) if id == dir.0) {
                return false;
            }
            let (Ok(Some(key)), Some(value)) =
                (DrecKey::parse(&record.key, rule, 0), &record.value)
            else {
                bad = true;
                return false;
            };
            let here = if rule.hashed() {
                position = if word == Some(key.field) {
                    position + 1
                } else {
                    0
                };
                word = Some(key.field);
                let here = (u64::from(key.field) << 16) | position;
                if key.field == skip_word && here <= after {
                    return true;
                }
                here
            } else {
                position += 1;
                if position <= after {
                    return true;
                }
                position
            };
            match decode_drec(key.name, value, 0) {
                Ok(entry) => out.push((entry, DirCursor(here))),
                Err(_) => {
                    bad = true;
                    return false;
                }
            }
            out.len() < MAX_LISTED
        })
        .map_err(|_| Errno::EIO)?;
    if bad {
        return Err(Errno::EIO);
    }
    Ok(out)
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
