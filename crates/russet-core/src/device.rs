//! Block access: the `BlockDevice` trait and `WritableDevice` beside it, their file and
//! in-memory implementations, a view that starts at an offset (a partition), one that
//! decrypts what it reads, and `Blocks`, which reads and checks objects.

use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::ops::{Deref, DerefMut};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use aligned_vec::{AVec, ConstAlign};

use crate::crypto::xts::{UNIT, Xts};
use crate::{Result, checksum, corrupt};

/// The unit of every device read: offsets, lengths and buffer addresses are multiples of it.
pub const ALIGN: usize = 4096;
const ALIGN_U64: u64 = ALIGN as u64;
const UNIT_U64: u64 = UNIT as u64;

/// A zero-filled heap buffer whose start is 4096-aligned, as `O_DIRECT` requires.
#[derive(Clone)]
pub struct AlignedBuf(AVec<u8, ConstAlign<ALIGN>>);

impl AlignedBuf {
    pub fn zeroed(len: usize) -> Self {
        let mut buf = AVec::with_capacity(ALIGN, len);
        buf.resize(len, 0);
        Self(buf)
    }
}

impl Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl std::fmt::Debug for AlignedBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AlignedBuf({} bytes)", self.0.len())
    }
}

/// Something the container can be read from. Implementations must be safe to call from
/// many threads at once.
pub trait BlockDevice: Send + Sync {
    /// Fills `buf` from `offset`. Both are multiples of 4096 and `buf` is 4096-aligned.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A device the writer can change. Writes follow the contract of reads: `offset` and the
/// length of `buf` are multiples of 4096, `buf` is 4096-aligned, and the range lies
/// inside the device ([`check_write`]). An implementation backed by a medium treats a
/// failed write or flush as fatal: every later write and flush returns an error.
pub trait WritableDevice: BlockDevice {
    /// Writes all of `buf` at `offset`. It is durable only after a later `flush`.
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()>;
    /// Returns once every write that has returned is on stable storage.
    fn flush(&self) -> io::Result<()>;
}

/// Checks a write against the contract of [`WritableDevice::write_at`] on a device of
/// `len` bytes.
pub fn check_write(offset: u64, buf: &[u8], len: u64) -> io::Result<()> {
    let size = buf.len() as u64;
    if !offset.is_multiple_of(ALIGN_U64)
        || !size.is_multiple_of(ALIGN_U64)
        || !buf.as_ptr().addr().is_multiple_of(ALIGN)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unaligned write of {size} bytes at {offset}"),
        ));
    }
    if offset.checked_add(size).is_none_or(|end| end > len) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("write of {size} bytes at {offset} passes the end of the device ({len})"),
        ));
    }
    Ok(())
}

/// How a [`FileDevice`] was opened: read-only, the default, or with [`ReadWrite`].
pub trait Mode: Send + Sync {
    const WRITABLE: bool;
}

/// A [`FileDevice`] opened by [`FileDevice::open`], which has no way to write.
pub struct ReadOnly;
impl Mode for ReadOnly {
    const WRITABLE: bool = false;
}

/// A [`FileDevice`] opened by [`FileDevice::open_rw`]: whether it has failed, and what it
/// has written.
#[derive(Default)]
pub struct ReadWrite {
    failed: AtomicBool,
    writes: AtomicU64,
    bytes: AtomicU64,
    flushes: AtomicU64,
}
impl Mode for ReadWrite {
    const WRITABLE: bool = true;
}

impl ReadWrite {
    /// Runs `op` unless the device has failed, and marks it failed if `op` does.
    fn run(&self, op: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        if self.failed.load(Ordering::Acquire) {
            return Err(io::Error::other(
                "the device failed earlier and accepts no more writes",
            ));
        }
        op().inspect_err(|_| self.failed.store(true, Ordering::Release))
    }
}

/// What a `FileDevice` opened read-write has written so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteStats {
    pub writes: u64,
    pub bytes: u64,
    pub flushes: u64,
}

/// An image file or disk device, read with `pread`. On Linux, reads of `DIRECT_MIN` bytes
/// or more use `O_DIRECT` where the file system allows it, so the kernel does not cache a
/// large file's bytes a second time beside the mount's own pages. Smaller reads (metadata
/// nodes, small files, random 4 KiB reads) go through the device's page cache, whose
/// read-ahead brings in the neighbouring blocks those reads usually want next. It counts
/// its reads and bytes.
///
/// `FileDevice::open_rw` gives a `FileDevice<ReadWrite>`, the only kind that writes.
pub struct FileDevice<M: Mode = ReadOnly> {
    buffered: File,
    direct: Option<File>,
    len: u64,
    reads: AtomicU64,
    bytes: AtomicU64,
    mode: M,
}

