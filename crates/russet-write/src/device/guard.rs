//! The guard: the second enforcement of "nothing reachable from the committed checkpoint
//! is ever overwritten", beneath whatever the writer's own logic decided.

use std::io;
use std::num::{NonZeroU32, NonZeroU64};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};

use russet_core::{BlockDevice, WritableDevice};

/// One bit per block of a container, set where the block is allocated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    words: Vec<u64>,
    len: u64,
}

impl Bitmap {
    /// A bitmap of `len` blocks, all clear.
    pub fn new(len: u64) -> Self {
        let words = usize::try_from(len.div_ceil(64)).unwrap_or(usize::MAX);
        Self {
            words: vec![0; words],
            len,
        }
    }

    /// The number of blocks it covers.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether `block` is allocated. A block past the end counts as allocated.
    pub fn get(&self, block: u64) -> bool {
        block >= self.len || self.word(block).is_none_or(|w| *w & bit(block) != 0)
    }

    /// Marks `block` allocated. A block past the end is ignored.
    pub fn set(&mut self, block: u64) {
        if block < self.len
            && let Some(w) = self.word_mut(block)
        {
            *w |= bit(block);
        }
    }

    /// Marks every block of `blocks` allocated.
    pub fn set_range(&mut self, blocks: Range<u64>) {
        blocks.for_each(|b| self.set(b));
    }

    /// Marks a block free in the next committed allocation.
    pub(crate) fn clear(&mut self, block: u64) {
        if block < self.len
            && let Some(w) = self.word_mut(block)
        {
            *w &= !bit(block);
        }
    }

    fn word(&self, block: u64) -> Option<&u64> {
        self.words.get(usize::try_from(block / 64).ok()?)
    }

    fn word_mut(&mut self, block: u64) -> Option<&mut u64> {
        self.words.get_mut(usize::try_from(block / 64).ok()?)
    }
}

/// The mask of `block` within its word.
fn bit(block: u64) -> u64 {
    1u64.rotate_left((block % 64) as u32)
}

/// What the guard takes as committed: the allocation, and the blocks it may write all
/// the same (the checkpoint-ring slots outside the committed checkpoint).
struct Committed {
    bitmap: Bitmap,
    allowed: Vec<Range<u64>>,
}

impl Committed {
    /// Whether a write may touch `block`. Block 0 is decided by the caller.
    fn permits(&self, block: u64) -> bool {
        block < self.bitmap.len()
            && (!self.bitmap.get(block) || self.allowed.iter().any(|r| r.contains(&block)))
    }
}

/// Passes a write through only when every block it touches is free in the committed
/// allocation or inside an allowed range, and refuses it otherwise: the write returns an
/// error, is counted, and nothing reaches the layer below. Block 0, the container
/// superblock's home, is refused until [`GuardDevice::declare_unmount`]. Reads and
/// flushes pass through.
pub struct GuardDevice<D> {
    inner: D,
    block_size: NonZeroU64,
    committed: RwLock<Committed>,
    unmounting: AtomicBool,
    refused: AtomicU64,
}

impl<D: WritableDevice> GuardDevice<D> {
    /// Guards `inner`, a container of blocks of `block_size` bytes whose committed
    /// allocation is `bitmap`, with `allowed` the ranges of allocated blocks that may be
    /// written anyway. Ranges never open block 0.
    pub fn new(inner: D, block_size: NonZeroU32, bitmap: Bitmap, allowed: Vec<Range<u64>>) -> Self {
        Self {
            inner,
            block_size: block_size.into(),
            committed: RwLock::new(Committed { bitmap, allowed }),
            unmounting: AtomicBool::new(false),
            refused: AtomicU64::new(0),
        }
    }

    /// Takes a new committed state. Call it only once a commit is durable: after the
    /// flush that follows the superblock write. A write in flight finishes first.
    pub fn advance(&self, bitmap: Bitmap, allowed: Vec<Range<u64>>) {
        let mut committed = self
            .committed
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *committed = Committed { bitmap, allowed };
    }

    /// Opens the fixed-area destinations for a prepared write while keeping the
    /// committed allocation in force.
    pub(crate) fn allow(&self, allowed: Vec<Range<u64>>) {
        self.committed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .allowed = allowed;
    }

    /// Opens block 0 to writes, for the superblock written at clean unmount.
    pub fn declare_unmount(&self) {
        self.unmounting.store(true, Ordering::Release);
    }

    /// How many writes the guard has refused.
    pub fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    pub fn inner(&self) -> &D {
        &self.inner
    }

    /// The first block of `offset..offset + len` that may not be written, if any. A
    /// range past the end of the address space is refused at `u64::MAX`.
    fn forbidden(&self, committed: &Committed, offset: u64, len: usize) -> Option<u64> {
        let last_byte = (len as u64).checked_sub(1)?;
        let Some(last_byte) = offset.checked_add(last_byte) else {
            return Some(u64::MAX);
        };
        let unmounting = self.unmounting.load(Ordering::Acquire);
        (offset / self.block_size..=last_byte / self.block_size).find(|&b| {
            if b == 0 {
                !unmounting
            } else {
                !committed.permits(b)
            }
        })
    }
}

