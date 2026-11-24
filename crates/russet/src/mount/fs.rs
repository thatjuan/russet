//! The FUSE file system: answers kernel requests from an open `Volume`.
//!
//! The volume never changes, so every answer is cached by the kernel for as long as it
//! allows, and the server keeps no table of nodes: FUSE node 1 is the root (inode 2 on
//! disk), and every other node number is the inode identifier.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fuser::{
    BsdFileFlags, CopyFileRangeFlags, Errno, FileAttr, FileHandle, FileType, Filesystem,
    Generation, INodeNo, InitFlags, KernelConfig, LockOwner, OpenFlags, Owner, RenameFlags,
    ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyDirectoryPlus, ReplyEmpty, ReplyEntry,
    ReplyOpen, ReplyStatfs, ReplyStatx, ReplyWrite, ReplyXattr, Request, StatxAttr,
    StatxAttributes, StatxMask, TimeOrNow, WriteFlags,
};
use log::{debug, warn};
use russet_core::device::AlignedBuf;
use russet_core::{DirCursor, Error, FileKind, Inode, InodeId, Volume};

/// The longest lifetime the kernel accepts for entries and attributes. It converts the
/// seconds to a signed time and clamps large values, so this is the largest safe value.
const FOREVER: Duration = Duration::from_secs(i64::MAX as u64);
/// Requests of up to 1 MiB: `max_pages` 256 and read-ahead to match.
const MAX_REQUEST: u32 = 1 << 20;
const MAX_BACKGROUND: u16 = 64;
const CONGESTION_THRESHOLD: u16 = 48;
/// The capabilities asked for at init, each with the name it is logged under.
/// `FUSE_READDIRPLUS_AUTO` is left out: with it the kernel lists most of a large
/// directory with plain readdir and then looks up each name.
const CAPABILITIES: [(&str, InitFlags); 6] = [
    ("async reads", InitFlags::FUSE_ASYNC_READ),
    (
        "parallel directory operations",
        InitFlags::FUSE_PARALLEL_DIROPS,
    ),
    ("readdirplus", InitFlags::FUSE_DO_READDIRPLUS),
    ("symlink caching", InitFlags::FUSE_CACHE_SYMLINKS),
    ("no-open support", InitFlags::FUSE_NO_OPEN_SUPPORT),
    ("no-opendir support", InitFlags::FUSE_NO_OPENDIR_SUPPORT),
];
const ROOT_NODE: u64 = 1;
/// The root directory's inode on disk.
const ROOT_INODE: u64 = 2;
/// Offsets of `.` and `..` in a listing; entries come after, at their cursor plus this.
const DOT_ENTRIES: u64 = 2;
/// At most this many lines a second about corrupt or unreadable objects.
const LOG_LINES_PER_SECOND: u32 = 10;

thread_local! {
    /// Each worker thread's read buffer, grown to the largest request it has served.
    static READ_BUF: RefCell<AlignedBuf> = RefCell::new(AlignedBuf::zeroed(0));
}

/// The file system served over FUSE.
pub struct RussetFs {
    volume: Arc<Volume>,
    /// The owner every inode is reported with; `None` reports the stored owner.
    owner: Option<(u32, u32)>,
    block_size: u32,
    log: Arc<RateLimitedLog>,
    /// Where reads go when the transport serves each queue from one thread.
    reads: Option<ReadPool>,
}

/// Requests served, logged on `SIGUSR1` for the cache test in `tests/mount/run.sh`.
/// Attribute requests are counted apart: the kernel never caches attributes, and
/// `ls -l` asks for each file's list.
pub static REQUESTS: AtomicU64 = AtomicU64::new(0);
pub static XATTR_REQUESTS: AtomicU64 = AtomicU64::new(0);
/// Read requests and the bytes they asked for, to check the size the kernel sends.
pub static READS: AtomicU64 = AtomicU64::new(0);
pub static READ_BYTES: AtomicU64 = AtomicU64::new(0);

impl RussetFs {
    /// `read_threads` hands reads to a pool of that many threads, so that a transport
    /// whose queue thread waits on each request can keep several in flight.
    pub fn new(
        volume: Arc<Volume>,
        owner: Option<(u32, u32)>,
        block_size: u32,
        read_threads: Option<usize>,
    ) -> Self {
        Self {
            volume,
            owner,
            block_size,
            log: Arc::default(),
            reads: read_threads.map(ReadPool::new),
        }
    }

