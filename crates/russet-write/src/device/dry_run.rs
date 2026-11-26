//! The bottom layer of a dry run: the writer runs in full and the medium is never touched.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, PoisonError, RwLock};

use russet_core::device::{ALIGN, check_write};
use russet_core::{BlockDevice, WritableDevice};

const ALIGN_U64: u64 = ALIGN as u64;

/// Reads from `inner` and keeps every write in memory, in 4 KiB pages, so the writes
/// never reach `inner` and a later read sees what was written over what `inner` holds.
/// `inner` may be a read-only device. Flushes do nothing.
pub struct DryRunDevice<D> {
    inner: D,
    /// Written pages by page number (byte offset / 4096). A write replaces a page and
    /// never changes one in place, so copies of the map share their pages.
    overlay: RwLock<Pages>,
}

/// The pages a dry run has written, by page number.
pub type Pages = BTreeMap<u64, Arc<[u8; ALIGN]>>;

impl<D: BlockDevice> DryRunDevice<D> {
    pub fn new(inner: D) -> Self {
        Self::with_pages(inner, Pages::new())
    }

    /// A dry run over `inner` that has already written `pages`.
    pub fn with_pages(inner: D, pages: Pages) -> Self {
        Self {
            inner,
            overlay: RwLock::new(pages),
        }
    }

    /// The device below.
    pub fn inner(&self) -> &D {
        &self.inner
    }

    /// A copy of the pages written so far, which shares their bytes.
    pub fn pages(&self) -> Pages {
        self.overlay
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The device below and the pages written over it.
    pub fn into_parts(self) -> (D, Pages) {
        let pages = self
            .overlay
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        (self.inner, pages)
    }

    /// How many 4 KiB pages the run has written.
    pub fn pages_written(&self) -> usize {
        self.overlay
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl<D: BlockDevice> BlockDevice for DryRunDevice<D> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)?;
        let Some(end) = offset.checked_add(buf.len() as u64) else {
            return Ok(());
        };
        let overlay = self.overlay.read().unwrap_or_else(PoisonError::into_inner);
        let pages = offset / ALIGN_U64..end.div_ceil(ALIGN_U64);
        for (&page, data) in overlay.range(pages) {
            // The overlap of this page with the request, in both buffers' coordinates.
            let page_start = page.saturating_mul(ALIGN_U64);
            let from = page_start.max(offset);
            let to = page_start.saturating_add(ALIGN_U64).min(end);
            let dst = usize::try_from(from.saturating_sub(offset))
                .ok()
                .zip(usize::try_from(to.saturating_sub(offset)).ok())
                .and_then(|(a, b)| buf.get_mut(a..b));
            let src = usize::try_from(from.saturating_sub(page_start))
                .ok()
                .zip(usize::try_from(to.saturating_sub(page_start)).ok())
                .and_then(|(a, b)| data.get(a..b));
            if let (Some(dst), Some(src)) = (dst, src) {
                dst.copy_from_slice(src);
            }
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

impl<D: BlockDevice> WritableDevice for DryRunDevice<D> {
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        check_write(offset, buf, self.len())?;
        let mut overlay = self.overlay.write().unwrap_or_else(PoisonError::into_inner);
        // `check_write` has made the length a multiple of the page.
        let (pages, _) = buf.as_chunks::<ALIGN>();
        for (page, data) in (offset / ALIGN_U64..).zip(pages) {
            overlay.insert(page, Arc::new(*data));
        }
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::tests::Rng;
    use russet_core::FileDevice;
    use russet_core::device::AlignedBuf;

    const BLOCKS: usize = 256;

    #[test]
    fn a_thousand_writes_leave_the_file_unchanged_and_read_back() {
        let mut rng = Rng(0xd7);
        let image: Vec<u8> = (0..BLOCKS * ALIGN).map(|_| rng.next() as u8).collect();
        let path = std::env::temp_dir().join(format!("russet-dry-run-{}.img", std::process::id()));
        std::fs::write(&path, &image).unwrap();

        let dev = DryRunDevice::new(FileDevice::open(&path).unwrap());
        let mut expected = image.clone();
        for _ in 0..1000 {
            let blocks = 1 + rng.below(8) as usize;
            let at = rng.below((BLOCKS + 1 - blocks) as u64) as usize * ALIGN;
            let mut buf = AlignedBuf::zeroed(blocks * ALIGN);
            buf.iter_mut().for_each(|b| *b = rng.next() as u8);
            dev.write_at(at as u64, &buf).unwrap();
            dev.flush().unwrap();
            expected[at..at + buf.len()].copy_from_slice(&buf);
        }

        // Reads see the writes, in whole and in part.
        let mut back = AlignedBuf::zeroed(BLOCKS * ALIGN);
        dev.read_at(0, &mut back).unwrap();
        assert_eq!(&back[..], &expected[..]);
        let mut part = AlignedBuf::zeroed(3 * ALIGN);
        dev.read_at(17 * ALIGN as u64, &mut part).unwrap();
        assert_eq!(&part[..], &expected[17 * ALIGN..20 * ALIGN]);

        drop(dev);
        let after = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(after == image, "the image changed");
    }

    #[test]
    fn writes_keep_the_write_contract() {
        let dev = DryRunDevice::new(russet_core::MemDevice::new(vec![0u8; 2 * ALIGN]));
        let buf = AlignedBuf::zeroed(ALIGN);
        assert!(dev.write_at(512, &buf).is_err());
        assert!(dev.write_at(2 * ALIGN_U64, &buf).is_err());
        assert_eq!(dev.pages_written(), 0);
    }
}
