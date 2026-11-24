//! The layers between the writer and the medium, stacked as
//! `GuardDevice(RecordingDevice(FileDevice))`. Each wraps a device of `russet-core` and is
//! one itself, so the reading code can open what is below the writer through the same
//! stack.
//!
//! - [`GuardDevice`] refuses any write to a block the committed state holds.
//! - [`RecordingDevice`] logs every write and flush, for crash tests and replay.
//! - [`DryRunDevice`] takes the bottom layer's place and keeps writes in memory.

mod dry_run;
mod guard;
mod recording;

pub use dry_run::DryRunDevice;
pub use guard::{Bitmap, GuardDevice};
pub use recording::{Log, Op, RecordingDevice};

#[cfg(test)]
pub(crate) mod tests {
    use std::num::NonZeroU32;
    use std::sync::Arc;

    use russet_core::device::{ALIGN, AlignedBuf};
    use russet_core::{BlockDevice, MemDevice, WritableDevice};

    use super::*;

    #[test]
    fn a_refused_write_never_reaches_the_recording() {
        let mut bitmap = Bitmap::new(8);
        bitmap.set_range(0..4);
        let stack = Arc::new(GuardDevice::new(
            RecordingDevice::new(MemDevice::new(vec![0u8; 8 * ALIGN])),
            NonZeroU32::new(ALIGN as u32).unwrap(),
            bitmap,
            Vec::new(),
        ));
        let writer: Arc<dyn WritableDevice> = stack.clone();
        let block = AlignedBuf::zeroed(ALIGN);
        assert!(writer.write_at(2 * ALIGN as u64, &block).is_err());
        writer.write_at(5 * ALIGN as u64, &block).unwrap();
        writer.flush().unwrap();
        // The reading code takes the same stack.
        let reader: Arc<dyn BlockDevice> = writer;
        assert_eq!(reader.len(), 8 * ALIGN as u64);
        let ops = stack.inner().log().ops;
        assert!(
            matches!(ops[..], [Op::Write { offset, .. }, Op::Flush] if offset == 5 * ALIGN as u64)
        );
    }

    /// A small deterministic generator for the layers' tests (xorshift64).
    pub struct Rng(pub u64);

    impl Rng {
        pub fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A value in `0..n`.
        pub fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }
}