    fn count(&self) {
        REQUESTS.fetch_add(1, Ordering::Relaxed);
    }

    fn errno(&self, err: &Error) -> Errno {
        errno(&self.log, err)
    }

    /// The attributes of `inode` as the kernel sees them.
    fn attr(&self, inode: &Inode) -> Result<FileAttr, Error> {
        // A symlink's size is its target's length; the target is an attribute.
        let size = match inode.kind {
            FileKind::Symlink => self.volume.read_link(inode.id)?.len() as u64,
            _ => inode.size,
        };
        let (uid, gid) = self.owner.unwrap_or((inode.uid, inode.gid));
        Ok(FileAttr {
            ino: INodeNo(inode.id.0),
            size,
            blocks: inode.allocated / 512,
            atime: time(inode.atime_ns),
            mtime: time(inode.mtime_ns),
            ctime: time(inode.ctime_ns),
            crtime: time(inode.crtime_ns),
            kind: file_type(inode.kind),
            perm: inode.mode & 0o7777,
            // The kernel counts subdirectories itself; 1 tells tools like find not to.
            nlink: if inode.kind == FileKind::Dir {
                1
            } else {
                inode.nlink
            },
            uid,
            gid,
            rdev: inode.rdev.unwrap_or(0),
            blksize: self.block_size,
            flags: 0,
        })
    }

    fn inode_attr(&self, id: InodeId) -> Result<FileAttr, Error> {
        self.attr(&self.volume.inode(id)?)
    }

    /// The directory that holds `dir`; the root is its own parent.
    fn parent(&self, dir: InodeId) -> Result<InodeId, Error> {
        if dir == self.volume.root() {
            return Ok(dir);
        }
        Ok(self.volume.inode(dir)?.parent)
    }

    /// The cursor to resume a listing at, from a request offset (0, 1 and 2 are the
    /// start, after `.` and after `..`).
    fn cursor(offset: u64) -> Option<DirCursor> {
        offset
            .checked_sub(DOT_ENTRIES)
            .filter(|&c| c > 0)
            .map(DirCursor)
    }
}

/// Logs `err` within the rate limit and returns the errno for it.
fn errno(log: &RateLimitedLog, err: &Error) -> Errno {
    match err {
        Error::NotFound => return Errno::ENOENT,
        Error::Corrupt { block, .. } => log.corrupt(*block, err),
        Error::Io(_) => log.line(err),
        _ => {}
    }
    Errno::EIO
}

/// Answers a read into the calling thread's buffer.
fn read(
    volume: &Volume,
    log: &RateLimitedLog,
    ino: INodeNo,
    offset: u64,
    size: u32,
    reply: ReplyData,
) {
    READ_BUF.with_borrow_mut(|buf| {
        let size = size as usize;
        if buf.len() < size {
            *buf = AlignedBuf::zeroed(size);
        }
        let buf = &mut buf[..size];
        match volume.read(inode_id(ino), offset, buf) {
            Ok(n) => reply.data(&buf[..n]),
            Err(err) => reply.error(errno(log, &err)),
        }
    });
}

type Job = Box<dyn FnOnce() + Send>;

/// Threads that run jobs from one shared queue.
struct ReadPool {
    jobs: Mutex<Sender<Job>>,
}

impl ReadPool {
    fn new(threads: usize) -> Self {
        let (jobs, queue) = std::sync::mpsc::channel::<Job>();
        let queue = Arc::new(Mutex::new(queue));
        for i in 0..threads {
            let queue: Arc<Mutex<Receiver<Job>>> = Arc::clone(&queue);
            let spawned = std::thread::Builder::new()
                .name(format!("read-{i}"))
                .spawn(move || {
                    loop {
                        let job = match queue.lock() {
                            Ok(queue) => queue.recv(),
                            Err(_) => return,
                        };
                        match job {
                            Ok(job) => job(),
                            Err(_) => return,
                        }
                    }
                });
            if let Err(err) = spawned {
                warn!("cannot start read thread {i}: {err}");
            }
        }
        Self {
            jobs: Mutex::new(jobs),
        }
    }