/// The smallest read that bypasses the page cache.
pub const DIRECT_MIN: usize = 128 << 10;

/// What a `FileDevice` has read so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceStats {
    pub reads: u64,
    pub bytes: u64,
}

impl FileDevice {
    /// Opens `path` read-only, twice on Linux: once buffered and once with `O_DIRECT`,
    /// which is left out when the file system refuses that flag. On macOS, the path
    /// can be either the buffered block device or the raw character device.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_with(File::open(path.as_ref())?, ReadOnly)
    }

    /// Opens a regular image for inspection, using only the checked descriptor.
    pub fn open_image(path: &Path) -> io::Result<Self> {
        Self::from_image(Self::image_file(path, false)?, ReadOnly)
    }
}

impl FileDevice<ReadWrite> {
    /// Opens and locks a regular image. Both I/O descriptors refer to the checked inode.
    pub fn open_image_rw(path: &Path) -> io::Result<Self> {
        let file = Self::lock(path, Self::image_file(path, true)?)?;
        Self::open_with(file, ReadWrite::default())
    }

    /// Opens `path` read-write, held exclusively: on Linux, a block device with `O_EXCL`, which
    /// the kernel refuses while it is mounted or held by another exclusive opener, and
    /// an image file with an exclusive `flock`, which a second `open_rw` fails to take,
    /// from this process or another, until this device is dropped. A process started
    /// while the device is open shares the hold until it executes its program, since it
    /// starts with a copy of the descriptor. On macOS, only image files can be opened
    /// for writing. Linux writes use `O_DIRECT` where the file system allows it, as
    /// large reads do; `flush` is `fdatasync`.
    pub fn open_rw(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let buffered = Self::open_exclusive(path)?;
        Self::open_with(buffered, ReadWrite::default())
    }

    /// Claims a Linux block device before mounting it. The claim must be dropped
    /// before a `fuseblk` mount can take its own exclusive hold.
    #[cfg(target_os = "linux")]
    pub fn claim_block(path: &Path, dev: u64) -> io::Result<File> {
        Self::block_file(path, dev, libc::O_EXCL)
    }

    /// Opens the raw writer after the kernel has claimed the device for `fuseblk`.
    #[cfg(target_os = "linux")]
    pub fn open_mounted_block_rw(path: &Path, dev: u64) -> io::Result<Self> {
        Self::open_with(Self::block_file(path, dev, 0)?, ReadWrite::default())
    }

    /// Opens the claimed block device for recovery without giving up the claim.
    #[cfg(target_os = "linux")]
    pub fn open_block_rw(path: &Path, dev: u64) -> io::Result<Self> {
        Self::open_with(Self::claim_block(path, dev)?, ReadWrite::default())
    }

    #[cfg(target_os = "linux")]
    fn block_file(path: &Path, dev: u64, flags: i32) -> io::Result<File> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};

        let unchanged =
            |meta: std::fs::Metadata| meta.file_type().is_block_device() && meta.rdev() == dev;
        let changed = || io::Error::other("the block device at this path changed");
        if !unchanged(std::fs::metadata(path)?) {
            return Err(changed());
        }
        let file = File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | flags)
            .open(path)
            .map_err(|err| match err.raw_os_error() {
                Some(libc::EBUSY) if flags == libc::O_EXCL => held(path),
                _ => err,
            })?;
        if !unchanged(file.metadata()?) {
            return Err(changed());
        }
        Ok(file)
    }

    #[cfg(target_os = "linux")]
    fn open_exclusive(path: &Path) -> io::Result<File> {
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true);
        if std::fs::metadata(path)?.file_type().is_block_device() {
            options.custom_flags(libc::O_EXCL);
            return options.open(path).map_err(|err| match err.raw_os_error() {
                Some(libc::EBUSY) => held(path),
                _ => err,
            });
        }
        Self::lock(path, options.open(path)?)
    }

    #[cfg(not(target_os = "linux"))]
    fn open_exclusive(path: &Path) -> io::Result<File> {
        #[cfg(target_os = "macos")]
        require_image(std::fs::metadata(path)?)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)?;
        #[cfg(target_os = "macos")]
        require_image(file.metadata()?)?;
        Self::lock(path, file)
    }

    fn lock(path: &Path, file: File) -> io::Result<File> {
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => Err(held(path)),
            Err(std::fs::TryLockError::Error(err)) => Err(err),
        }
    }

    pub fn write_stats(&self) -> WriteStats {
        WriteStats {
            writes: self.mode.writes.load(Ordering::Relaxed),
            bytes: self.mode.bytes.load(Ordering::Relaxed),
            flushes: self.mode.flushes.load(Ordering::Relaxed),
        }
    }

    /// The descriptor writes go through: the `O_DIRECT` one where there is one.
    fn writer(&self) -> &File {
        self.direct.as_ref().unwrap_or(&self.buffered)
    }
}