impl<D: WritableDevice> BlockDevice for GuardDevice<D> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

impl<D: WritableDevice> WritableDevice for GuardDevice<D> {
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        // Held across the write, so `advance` cannot change the rules under it.
        let committed = self
            .committed
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(block) = self.forbidden(&committed, offset, buf.len()) {
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("guard refused a write to block {block}, held by the committed state"),
            ));
        }
        self.inner.write_at(offset, buf)
    }
    fn flush(&self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
// A list of one allowed range is what these tests mean.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;
    use russet_core::MemDevice;
    use russet_core::device::{ALIGN, AlignedBuf};

    const BLOCKS: u64 = 16;
    const PAGE: NonZeroU32 = NonZeroU32::new(ALIGN as u32).unwrap();

    /// A guard over 16 zeroed blocks. Blocks 0 to 3 are allocated, 4 and 5 are an
    /// allocated ring area of which slot 5 is allowed, and the rest are free.
    fn guard() -> GuardDevice<MemDevice> {
        let mut bitmap = Bitmap::new(BLOCKS);
        bitmap.set_range(0..6);
        let dev = MemDevice::new(vec![0u8; BLOCKS as usize * ALIGN]);
        GuardDevice::new(dev, PAGE, bitmap, vec![5..6])
    }

    fn block(fill: u8) -> AlignedBuf {
        let mut buf = AlignedBuf::zeroed(ALIGN);
        buf.fill(fill);
        buf
    }

    fn at(b: u64) -> u64 {
        b * ALIGN as u64
    }

    #[test]
    fn a_write_to_an_allocated_block_fails_and_changes_nothing() {
        let dev = guard();
        let before = dev.inner().to_vec();
        let err = dev.write_at(at(2), &block(1)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        // A write that only ends in an allocated block is refused whole.
        let mut two = AlignedBuf::zeroed(2 * ALIGN);
        two.fill(1);
        assert!(dev.write_at(at(3), &two).is_err());
        // An allocated ring slot outside the allowed ranges.
        assert!(dev.write_at(at(4), &block(1)).is_err());
        assert_eq!(dev.refused(), 3);
        assert_eq!(dev.inner().to_vec(), before);
    }

    #[test]
    fn writes_to_free_blocks_and_allowed_slots_pass() {
        let dev = guard();
        dev.write_at(at(6), &block(6)).unwrap();
        dev.write_at(at(5), &block(5)).unwrap();
        dev.flush().unwrap();
        let mut back = AlignedBuf::zeroed(2 * ALIGN);
        dev.read_at(at(5), &mut back).unwrap();
        assert!(back[..ALIGN].iter().all(|&b| b == 5));
        assert!(back[ALIGN..].iter().all(|&b| b == 6));
        assert_eq!(dev.refused(), 0);
    }

    #[test]
    fn block_0_is_refused_until_unmount_is_declared() {
        let mut bitmap = Bitmap::new(BLOCKS);
        bitmap.set(0);
        let dev = GuardDevice::new(
            MemDevice::new(vec![0u8; BLOCKS as usize * ALIGN]),
            PAGE,
            bitmap,
            vec![0..1], // a range does not open block 0
        );
        assert!(dev.write_at(0, &block(9)).is_err());
        dev.declare_unmount();
        dev.write_at(0, &block(9)).unwrap();
        assert_eq!(dev.inner().to_vec()[0], 9);
    }

    #[test]
    fn advance_takes_the_new_allocation() {
        let dev = guard();
        dev.write_at(at(8), &block(8)).unwrap();
        // The commit that took block 8 is durable; the ring moves on to slot 4.
        let mut bitmap = Bitmap::new(BLOCKS);
        bitmap.set_range(0..6);
        bitmap.set(8);
        dev.advance(bitmap, vec![4..5]);
        assert!(dev.write_at(at(8), &block(0)).is_err());
        assert!(dev.write_at(at(5), &block(0)).is_err());
        dev.write_at(at(4), &block(4)).unwrap();
    }

    #[test]
    fn guards_blocks_larger_than_a_page() {
        // 16 KiB blocks: a 4 KiB write inside allocated block 1 is refused.
        let mut bitmap = Bitmap::new(4);
        bitmap.set_range(0..2);
        let dev = GuardDevice::new(
            MemDevice::new(vec![0u8; 16 * ALIGN]),
            NonZeroU32::new(4 * ALIGN as u32).unwrap(),
            bitmap,
            Vec::new(),
        );
        assert!(dev.write_at(at(7), &block(1)).is_err());
        dev.write_at(at(8), &block(1)).unwrap();
    }

    #[test]
    fn bitmap_counts_past_its_end_as_allocated() {
        let mut bitmap = Bitmap::new(70);
        bitmap.set(65);
        assert!(bitmap.get(65) && !bitmap.get(64) && !bitmap.get(69));
        assert!(bitmap.get(70) && bitmap.get(u64::MAX));
    }
}
