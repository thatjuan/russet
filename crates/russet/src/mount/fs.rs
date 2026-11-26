//! The FUSE file system: answers kernel requests from an open `Volume`.
//!
//! The server keeps no table of nodes: FUSE node 1 is the root (inode 2 on disk), and
//! every other node number is the inode identifier. On a read-only mount the volume
//! never changes, so every answer is cached by the kernel for as long as it allows.
//!
//! A read-write mount routes changes and reads of staged inodes through its
//! `Writer`. The kernel revalidates directory entries because different spellings
//! can refer to the same entry on a case-insensitive volume.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fuser::{
    BsdFileFlags, CopyFileRangeFlags, Errno, FileAttr, FileHandle, FileType, Filesystem,
    FopenFlags, Generation, INodeNo, InitFlags, KernelConfig, LockOwner, OpenFlags, Owner,
    RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyDirectoryPlus, ReplyEmpty,
    ReplyEntry, ReplyOpen, ReplyStatfs, ReplyStatx, ReplyWrite, ReplyXattr, Request, StatxAttr,
    StatxAttributes, StatxMask, TimeOrNow, WriteFlags,
};
use log::{debug, warn};
use russet_core::device::AlignedBuf;
use russet_core::{DirCursor, Error, FileKind, Inode, InodeId, Volume};
use russet_write::ops::{AttrChange, NAME_MAX, SpecialNode, XattrChange};
use russet_write::txn::MAX_WRITE_BYTES;

use super::writer::{Kind, Writer};

/// The longest lifetime the kernel accepts for entries and attributes. It converts the
/// seconds to a signed time and clamps large values, so this is the largest safe value.
const FOREVER: Duration = Duration::from_secs(i64::MAX as u64);
/// Requests of up to 1 MiB: `max_pages` 256 and read-ahead to match.
const MAX_REQUEST: u32 = 1 << 20;
const MAX_BACKGROUND: u16 = 64;
const CONGESTION_THRESHOLD: u16 = 48;
/// The capabilities asked for at init, each with the name it is logged under.
/// `FUSE_READDIRPLUS_AUTO` is left out: with it the kernel lists most of a large
/// directory with plain readdir and then looks up each name. Neither the writeback
/// cache nor `FUSE_ATOMIC_O_TRUNC` is asked for, on any mount.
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
/// The file handle of a file opened for writing; reads use 0.
const WRITE_HANDLE: FileHandle = FileHandle(1);
/// The attribute name of the sandbox probe in `getxattr`.
#[cfg(debug_assertions)]
const SANDBOX_PROBE: &str = "russet.debug.open-etc-passwd";

thread_local! {
    /// Each worker thread's read buffer, grown to the largest request it has served.
    static READ_BUF: RefCell<AlignedBuf> = RefCell::new(AlignedBuf::zeroed(0));
}

/// The file system served over FUSE.
pub struct RussetFs {
    /// The volume of a read-only mount; a read-write mount reads the writer's.
    volume: Arc<Volume>,
    writer: Option<Arc<Writer>>,
    /// The owner every inode is reported with; `None` reports the stored owner.
    owner: Option<(u32, u32)>,
    block_size: u32,
    log: RateLimitedLog,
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
    pub fn new(
        volume: Arc<Volume>,
        writer: Option<Arc<Writer>>,
        owner: Option<(u32, u32)>,
        block_size: u32,
    ) -> Self {
        Self {
            volume,
            writer,
            owner,
            block_size,
            log: RateLimitedLog::default(),
        }
    }

    fn count(&self) {
        REQUESTS.fetch_add(1, Ordering::Relaxed);
    }

    /// The committed volume.
    fn volume(&self) -> Arc<Volume> {
        match &self.writer {
            Some(writer) => writer.reader(),
            None => Arc::clone(&self.volume),
        }
    }

    /// Logs `err` within the rate limit and returns the errno for it.
    fn errno(&self, err: &Error) -> Errno {
        match err {
            Error::NotFound => return Errno::ENOENT,
            Error::Corrupt { block, .. } => self.log.corrupt(*block, err),
            Error::Io(_) => self.log.line(err),
            _ => {}
        }
        Errno::EIO
    }