/// The error of an `open_rw` on something another writer holds.
fn held(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        format!("{} is held by another writer", path.display()),
    )
}

#[cfg(target_os = "macos")]
fn require_image(metadata: std::fs::Metadata) -> io::Result<()> {
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "read-write access requires an image file on macOS",
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn device_len(mut file: &File) -> io::Result<u64> {
    // On Linux, seeking to the end gives the size of block devices too.
    file.seek(SeekFrom::End(0))
}

#[cfg(target_os = "macos")]
fn device_len(mut file: &File) -> io::Result<u64> {
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;

    let kind = file.metadata()?.file_type();
    if !kind.is_block_device() && !kind.is_char_device() {
        return file.seek(SeekFrom::End(0));
    }
    // Both disk and rdisk nodes report zero from SEEK_END.
    let (size, count) = russet_darwin::disk_geometry(file.as_fd())?;
    let size = u64::from(size);
    if size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "disk reported a zero logical sector size",
        ));
    }
    if kind.is_char_device() && !ALIGN_U64.is_multiple_of(size) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("raw disk logical sector size {size} does not divide {ALIGN}"),
        ));
    }
    size.checked_mul(count)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "disk capacity overflows u64"))
}

impl<M: Mode> FileDevice<M> {
    fn image_file(path: &Path, writable: bool) -> io::Result<File> {
        use std::os::unix::fs::OpenOptionsExt;
        let refuse =
            || io::Error::new(io::ErrorKind::InvalidInput, "expected a regular image file");
        if !std::fs::metadata(path)?.is_file() {
            return Err(refuse());
        }
        let file = File::options()
            .read(true)
            .write(writable)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(refuse());
        }
        Ok(file)
    }

    fn from_image(buffered: File, mode: M) -> io::Result<Self> {
        Ok(Self {
            len: buffered.metadata()?.len(),
            buffered,
            direct: None,
            reads: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            mode,
        })
    }

    /// Builds the device around `buffered`, adding the `O_DIRECT` descriptor on Linux.
    fn open_with(buffered: File, mode: M) -> io::Result<Self> {
        let len = device_len(&buffered)?;
        let direct = Self::open_direct(&buffered, len)?;
        Ok(Self {
            buffered,
            direct,
            len,
            reads: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            mode,
        })
    }

    /// Opens the same inode with `O_DIRECT`, writable in a writable mode. The buffered
    /// descriptor remains usable if the flag is unsupported or the probe cannot read
    /// block zero.
    #[cfg(target_os = "linux")]
    fn open_direct(buffered: &File, len: u64) -> io::Result<Option<File>> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        let file = File::options()
            .read(true)
            .write(M::WRITABLE)
            .custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", buffered.as_raw_fd()));
        match file {
            Err(err) if matches!(err.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) => Ok(None),
            Ok(file)
                if len >= ALIGN_U64
                    && file
                        .read_exact_at(&mut AlignedBuf::zeroed(ALIGN), 0)
                        .is_err() =>
            {
                Ok(None)
            }
            other => other.map(Some),
        }
    }

    /// Russet uses `O_DIRECT` on Linux only.
    #[cfg(not(target_os = "linux"))]
    fn open_direct(_buffered: &File, _len: u64) -> io::Result<Option<File>> {
        Ok(None)
    }

    /// Metadata for the opened target, independent of changes to its pathname.
    pub fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.buffered.metadata()
    }

    pub fn stats(&self) -> DeviceStats {
        DeviceStats {
            reads: self.reads.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
        }
    }
}

impl<M: Mode> BlockDevice for FileDevice<M> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(buf.len() as u64, Ordering::Relaxed);
        let file = match &self.direct {
            Some(direct) if buf.len() >= DIRECT_MIN => direct,
            _ => &self.buffered,
        };
        file.read_exact_at(buf, offset)
    }
    fn len(&self) -> u64 {
        self.len
    }
}

