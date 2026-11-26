//! The image a recorded log starts from, shared read-only by every crash state drawn
//! from it. A state writes into an overlay of its own, so no state copies the image, and
//! an image may be far larger than memory: a sparse file of a 2 TB container, say.

use std::io;
use std::sync::Arc;

use russet_core::{BlockDevice, MemDevice};

use crate::device::{DryRunDevice, Log};

/// A device, and the pages written over it since.
#[derive(Clone)]
pub struct Image(Arc<DryRunDevice<Base>>);

/// A writable copy of an [`Image`] that keeps its writes in memory.
pub type Overlay = DryRunDevice<Image>;

#[derive(Clone)]
struct Base(Arc<dyn BlockDevice>);

impl BlockDevice for Base {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(offset, buf)
    }

    fn len(&self) -> u64 {
        self.0.len()
    }
}

impl Image {
    /// The image `device` holds. It must not change while the image is in use.
    pub fn new(device: Arc<dyn BlockDevice>) -> Self {
        Self(Arc::new(DryRunDevice::new(Base(device))))
    }

    /// A writable copy of this image.
    pub fn overlay(&self) -> Overlay {
        DryRunDevice::new(self.clone())
    }

    /// The image `overlay`, a writable copy of this one, now holds.
    pub fn seal(&self, overlay: Overlay) -> Self {
        let (_, written) = overlay.into_parts();
        let mut pages = self.0.pages();
        pages.extend(written);
        Self(Arc::new(DryRunDevice::with_pages(
            self.0.inner().clone(),
            pages,
        )))
    }

    /// This image after `log`'s writes.
    pub fn after(&self, log: &Log) -> io::Result<Self> {
        let overlay = self.overlay();
        log.replay(&overlay)?;
        Ok(self.seal(overlay))
    }
}

impl From<Vec<u8>> for Image {
    fn from(bytes: Vec<u8>) -> Self {
        Self::new(Arc::new(MemDevice::new(bytes)))
    }
}

impl BlockDevice for Image {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(offset, buf)
    }

    fn len(&self) -> u64 {
        self.0.len()
    }
}