    /// Runs `job` on the pool, or here if the pool has gone.
    fn run(&self, job: Job) {
        let job = match self.jobs.lock() {
            Ok(jobs) => match jobs.send(job) {
                Ok(()) => return,
                Err(failed) => failed.0,
            },
            Err(_) => job,
        };
        job();
    }
}

/// The on-disk inode a FUSE node stands for.
fn inode_id(node: INodeNo) -> InodeId {
    match node.0 {
        ROOT_NODE => InodeId(ROOT_INODE),
        id => InodeId(id),
    }
}

/// The FUSE node of an on-disk inode.
fn node(id: InodeId) -> INodeNo {
    match id.0 {
        ROOT_INODE => INodeNo(ROOT_NODE),
        id => INodeNo(id),
    }
}

/// Whether a directory entry may name `id`: never the root or the reserved inode 1,
/// which would alias node 1.
fn valid_child(id: InodeId) -> bool {
    id.0 > ROOT_INODE
}

fn time(ns: i64) -> SystemTime {
    let since = Duration::from_nanos(ns.unsigned_abs());
    let t = if ns >= 0 {
        UNIX_EPOCH.checked_add(since)
    } else {
        UNIX_EPOCH.checked_sub(since)
    };
    t.unwrap_or(UNIX_EPOCH)
}

fn file_type(kind: FileKind) -> FileType {
    match kind {
        FileKind::File => FileType::RegularFile,
        FileKind::Dir => FileType::Directory,
        FileKind::Symlink => FileType::Symlink,
        FileKind::Fifo => FileType::NamedPipe,
        FileKind::Socket => FileType::Socket,
        FileKind::CharDev => FileType::CharDevice,
        FileKind::BlockDev => FileType::BlockDevice,
    }
}

/// The attributes of a negative entry: node 0 tells the kernel the name does not exist.
fn missing() -> FileAttr {
    FileAttr {
        ino: INodeNo(0),
        size: 0,
        blocks: 0,
        atime: UNIX_EPOCH,
        mtime: UNIX_EPOCH,
        ctime: UNIX_EPOCH,
        crtime: UNIX_EPOCH,
        kind: FileType::RegularFile,
        perm: 0,
        nlink: 0,
        uid: 0,
        gid: 0,
        rdev: 0,
        blksize: 0,
        flags: 0,
    }
}

/// Answers an attribute request with the size-probe convention: size 0 asks for the
/// length, and a buffer too small for `value` is `ERANGE`.
fn reply_sized(reply: ReplyXattr, size: u32, value: &[u8]) {
    match u32::try_from(value.len()) {
        Ok(len) if size == 0 => reply.size(len),
        Ok(len) if len <= size => reply.data(value),
        Ok(_) => reply.error(Errno::ERANGE),
        Err(_) => reply.error(Errno::E2BIG),
    }
}

impl Filesystem for RussetFs {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        for (name, flag) in CAPABILITIES {
            match config.add_capabilities(flag) {
                Ok(()) => debug!("kernel accepted {name}"),
                Err(_) => warn!("kernel does not offer {name}"),
            }
        }
        let negotiated = |what: &str, result: Result<_, u32>, wanted: u32| match result {
            Ok(_) => debug!("{what} {wanted}"),
            Err(nearest) => debug!("{what} {nearest}: the kernel refused {wanted}"),
        };
        // `max_pages` follows the larger of these two.
        negotiated(
            "max_readahead",
            config.set_max_readahead(MAX_REQUEST),
            MAX_REQUEST,
        );
        negotiated("max_write", config.set_max_write(MAX_REQUEST), MAX_REQUEST);
        let background = config.set_max_background(MAX_BACKGROUND);
        negotiated(
            "max_background",
            background.map(u32::from).map_err(u32::from),
            MAX_BACKGROUND.into(),
        );
        let congestion = config.set_congestion_threshold(CONGESTION_THRESHOLD);
        negotiated(
            "congestion_threshold",
            congestion.map(u32::from).map_err(u32::from),
            CONGESTION_THRESHOLD.into(),
        );
        // The kernel caps max_pages at this limit.
        if let Ok(limit) = std::fs::read_to_string("/proc/sys/fs/fuse/max_pages_limit") {
            debug!("max_pages_limit {}", limit.trim());
        }
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        self.count();
        let found = self
            .volume
            .lookup(inode_id(parent), name.as_bytes())
            .and_then(|entry| match entry {
                Some(entry) if valid_child(entry.id) => self.inode_attr(entry.id).map(Some),
                Some(entry) => Err(Error::Corrupt {
                    what: "directory entry naming the root",
                    block: entry.id.0,
                }),
                None => Ok(None),
            });
        match found {
            Ok(Some(attr)) => reply.entry(&FOREVER, &attr, Generation(0)),
            // Cached like any entry, so the kernel does not ask again.
            Ok(None) => reply.entry(&FOREVER, &missing(), Generation(0)),
            Err(err) => reply.error(self.errno(&err)),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        self.count();
        match self.inode_attr(inode_id(ino)) {
            Ok(attr) => reply.attr(&FOREVER, &attr),
            Err(err) => reply.error(self.errno(&err)),
        }
    }

