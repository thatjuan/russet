//! Block access: the `BlockDevice` trait, its file and in-memory implementations, a view
//! that starts at an offset (a partition), one that decrypts what it reads, and `Blocks`,
//! which reads and checks objects.

use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::ops::{Deref, DerefMut};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aligned_vec::{AVec, ConstAlign};

use crate::crypto::xts::{UNIT, Xts};
use crate::{Result, checksum, corrupt};

/// The unit of every device read: offsets, lengths and buffer addresses are multiples of it.
pub const ALIGN: usize = 4096;
const ALIGN_U64: u64 = ALIGN as u64;
const UNIT_U64: u64 = UNIT as u64;

/// A zero-filled heap buffer whose start is 4096-aligned, as `O_DIRECT` requires.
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

/// An image file or block device, read with `pread`. Reads of `DIRECT_MIN` bytes or more
/// use `O_DIRECT` where the file system allows it, so the kernel does not cache a large
/// file's bytes a second time beside the mount's own pages. Smaller reads (metadata
/// nodes, small files, random 4 KiB reads) go through the device's page cache, whose
/// read-ahead brings in the neighbouring blocks those reads usually want next. It counts
/// its reads and bytes.
pub struct FileDevice {
    buffered: File,
    direct: Option<File>,
    len: u64,
    reads: AtomicU64,
    bytes: AtomicU64,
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
    /// which is left out when the file system refuses that flag (`EINVAL` on open or on
    /// the first read).
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let buffered = File::open(path)?;
        // Seeking to the end gives the size of block devices too, where metadata says 0.
        let len = (&buffered).seek(SeekFrom::End(0))?;
        #[cfg(target_os = "linux")]
        let direct = match Self::open_direct(path, len) {
            Err(err) if err.raw_os_error() == Some(libc::EINVAL) => None,
            other => Some(other?),
        };
        #[cfg(not(target_os = "linux"))]
        let direct = None;
        Ok(Self {
            buffered,
            direct,
            len,
            reads: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
        })
    }

    #[cfg(target_os = "linux")]
    fn open_direct(path: &Path, len: u64) -> io::Result<File> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECT)
            .open(path)?;
        if len >= ALIGN_U64 {
            file.read_exact_at(&mut AlignedBuf::zeroed(ALIGN), 0)?;
        }
        Ok(file)
    }

    pub fn stats(&self) -> DeviceStats {
        DeviceStats {
            reads: self.reads.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
        }
    }
}

impl BlockDevice for FileDevice {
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

/// A whole image held in memory, for tests and fuzzing.
pub struct MemDevice(Arc<[u8]>);

impl MemDevice {
    pub fn new(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self(bytes.into())
    }
}

impl BlockDevice for MemDevice {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let src = usize::try_from(offset)
            .ok()
            .and_then(|start| self.0.get(start..start.checked_add(buf.len())?))
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
}

/// The part of another device from `offset` to its end, such as a GPT partition.
pub struct OffsetDevice {
    inner: Arc<dyn BlockDevice>,
    offset: u64,
}

impl OffsetDevice {
    pub fn new(inner: Arc<dyn BlockDevice>, offset: u64) -> Self {
        Self { inner, offset }
    }
}

impl BlockDevice for OffsetDevice {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let overflow = || io::Error::from(io::ErrorKind::UnexpectedEof);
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
        self.inner.len().saturating_sub(self.offset)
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