    /// The errno for a change this mount does not make: `EPERM` while it writes,
    /// `EROFS` on a read-only mount or one that has fallen back to read-only.
    fn refused(&self) -> Errno {
        match &self.writer {
            Some(writer) if writer.failure().is_none() => Errno::EPERM,
            _ => Errno::EROFS,
        }
    }

    /// The errno for an operation the writer does not offer at all, while it writes:
    /// `ENOSYS`, which the kernel remembers and turns into what Linux filesystems without
    /// the operation answer: `EOPNOTSUPP` for fallocate, an ordinary copy for
    /// copy_file_range. `EROFS` once the mount is read-only.
    fn not_offered(&self) -> Errno {
        match self.refused() {
            Errno::EPERM => Errno::ENOSYS,
            errno => errno,
        }
    }

    /// The lifetime of a directory entry or an inode attribute.
    fn ttl(&self) -> Duration {
        if self.writer.is_some() {
            Duration::ZERO
        } else {
            FOREVER
        }
    }

    /// Inode `id`, from the open transaction when it has touched it.
    fn inode(&self, id: InodeId) -> Result<Inode, Errno> {
        if let Some(found) = self.writer.as_ref().and_then(|w| w.staged_inode(id)) {
            return found;
        }
        self.volume().inode(id).map_err(|e| self.errno(&e))
    }

    /// Whether `id` exists only in the open transaction, not yet on the device.
    fn unborn(&self, id: InodeId) -> bool {
        self.writer
            .as_ref()
            .and_then(|w| w.staged_inode(id))
            .is_some_and(|staged| staged.is_ok() && self.volume().inode(id).is_err())
    }

    /// The target of symlink `id`, from the open transaction when it has touched it.
    fn link(&self, id: InodeId) -> Result<Vec<u8>, Errno> {
        if let Some(found) = self.writer.as_ref().and_then(|w| w.staged_link(id)) {
            return found;
        }
        self.volume().read_link(id).map_err(|e| self.errno(&e))
    }

    /// The attributes of `inode` as the kernel sees them.
    fn attr(&self, inode: &Inode) -> Result<FileAttr, Errno> {
        // A symlink's size is its target's length; the target is an attribute.
        let size = match inode.kind {
            FileKind::Symlink => self.link(inode.id)?.len() as u64,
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
            // A named directory's is its entry count plus two, as macOS reports it
            // on APFS (docs/format/census/README.md).
            nlink: inode.nlink,
            uid,
            gid,
            rdev: inode.rdev.map_or(0, linux_dev),
            blksize: self.block_size,
            flags: 0,
        })
    }

    fn inode_attr(&self, id: InodeId) -> Result<FileAttr, Errno> {
        self.attr(&self.inode(id)?)
    }

    /// The directory that holds `dir`; the root is its own parent.
    fn parent(&self, dir: InodeId) -> Result<InodeId, Errno> {
        if dir.0 == ROOT_INODE {
            return Ok(dir);
        }
        Ok(self.inode(dir)?.parent)
    }

    /// The cursor to resume a listing at, from a request offset (0, 1 and 2 are the
    /// start, after `.` and after `..`).
    fn cursor(offset: u64) -> Option<DirCursor> {
        offset
            .checked_sub(DOT_ENTRIES)
            .filter(|&c| c > 0)
            .map(DirCursor)
    }

    /// Lists `dir` after listing offset `offset`, calling `f` with each entry and its
    /// offset until it returns false: from the open transaction when it has touched
    /// `dir`, otherwise from the volume.
    fn list(
        &self,
        dir: InodeId,
        offset: u64,
        f: &mut dyn FnMut(&russet_core::DirEntry, u64) -> bool,
    ) -> Result<(), Errno> {
        let after = Self::cursor(offset);
        let at = |cursor: DirCursor| cursor.0.saturating_add(DOT_ENTRIES);
        if let Some(staged) = self
            .writer
            .as_ref()
            .and_then(|w| w.staged_listing(dir, after))
        {
            for (entry, cursor) in staged? {
                if !f(&entry, at(cursor)) {
                    break;
                }
            }
            return Ok(());
        }
        self.volume()
            .read_dir(dir, after, &mut |entry, cursor| f(entry, at(cursor)))
            .map_err(|e| self.errno(&e))
    }

    /// The entry of a new inode, or the error, for `mkdir`, `symlink` and `create`.
    fn make(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        kind: Kind<'_>,
    ) -> Result<FileAttr, Errno> {
        let writer = self.writer.as_ref().ok_or(Errno::EROFS)?;
        let inode = writer.create(inode_id(parent), name, kind, req.uid().zip(req.gid()))?;
        self.attr(&inode)
    }

    /// Answers a change that only a read-write mount makes.
    fn sync(&self, reply: ReplyEmpty) {
        match &self.writer {
            Some(writer) => match writer.sync() {
                Ok(()) => reply.ok(),
                Err(errno) => reply.error(errno),
            },
            None => reply.ok(),
        }
    }
}