    fn statx(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: Option<FileHandle>,
        _flags: u32,
        _mask: StatxMask,
        reply: ReplyStatx,
    ) {
        self.count();
        let found = self
            .volume
            .inode(inode_id(ino))
            .and_then(|inode| Ok((self.attr(&inode)?, inode.crtime_ns)));
        match found {
            Ok((attr, crtime)) => reply.statx(
                &FOREVER,
                &StatxAttr {
                    attr,
                    btime: Some(time(crtime)),
                    attributes: StatxAttributes::empty(),
                    attributes_mask: StatxAttributes::empty(),
                },
            ),
            Err(err) => reply.error(self.errno(&err)),
        }
    }

    /// Unanswered, so the kernel stops sending opens and releases and keeps file pages
    /// across opens.
    fn open(&self, _req: &Request, _ino: INodeNo, _: OpenFlags, _: bool, reply: ReplyOpen) {
        self.count();
        reply.error(Errno::ENOSYS);
    }

    /// Like `open`, for directories: listings stay cached across opens.
    fn opendir(&self, _req: &Request, _ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        self.count();
        reply.error(Errno::ENOSYS);
    }

    fn read(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        self.count();
        READS.fetch_add(1, Ordering::Relaxed);
        READ_BYTES.fetch_add(size.into(), Ordering::Relaxed);
        match &self.reads {
            None => read(&self.volume, &self.log, ino, offset, size, reply),
            Some(pool) => {
                let (volume, log) = (Arc::clone(&self.volume), Arc::clone(&self.log));
                pool.run(Box::new(move || {
                    read(&volume, &log, ino, offset, size, reply)
                }));
            }
        }
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        self.count();
        let dir = inode_id(ino);
        if offset < DOT_ENTRIES {
            let parent = match self.parent(dir) {
                Ok(parent) => parent,
                Err(err) => return reply.error(self.errno(&err)),
            };
            let dots = [(1, ino, "."), (2, node(parent), "..")];
            for (at, node, name) in dots.into_iter().skip(offset as usize) {
                if reply.add(node, at, FileType::Directory, name) {
                    return reply.ok();
                }
            }
        }
        let mut bad = None;
        let listed = self
            .volume
            .read_dir(dir, Self::cursor(offset), &mut |entry, cursor| {
                if !valid_child(entry.id) {
                    bad = Some(entry.id);
                    return false;
                }
                let at = cursor.0.saturating_add(DOT_ENTRIES);
                let name = OsStr::from_bytes(&entry.name);
                !reply.add(node(entry.id), at, file_type(entry.kind), name)
            });
        match (listed, bad) {
            (Ok(()), None) => reply.ok(),
            (Err(err), _) => reply.error(self.errno(&err)),
            (_, Some(id)) => reply.error(self.errno(&Error::Corrupt {
                what: "directory entry naming the root",
                block: id.0,
            })),
        }
    }