impl WritableDevice for FileDevice<ReadWrite> {
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.mode.run(|| {
            check_write(offset, buf, self.len)?;
            self.writer().write_all_at(buf, offset)?;
            self.mode.writes.fetch_add(1, Ordering::Relaxed);
            self.mode
                .bytes
                .fetch_add(buf.len() as u64, Ordering::Relaxed);
            Ok(())
        })
    }
    fn flush(&self) -> io::Result<()> {
        self.mode.run(|| {
            self.writer().sync_data()?;
            self.mode.flushes.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
    }
}

/// A whole image held in memory, for tests and fuzzing. It can be written, under the
/// same contract as a file, and its bytes taken back with `to_vec`.
pub struct MemDevice(RwLock<Vec<u8>>);

impl MemDevice {
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(RwLock::new(bytes.into()))
    }

    /// A copy of the image as it is now.
    pub fn to_vec(&self) -> Vec<u8> {
        self.bytes().clone()
    }

    fn bytes(&self) -> std::sync::RwLockReadGuard<'_, Vec<u8>> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BlockDevice for MemDevice {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let bytes = self.bytes();
        let src = usize::try_from(offset)
            .ok()
            .and_then(|start| bytes.get(start..start.checked_add(buf.len())?))
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }
    fn len(&self) -> u64 {
        self.bytes().len() as u64
    }
}

impl WritableDevice for MemDevice {
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        let mut bytes = self.0.write().unwrap_or_else(PoisonError::into_inner);
        check_write(offset, buf, bytes.len() as u64)?;
        let dst = usize::try_from(offset)
            .ok()
            .and_then(|start| bytes.get_mut(start..start.checked_add(buf.len())?))
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        dst.copy_from_slice(buf);
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

/// The part of another device from `offset` to its end, such as a GPT partition.
pub struct OffsetDevice {
    inner: Arc<dyn BlockDevice>,
    offset: u64,
    len: u64,
}

impl OffsetDevice {
    pub fn new(inner: Arc<dyn BlockDevice>, offset: u64) -> Self {
        let len = inner.len().saturating_sub(offset);
        Self { inner, offset, len }
    }

    pub(crate) fn within(inner: Arc<dyn BlockDevice>, range: std::ops::Range<u64>) -> Self {
        let len = range.end.saturating_sub(range.start);
        Self {
            inner,
            offset: range.start,
            len,
        }
    }
}

impl BlockDevice for OffsetDevice {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let overflow = || io::Error::from(io::ErrorKind::UnexpectedEof);
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(overflow());
        }
        let start = self.offset.checked_add(offset).ok_or_else(overflow)?;
        let skew = start % ALIGN_U64;
        if skew == 0 {
            return self.inner.read_at(start, buf);
        }
        // A partition that does not start on a 4 KiB boundary: read the aligned range
        // around the request and copy the part asked for.
        let skew = skew as usize; // < ALIGN
        let mut tmp = AlignedBuf::zeroed(buf.len().checked_add(ALIGN).ok_or_else(overflow)?);
        self.inner
            .read_at(start.saturating_sub(skew as u64), &mut tmp)?;
        let part = tmp
            .get(skew..skew.saturating_add(buf.len()))
            .ok_or_else(overflow)?;
        buf.copy_from_slice(part);
        Ok(())
    }
    fn len(&self) -> u64 {
        self.len
    }
}

/// Another device whose bytes are XTS-encrypted with the unit number of their byte offset
/// divided by 512: block `b` of a container starts at unit `b × block size / 512`, the
/// tweak of encrypted metadata.
struct XtsDevice {
    inner: Arc<dyn BlockDevice>,
    xts: Xts,
}

impl BlockDevice for XtsDevice {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)?;
        self.xts.decrypt_units(offset / UNIT_U64, buf);
        Ok(())
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

/// Reads whole blocks of a container, and objects whose checksum it verifies.
#[derive(Clone)]
pub struct Blocks {
    dev: Arc<dyn BlockDevice>,
    block_size: u32,
}

impl Blocks {
    /// `block_size` must be a multiple of 4096; `Container::open` checks it.
    pub fn new(dev: Arc<dyn BlockDevice>, block_size: u32) -> Self {
        Self { dev, block_size }
    }

    pub fn block_size(&self) -> u32 {
        self.block_size
    }