/// A time a `setattr` asks for, in nanoseconds since 1970.
fn set_time(t: TimeOrNow) -> u64 {
    let at = match t {
        TimeOrNow::SpecificTime(t) => t,
        TimeOrNow::Now => SystemTime::now(),
    };
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
}

/// Whether an open asks to write.
fn for_writing(flags: OpenFlags) -> bool {
    flags.0 & libc::O_ACCMODE != libc::O_RDONLY
}

/// Linux uses these names for ACLs that would have to be enforced by the mount.
fn is_posix_acl(name: &[u8]) -> bool {
    matches!(
        name,
        b"system.posix_acl_access" | b"system.posix_acl_default"
    )
}

/// A device number as APFS stores it (macOS's `dev_t`: major << 24 | minor) in the
/// encoding the Linux kernel reads from a FUSE server (`new_encode_dev`).
fn linux_dev(darwin: u32) -> u32 {
    let (major, minor) = (darwin >> 24, darwin & 0x00ff_ffff);
    (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12)
}

/// A device number from the Linux kernel (`new_decode_dev`) in macOS's encoding, or
/// `None` when macOS's 8-bit major or 24-bit minor cannot hold it.
fn darwin_dev(linux: u32) -> Option<u32> {
    let major = (linux & 0xfff00) >> 8;
    let minor = (linux & 0xff) | ((linux >> 12) & 0xfff00);
    (major <= 0xff && minor <= 0x00ff_ffff).then_some((major << 24) | minor)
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

fn reply_empty(reply: ReplyEmpty, result: Result<(), Errno>) {
    match result {
        Ok(()) => reply.ok(),
        Err(errno) => reply.error(errno),
    }
}

/// Size 0 asks for the length, and a buffer too small for `value` is `ERANGE`.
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
        negotiated(
            "max_write",
            config.set_max_write(MAX_WRITE_BYTES),
            MAX_WRITE_BYTES,
        );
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

    /// The last commit, block 0 and release of the writer's device.
    fn destroy(&self) {
        if let Some(writer) = &self.writer
            && let Err(err) = writer.destroy()
        {
            warn!("the last commit failed: {err}");
        }
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        self.count();
        // No entry can have a longer name, and Linux filesystems answer so for any
        // path through one (pjdfstest unlink/02.t and rmdir/02.t).
        if name.len() > NAME_MAX {
            return reply.error(Errno::ENAMETOOLONG);
        }
        let dir = inode_id(parent);
        let found = match self
            .writer
            .as_ref()
            .and_then(|w| w.staged_lookup(dir, name))
        {
            Some(staged) => staged.map(|found| found.map(|(entry, inode)| (entry.id, Some(inode)))),
            None => self
                .volume()
                .lookup(dir, name.as_bytes())
                .map(|found| found.map(|entry| (entry.id, None)))
                .map_err(|e| self.errno(&e)),
        };
        let found = found.and_then(|entry| match entry {
            Some((id, _)) if !valid_child(id) => Err(self.errno(&Error::Corrupt {
                what: "directory entry naming the root",
                block: id.0,
            })),
            Some((_, Some(inode))) => self.attr(&inode).map(Some),
            Some((id, None)) => self.inode_attr(id).map(Some),
            None => Ok(None),
        });
        match found {
            Ok(Some(attr)) => reply.entry(&self.ttl(), &attr, Generation(0)),
            // Cached like any entry on a read-only mount, so the kernel does not ask again.
            Ok(None) => reply.entry(&self.ttl(), &missing(), Generation(0)),
            Err(errno) => reply.error(errno),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        self.count();
        match self.inode_attr(inode_id(ino)) {
            Ok(attr) => reply.attr(&self.ttl(), &attr),
            Err(errno) => reply.error(errno),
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
            .inode(inode_id(ino))
            .and_then(|inode| Ok((self.attr(&inode)?, inode.crtime_ns)));
        match found {
            Ok((attr, crtime)) => reply.statx(
                &self.ttl(),
                &StatxAttr {
                    attr,
                    btime: Some(time(crtime)),
                    attributes: StatxAttributes::empty(),
                    attributes_mask: StatxAttributes::empty(),
                },
            ),
            Err(errno) => reply.error(errno),
        }
    }

    /// Unanswered on a read-only mount, so the kernel stops sending opens and releases
    /// and keeps file pages across opens. A read-write mount tracks open handles
    /// so unlinked files can survive while open.
    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, _: bool, reply: ReplyOpen) {
        self.count();
        let Some(writer) = &self.writer else {
            return reply.error(Errno::ENOSYS);
        };
        let writing = for_writing(flags);
        match writer.open(inode_id(ino), writing) {
            Ok(()) if writing => reply.opened(WRITE_HANDLE, FopenFlags::empty()),
            Ok(()) => reply.opened(FileHandle(0), FopenFlags::FOPEN_KEEP_CACHE),
            Err(errno) => reply.error(errno),
        }
    }

    fn release(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        if let Some(writer) = &self.writer {
            writer.release(inode_id(ino), fh == WRITE_HANDLE);
        }
        reply.ok();
    }

    /// Data reaches the device as each write arrives; the records wait for the commit.
    fn flush(&self, _: &Request, _: INodeNo, _: FileHandle, _: LockOwner, reply: ReplyEmpty) {
        reply.ok();
    }

    fn fsync(&self, _: &Request, _: INodeNo, _: FileHandle, _: bool, reply: ReplyEmpty) {
        self.sync(reply);
    }

    fn fsyncdir(&self, _: &Request, _: INodeNo, _: FileHandle, _: bool, reply: ReplyEmpty) {
        self.sync(reply);
    }

    fn syncfs(&self, _: &Request, _: INodeNo, reply: ReplyEmpty) {
        // Linux sends this on fuseblk from 6.18 without an init flag.
        self.sync(reply);
    }

    /// On a writable mount, keep track of directory handles across rename-over.
    fn opendir(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        self.count();
        let Some(writer) = &self.writer else {
            return reply.error(Errno::ENOSYS);
        };
        match writer.open_directory(inode_id(ino)) {
            Ok(()) => reply.opened(FileHandle(0), FopenFlags::empty()),
            Err(errno) => reply.error(errno),
        }
    }

    fn releasedir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        _flags: OpenFlags,
        reply: ReplyEmpty,
    ) {
        if let Some(writer) = &self.writer {
            writer.release(inode_id(ino), false);
        }
        reply.ok();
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
        let id = inode_id(ino);
        READ_BUF.with_borrow_mut(|buf| {
            let size = size as usize;
            if buf.len() < size {
                *buf = AlignedBuf::zeroed(size);
            }
            let buf = &mut buf[..size];
            // Data written since the last commit, then a file with none yet.
            let staged = self
                .writer
                .as_ref()
                .and_then(|w| w.read_staged(id, offset, buf));
            if let Some(staged) = staged {
                return match staged {
                    Ok(n) => reply.data(&buf[..n]),
                    Err(errno) => reply.error(errno),
                };
            }
            if self.unborn(id) {
                return reply.data(&[]);
            }
            match self.volume().read(id, offset, buf) {
                Ok(n) => reply.data(&buf[..n]),
                Err(err) => reply.error(self.errno(&err)),
            }
        });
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
                Err(errno) => return reply.error(errno),
            };
            let dots = [(1, ino, "."), (2, node(parent), "..")];
            for (at, node, name) in dots.into_iter().skip(offset as usize) {
                if reply.add(node, at, FileType::Directory, name) {
                    return reply.ok();
                }
            }
        }
        let mut bad = None;
        let listed = self.list(dir, offset, &mut |entry, at| {
            if !valid_child(entry.id) {
                bad = Some(entry.id);
                return false;
            }
            let name = OsStr::from_bytes(&entry.name);
            !reply.add(node(entry.id), at, file_type(entry.kind), name)
        });
        match (listed, bad) {
            (Ok(()), None) => reply.ok(),
            (Err(errno), _) => reply.error(errno),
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
                Err(errno) => return reply.error(errno),
            };
            for (at, name, attr) in dots.into_iter().skip(offset as usize) {
                if reply.add(
                    node(InodeId(attr.ino.0)),
                    at,
                    name,
                    &self.ttl(),
                    &attr,
                    Generation(0),
                ) {
                    return reply.ok();
                }
            }
        }
        let mut failed = None;
        let listed = self.list(dir, offset, &mut |entry, at| {
            let attr = if valid_child(entry.id) {
                self.inode_attr(entry.id)
            } else {
                Err(self.errno(&Error::Corrupt {
                    what: "directory entry naming the root",
                    block: entry.id.0,
                }))
            };
            let attr = match attr {
                Ok(attr) => attr,
                Err(errno) => {
                    failed = Some(errno);
                    return false;
                }
            };
            let name = OsStr::from_bytes(&entry.name);
            !reply.add(node(entry.id), at, name, &self.ttl(), &attr, Generation(0))
        });
        match listed.err().or(failed) {
            None => reply.ok(),
            Some(errno) => reply.error(errno),
        }
    }

    fn readlink(&self, _req: &Request, ino: INodeNo, reply: ReplyData) {
        self.count();
        match self.link(inode_id(ino)) {
            Ok(target) => reply.data(&target),
            Err(errno) => reply.error(errno),
        }
    }

    fn getxattr(&self, _req: &Request, ino: INodeNo, name: &OsStr, size: u32, reply: ReplyXattr) {
        XATTR_REQUESTS.fetch_add(1, Ordering::Relaxed);
        if is_posix_acl(name.as_bytes()) {
            return reply.error(Errno::EOPNOTSUPP);
        }
        // Debug builds only: tries to open /etc/passwd from a worker thread and answers
        // with the error, so that `tests/mount/run.sh` can see the sandbox refuse it.
        #[cfg(debug_assertions)]
        if name == SANDBOX_PROBE {
            return match std::fs::File::open("/etc/passwd") {
                Ok(_) => reply_sized(reply, size, b"opened"),
                Err(err) => reply.error(Errno::from_i32(err.raw_os_error().unwrap_or(libc::EIO))),
            };
        }
        let id = inode_id(ino);
        if let Some(staged) = self.writer.as_ref().and_then(|w| w.staged_xattr(id, name)) {
            return match staged {
                Ok(Some(value)) => reply_sized(reply, size, &value),
                Ok(None) => reply.error(Errno::ENODATA),
                Err(err) => reply.error(err),
            };
        }
        match self.volume().xattr(id, name.as_bytes()) {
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
        let id = inode_id(ino);
        let names = match self.writer.as_ref().and_then(|w| w.staged_xattr_names(id)) {
            Some(staged) => staged,
            None => self
                .volume()
                .xattr_names(id)
                .map_err(|err| self.errno(&err)),
        };
        match names {
            Ok(names) => {
                let list: Vec<u8> = names
                    .iter()
                    .filter(|name| !is_posix_acl(name))
                    .flat_map(|name| name.iter().copied().chain([0]))
                    .collect();
                reply_sized(reply, size, &list);
            }
            Err(err) => reply.error(err),
        }
    }

    /// The container's blocks and free blocks, and the volume's object count. A
    /// read-write mount counts its open transaction's allocations, and blocks queued
    /// for freeing as free, as macOS does; a read-only one has no inodes free.
    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        self.count();
        match self.volume().statfs() {
            Ok(fs) => {
                let free = self
                    .writer
                    .as_ref()
                    .and_then(|w| w.free_blocks())
                    .unwrap_or(fs.free_blocks);
                let free_files = if self.writer.is_some() { free } else { 0 };
                reply.statfs(
                    fs.blocks,
                    free,
                    free,
                    fs.files.saturating_add(free_files),
                    free_files,
                    fs.block_size,
                    255,
                    fs.block_size,
                )
            }
            Err(err) => reply.error(self.errno(&err)),
        }
    }

    /// Size, mode and times of eligible inodes. Under `--owner=disk` an ownership change
    /// stores the ids; otherwise it is accepted and the stored ids stay, as on macOS.
    fn setattr(
        &self,
        _: &Request,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _: Option<SystemTime>,
        _: Option<FileHandle>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        flags: Option<BsdFileFlags>,
        _: bool,
        reply: ReplyAttr,
    ) {
        let Some(writer) = &self.writer else {
            return reply.error(Errno::EROFS);
        };
        let id = inode_id(ino);
        debug!("setattr {id:?}: mode {mode:?} size {size:?} atime {atime:?} mtime {mtime:?}");
        if flags.is_some() {
            return reply.error(self.refused());
        }
        let change = AttrChange {
            mode: mode.map(|m| (m & 0o7777) as u16),
            uid,
            gid,
            atime: atime.map(set_time),
            mtime: mtime.map(set_time),
        };
        let result = writer
            .setattr(id, size, change)
            .and_then(|inode| self.attr(&inode));
        match result {
            Ok(attr) => reply.attr(&self.ttl(), &attr),
            Err(errno) => reply.error(errno),
        }
    }

    fn mkdir(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        _: Owner,
        reply: ReplyEntry,
    ) {
        let mode = (mode & !umask & 0o7777) as u16;
        match self.make(req, parent, name, Kind::Dir { mode }) {
            Ok(attr) => reply.entry(&self.ttl(), &attr, Generation(0)),
            Err(errno) => reply.error(errno),
        }
    }

    fn symlink(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        target: &Path,
        _: Owner,
        reply: ReplyEntry,
    ) {
        let target = target.as_os_str().as_bytes();
        match self.make(req, parent, name, Kind::Symlink { target }) {
            Ok(attr) => reply.entry(&self.ttl(), &attr, Generation(0)),
            Err(errno) => reply.error(errno),
        }
    }

    fn create(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        _: bool,
        _: Owner,
        reply: ReplyCreate,
    ) {
        let mode = (mode & !umask & 0o7777) as u16;
        let writing = flags & libc::O_ACCMODE != libc::O_RDONLY;
        let made = self.make(req, parent, name, Kind::File { mode, writing });
        match made {
            Ok(attr) => reply.created(
                &self.ttl(),
                &attr,
                Generation(0),
                if writing { WRITE_HANDLE } else { FileHandle(0) },
                FopenFlags::empty(),
            ),
            Err(errno) => reply.error(errno),
        }
    }

    /// FIFOs, sockets and device nodes, and a regular file made with `mknod`.
    fn mknod(
        &self,
        req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        rdev: u32,
        _: Owner,
        reply: ReplyEntry,
    ) {
        let perm = (mode & !umask & 0o7777) as u16;
        let node = |node| Kind::Node { node, mode: perm };
        let device = |make: fn(u32) -> SpecialNode| {
            darwin_dev(rdev)
                .map(|rdev| node(make(rdev)))
                .ok_or(Errno::EINVAL)
        };
        let kind = match mode & libc::S_IFMT {
            libc::S_IFREG => Ok(Kind::File {
                mode: perm,
                writing: false,
            }),
            libc::S_IFIFO => Ok(node(SpecialNode::Fifo)),
            libc::S_IFSOCK => Ok(node(SpecialNode::Socket)),
            libc::S_IFCHR => device(SpecialNode::CharDev),
            libc::S_IFBLK => device(SpecialNode::BlockDev),
            _ => Err(Errno::EPERM),
        };
        match kind.and_then(|kind| self.make(req, parent, name, kind)) {
            Ok(attr) => reply.entry(&self.ttl(), &attr, Generation(0)),
            Err(errno) => reply.error(errno),
        }
    }

    // Everything else that would change the volume is refused.

    fn unlink(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let result = self
            .writer
            .as_ref()
            .ok_or(Errno::EROFS)
            .and_then(|writer| writer.remove(inode_id(parent), name, false));
        reply_empty(reply, result);
    }

    fn rmdir(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let result = self
            .writer
            .as_ref()
            .ok_or(Errno::EROFS)
            .and_then(|writer| writer.remove(inode_id(parent), name, true));
        reply_empty(reply, result);
    }

    fn rename(
        &self,
        _: &Request,
        parent: INodeNo,
        name: &OsStr,
        new_parent: INodeNo,
        new_name: &OsStr,
        flags: RenameFlags,
        _: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        let no_replace = flags.contains(RenameFlags::RENAME_NOREPLACE);
        // Exchange and whiteout are not offered: EINVAL, as from Linux filesystems
        // without them, so that callers fall back.
        if !(flags - RenameFlags::RENAME_NOREPLACE).is_empty() {
            return reply.error(match self.refused() {
                Errno::EPERM => Errno::EINVAL,
                errno => errno,
            });
        }
        let result = self.writer.as_ref().ok_or(Errno::EROFS).and_then(|writer| {
            writer.rename(
                inode_id(parent),
                name,
                inode_id(new_parent),
                new_name,
                no_replace,
            )
        });
        reply_empty(reply, result);
    }

    /// A hard link to a regular file.
    fn link(
        &self,
        _: &Request,
        ino: INodeNo,
        new_parent: INodeNo,
        new_name: &OsStr,
        reply: ReplyEntry,
    ) {
        let result = self.writer.as_ref().ok_or(Errno::EROFS).and_then(|writer| {
            let inode = writer.link(inode_id(ino), inode_id(new_parent), new_name)?;
            self.attr(&inode)
        });
        match result {
            Ok(attr) => reply.entry(&self.ttl(), &attr, Generation(0)),
            Err(errno) => reply.error(errno),
        }
    }

    /// Writes file data through to the device.
    fn write(
        &self,
        _: &Request,
        ino: INodeNo,
        _: FileHandle,
        offset: u64,
        data: &[u8],
        _: WriteFlags,
        flags: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let Some(writer) = &self.writer else {
            return reply.error(Errno::EROFS);
        };
        let offset = (flags.0 & libc::O_APPEND == 0).then_some(offset);
        let written = writer
            .write(inode_id(ino), offset, data)
            .and_then(|n| u32::try_from(n).map_err(|_| Errno::EIO));
        match written {
            Ok(n) => reply.written(n),
            Err(errno) => reply.error(errno),
        }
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
        reply.error(self.refused());
    }

    fn setxattr(
        &self,
        _: &Request,
        ino: INodeNo,
        name: &OsStr,
        value: &[u8],
        flags: i32,
        position: u32,
        reply: ReplyEmpty,
    ) {
        if is_posix_acl(name.as_bytes()) {
            return reply.error(Errno::EOPNOTSUPP);
        }
        let Some(writer) = &self.writer else {
            return reply.error(Errno::EROFS);
        };
        if position != 0 {
            return reply.error(Errno::EINVAL);
        }
        let change = match flags {
            0 => XattrChange::Set(value),
            libc::XATTR_CREATE => XattrChange::Create(value),
            libc::XATTR_REPLACE => XattrChange::Replace(value),
            _ => return reply.error(Errno::EINVAL),
        };
        reply_empty(reply, writer.change_xattr(inode_id(ino), name, change));
    }

    fn removexattr(&self, _: &Request, ino: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        if is_posix_acl(name.as_bytes()) {
            return reply.error(Errno::EOPNOTSUPP);
        }
        let result = self
            .writer
            .as_ref()
            .ok_or(Errno::EROFS)
            .and_then(|writer| writer.change_xattr(inode_id(ino), name, XattrChange::Remove));
        reply_empty(reply, result);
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
        reply.error(self.not_offered());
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
        reply.error(self.not_offered());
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