    fn readdirplus(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectoryPlus,
    ) {
        self.count();
        let dir = inode_id(ino);
        if offset < DOT_ENTRIES {
            let dots = self.parent(dir).and_then(|parent| {
                Ok([
                    (1, ".", self.inode_attr(dir)?),
                    (2, "..", self.inode_attr(parent)?),
                ])
            });
            let dots = match dots {
                Ok(dots) => dots,
                Err(err) => return reply.error(self.errno(&err)),
            };
            for (at, name, attr) in dots.into_iter().skip(offset as usize) {
                if reply.add(
                    node(InodeId(attr.ino.0)),
                    at,
                    name,
                    &FOREVER,
                    &attr,
                    Generation(0),
                ) {
                    return reply.ok();
                }
            }
        }
        let mut failed = None;
        let listed = self
            .volume
            .read_dir(dir, Self::cursor(offset), &mut |entry, cursor| {
                let attr = if valid_child(entry.id) {
                    self.inode_attr(entry.id)
                } else {
                    Err(Error::Corrupt {
                        what: "directory entry naming the root",
                        block: entry.id.0,
                    })
                };
                let attr = match attr {
                    Ok(attr) => attr,
                    Err(err) => {
                        failed = Some(err);
                        return false;
                    }
                };
                let at = cursor.0.saturating_add(DOT_ENTRIES);
                let name = OsStr::from_bytes(&entry.name);
                !reply.add(node(entry.id), at, name, &FOREVER, &attr, Generation(0))
            });
        match listed.err().or(failed) {
            None => reply.ok(),
            Some(err) => reply.error(self.errno(&err)),
        }
    }

    fn readlink(&self, _req: &Request, ino: INodeNo, reply: ReplyData) {
        self.count();
        match self.volume.read_link(inode_id(ino)) {
            Ok(target) => reply.data(&target),
            Err(err) => reply.error(self.errno(&err)),
        }
    }

    fn getxattr(&self, _req: &Request, ino: INodeNo, name: &OsStr, size: u32, reply: ReplyXattr) {
        XATTR_REQUESTS.fetch_add(1, Ordering::Relaxed);
        match self.volume.xattr(inode_id(ino), name.as_bytes()) {
            Ok(Some(value)) => reply_sized(reply, size, &value),
            Ok(None) => reply.error(Errno::ENODATA),
            Err(Error::Unsupported(russet_core::Unsupported::LargeAttribute(_))) => {
                reply.error(Errno::E2BIG)
            }
            Err(err) => reply.error(self.errno(&err)),
        }
    }

    fn listxattr(&self, _req: &Request, ino: INodeNo, size: u32, reply: ReplyXattr) {
        XATTR_REQUESTS.fetch_add(1, Ordering::Relaxed);
        match self.volume.xattr_names(inode_id(ino)) {
            Ok(names) => {
                let list: Vec<u8> = names
                    .iter()
                    .flat_map(|name| name.iter().copied().chain([0]))
                    .collect();
                reply_sized(reply, size, &list);
            }
            Err(err) => reply.error(self.errno(&err)),
        }
    }