    /// Reads `len` bytes (a multiple of the block size) from block `addr`. An address
    /// outside the device is `Corrupt`, named after `what` points there.
    pub fn read(&self, addr: u64, len: usize, what: &'static str) -> Result<AlignedBuf> {
        let start = addr.checked_mul(u64::from(self.block_size));
        let end = start.and_then(|s| s.checked_add(len as u64));
        let (Some(start), Some(end)) = (start, end) else {
            return Err(corrupt(what, addr));
        };
        if end > self.dev.len() {
            return Err(corrupt(what, addr));
        }
        let mut buf = AlignedBuf::zeroed(len);
        self.dev.read_at(start, &mut buf)?;
        Ok(buf)
    }

    /// The same blocks, decrypted with `xts` as encrypted metadata is: for a volume's
    /// catalog nodes.
    pub fn decrypted(&self, xts: Xts) -> Blocks {
        let dev = Arc::new(XtsDevice {
            inner: Arc::clone(&self.dev),
            xts,
        });
        Blocks::new(dev, self.block_size)
    }

    /// The size of the device in bytes.
    pub fn device_len(&self) -> u64 {
        self.dev.len()
    }

    /// Fills `buf` from byte `offset` of the device, with no copy. `offset` and the
    /// length of `buf` must be multiples of the block size and `buf` must start on a
    /// 4096-byte boundary; a range outside the device is `Corrupt`, named after `what`
    /// at block `block`.
    pub fn read_into(
        &self,
        offset: u64,
        buf: &mut [u8],
        what: &'static str,
        block: u64,
    ) -> Result<()> {
        let bs = u64::from(self.block_size);
        let len = buf.len() as u64;
        if !(offset.is_multiple_of(bs) && len.is_multiple_of(bs))
            || !buf.as_ptr().addr().is_multiple_of(ALIGN)
        {
            return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
        }
        if offset
            .checked_add(len)
            .is_none_or(|end| end > self.dev.len())
        {
            return Err(corrupt(what, block));
        }
        self.dev.read_at(offset, buf)?;
        Ok(())
    }

    /// Reads one block and verifies its Fletcher-64 checksum.
    pub fn read_object(&self, addr: u64, what: &'static str) -> Result<AlignedBuf> {
        let buf = self.read(addr, self.block_size as usize, what)?;
        if !checksum::verify(&buf) {
            return Err(corrupt(what, addr));
        }
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_device_reads_unaligned_partitions() {
        let bytes: Vec<u8> = (0..4 * ALIGN).map(|i| (i % 251) as u8).collect();
        let inner: Arc<dyn BlockDevice> = Arc::new(MemDevice::new(bytes.clone()));
        let dev = OffsetDevice::new(inner, 512);
        let mut buf = AlignedBuf::zeroed(ALIGN);
        dev.read_at(ALIGN_U64, &mut buf).unwrap();
        assert_eq!(&buf[..], &bytes[512 + ALIGN..512 + 2 * ALIGN]);
    }

    #[test]
    fn mem_device_writes_under_the_read_contract() {
        let dev = MemDevice::new(vec![0u8; 4 * ALIGN]);
        let mut block = AlignedBuf::zeroed(ALIGN);
        block.fill(7);
        dev.write_at(ALIGN_U64, &block).unwrap();
        let mut back = AlignedBuf::zeroed(2 * ALIGN);
        dev.read_at(0, &mut back).unwrap();
        assert!(back[..ALIGN].iter().all(|&b| b == 0));
        assert!(back[ALIGN..].iter().all(|&b| b == 7));

        let unaligned = dev.write_at(512, &block).unwrap_err();
        assert_eq!(unaligned.kind(), io::ErrorKind::InvalidInput);
        assert!(dev.write_at(4 * ALIGN_U64, &block).is_err());
        assert!(dev.write_at(0, &block[..512]).is_err());
        assert_eq!(dev.len(), 4 * ALIGN_U64);
    }

    #[test]
    fn blocks_refuse_addresses_past_the_end() {
        let blocks = Blocks::new(Arc::new(MemDevice::new(vec![0; 2 * ALIGN])), 4096);
        assert!(blocks.read(1, ALIGN, "x").is_ok());
        assert!(matches!(
            blocks.read(2, ALIGN, "x"),
            Err(crate::Error::Corrupt { block: 2, .. })
        ));
        assert!(blocks.read(u64::MAX, ALIGN, "x").is_err());
    }
}