    /// Only the block size until snapshots and space accounting arrive (#11).
    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        self.count();
        reply.statfs(0, 0, 0, 0, 0, self.block_size, 255, self.block_size);
    }

    // Nothing writes: every request that would is refused as on a read-only mount.

    fn setattr(
        &self,
        _: &Request,
        _: INodeNo,
        _: Option<u32>,
        _: Option<u32>,
        _: Option<u32>,
        _: Option<u64>,
        _: Option<TimeOrNow>,
        _: Option<TimeOrNow>,
        _: Option<SystemTime>,
        _: Option<FileHandle>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<BsdFileFlags>,
        _: bool,
        reply: ReplyAttr,
    ) {
        reply.error(Errno::EROFS);
    }

    fn mknod(
        &self,
        _: &Request,
        _: INodeNo,
        _: &OsStr,
        _: u32,
        _: u32,
        _: u32,
        _: Owner,
        reply: ReplyEntry,
    ) {
        reply.error(Errno::EROFS);
    }

    fn mkdir(
        &self,
        _: &Request,
        _: INodeNo,
        _: &OsStr,
        _: u32,
        _: u32,
        _: Owner,
        reply: ReplyEntry,
    ) {
        reply.error(Errno::EROFS);
    }

    fn unlink(&self, _: &Request, _: INodeNo, _: &OsStr, reply: ReplyEmpty) {
        reply.error(Errno::EROFS);
    }

    fn rmdir(&self, _: &Request, _: INodeNo, _: &OsStr, reply: ReplyEmpty) {
        reply.error(Errno::EROFS);
    }

    fn symlink(&self, _: &Request, _: INodeNo, _: &OsStr, _: &Path, _: Owner, reply: ReplyEntry) {
        reply.error(Errno::EROFS);
    }

    fn rename(
        &self,
        _: &Request,
        _: INodeNo,
        _: &OsStr,
        _: INodeNo,
        _: &OsStr,
        _: RenameFlags,
        _: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        reply.error(Errno::EROFS);
    }

    fn link(&self, _: &Request, _: INodeNo, _: INodeNo, _: &OsStr, reply: ReplyEntry) {
        reply.error(Errno::EROFS);
    }

    fn write(
        &self,
        _: &Request,
        _: INodeNo,
        _: FileHandle,
        _: u64,
        _: &[u8],
        _: WriteFlags,
        _: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        reply.error(Errno::EROFS);
    }

    fn create(
        &self,
        _: &Request,
        _: INodeNo,
        _: &OsStr,
        _: u32,
        _: u32,
        _: i32,
        _: bool,
        _: Owner,
        reply: ReplyCreate,
    ) {
        reply.error(Errno::EROFS);
    }

    fn tmpfile(
        &self,
        _: &Request,
        _: INodeNo,
        _: u32,
        _: u32,
        _: i32,
        _: bool,
        _: Owner,
        reply: ReplyCreate,
    ) {
        reply.error(Errno::EROFS);
    }

    fn setxattr(
        &self,
        _: &Request,
        _: INodeNo,
        _: &OsStr,
        _: &[u8],
        _: i32,
        _: u32,
        reply: ReplyEmpty,
    ) {
        reply.error(Errno::EROFS);
    }

    fn removexattr(&self, _: &Request, _: INodeNo, _: &OsStr, reply: ReplyEmpty) {
        reply.error(Errno::EROFS);
    }

    fn fallocate(
        &self,
        _: &Request,
        _: INodeNo,
        _: FileHandle,
        _: u64,
        _: u64,
        _: i32,
        reply: ReplyEmpty,
    ) {
        reply.error(Errno::EROFS);
    }

    fn copy_file_range(
        &self,
        _: &Request,
        _: INodeNo,
        _: FileHandle,
        _: u64,
        _: INodeNo,
        _: FileHandle,
        _: u64,
        _: u64,
        _: CopyFileRangeFlags,
        reply: ReplyWrite,
    ) {
        reply.error(Errno::EROFS);
    }
}

/// Warnings about objects that could not be read: one per corrupt block address, and at
/// most `LOG_LINES_PER_SECOND` lines a second in all.
#[derive(Default)]
struct RateLimitedLog {
    state: Mutex<LogState>,
}

#[derive(Default)]
struct LogState {
    seen: HashSet<u64>,
    window: Option<Instant>,
    lines: u32,
}

impl RateLimitedLog {
    fn corrupt(&self, block: u64, err: &Error) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.seen.insert(block) && state.allow() {
            warn!("{err}");
        }
    }

    fn line(&self, err: &Error) {
        if self.state.lock().is_ok_and(|mut state| state.allow()) {
            warn!("{err}");
        }
    }
}

impl LogState {
    fn allow(&mut self) -> bool {
        let now = Instant::now();
        if self
            .window
            .is_none_or(|start| now.duration_since(start) >= Duration::from_secs(1))
        {
            self.window = Some(now);
            self.lines = 0;
        }
        self.lines += 1;
        self.lines <= LOG_LINES_PER_SECOND
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_and_inodes_map_both_ways() {
        assert_eq!(inode_id(INodeNo(1)), InodeId(2));
        assert_eq!(node(InodeId(2)), INodeNo(1));
        assert_eq!(inode_id(INodeNo(77)), InodeId(77));
        assert_eq!(node(InodeId(77)), INodeNo(77));
        assert!(!valid_child(InodeId(1)) && !valid_child(InodeId(2)));
    }

    #[test]
    fn listing_offsets_resume_after_the_dot_entries() {
        assert_eq!(RussetFs::cursor(0), None);
        assert_eq!(RussetFs::cursor(2), None);
        assert_eq!(RussetFs::cursor(3), Some(DirCursor(1)));
    }

    #[test]
    fn times_before_1970_stay_negative() {
        assert_eq!(
            time(-1_500_000_000),
            UNIX_EPOCH - Duration::new(1, 500_000_000)
        );
        assert_eq!(time(5), UNIX_EPOCH + Duration::from_nanos(5));
    }

    #[test]
    fn the_log_allows_ten_lines_a_second() {
        let mut state = LogState::default();
        assert_eq!((0..15).filter(|_| state.allow()).count(), 10);
    }
}
