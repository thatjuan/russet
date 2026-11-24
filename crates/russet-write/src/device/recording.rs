//! A device that logs what reaches the one below it, so that a run can be replayed onto
//! a copy of its starting image and its crash states built from the log.
//!
//! A saved log is `MAGIC` followed by its operations in order: a write is `b'W'`, the
//! offset and the length as little-endian `u64`, then the bytes; a flush is `b'F'`; a
//! returned `fsync` is `b'S'` and the workload position as a little-endian `u64`.

use std::io::{self, Read, Write};
use std::sync::{Mutex, PoisonError};

use russet_core::device::AlignedBuf;
use russet_core::{BlockDevice, WritableDevice};

const MAGIC: &[u8; 8] = b"rslog\0\0\x01";
const WRITE: u8 = b'W';
const FLUSH: u8 = b'F';
const SYNCED: u8 = b'S';

/// One thing a writer did to a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Write {
        offset: u64,
        data: Vec<u8>,
    },
    Flush,
    /// The `fsync` at position `op` of the workload (a sequence of `russet_model::Op`)
    /// returned here: what it covered must survive any crash after this point. It
    /// reaches no device.
    Synced {
        op: u64,
    },
}

impl Op {
    /// Does this to `dev`.
    pub fn apply<D: WritableDevice + ?Sized>(&self, dev: &D) -> io::Result<()> {
        match self {
            Op::Write { offset, data } => {
                let mut buf = AlignedBuf::zeroed(data.len());
                buf.copy_from_slice(data);
                dev.write_at(*offset, &buf)
            }
            Op::Flush => dev.flush(),
            Op::Synced { .. } => Ok(()),
        }
    }
}

/// Every write and flush that reached a device, in the order they did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Log {
    pub ops: Vec<Op>,
}

impl Log {
    /// Applies every operation to `dev` in order: on a copy of the image the log started
    /// from, this reproduces the image it ended with.
    pub fn replay<D: WritableDevice + ?Sized>(&self, dev: &D) -> io::Result<()> {
        self.ops.iter().try_for_each(|op| op.apply(dev))
    }

    pub fn save(&self, mut out: impl Write) -> io::Result<()> {
        out.write_all(MAGIC)?;
        for op in &self.ops {
            match op {
                Op::Write { offset, data } => {
                    out.write_all(&[WRITE])?;
                    out.write_all(&offset.to_le_bytes())?;
                    out.write_all(&(data.len() as u64).to_le_bytes())?;
                    out.write_all(data)?;
                }
                Op::Flush => out.write_all(&[FLUSH])?,
                Op::Synced { op } => {
                    out.write_all(&[SYNCED])?;
                    out.write_all(&op.to_le_bytes())?;
                }
            }
        }
        out.flush()
    }

    pub fn load(mut input: impl Read) -> io::Result<Self> {
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("log: {what}"));
        let mut magic = [0u8; 8];
        input.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(bad("not a russet write log"));
        }
        let mut ops = Vec::new();
        loop {
            let mut tag = [0u8; 1];
            match input.read(&mut tag)? {
                0 => return Ok(Self { ops }),
                _ => match tag {
                    [WRITE] => {
                        let offset = read_u64(&mut input)?;
                        let len = read_u64(&mut input)?;
                        // Grows as bytes arrive, so a damaged length cannot ask for more
                        // memory than the file holds.
                        let mut data = Vec::new();
                        (&mut input).take(len).read_to_end(&mut data)?;
                        if data.len() as u64 != len {
                            return Err(bad("truncated write"));
                        }
                        ops.push(Op::Write { offset, data });
                    }
                    [FLUSH] => ops.push(Op::Flush),
                    [SYNCED] => ops.push(Op::Synced {
                        op: read_u64(&mut input)?,
                    }),
                    _ => return Err(bad("unknown operation")),
                },
            }
        }
    }
}

fn read_u64(input: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    input.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

/// Passes everything through to `inner` and appends each write and flush that succeeded
/// there to its log. Writes are serialised, so the log's order is the order they reached
/// the device.
pub struct RecordingDevice<D> {
    inner: D,
    log: Mutex<Log>,
}

impl<D: WritableDevice> RecordingDevice<D> {
    pub fn new(inner: D) -> Self {
        Self {
            inner,
            log: Mutex::new(Log::default()),
        }
    }

    /// Records that the `fsync` at position `op` of the workload has returned, after
    /// every write and flush logged so far.
    pub fn mark_synced(&self, op: u64) {
        self.lock().ops.push(Op::Synced { op });
    }

    /// A copy of the log so far.
    pub fn log(&self) -> Log {
        self.lock().clone()
    }

    pub fn inner(&self) -> &D {
        &self.inner
    }

    pub fn into_parts(self) -> (D, Log) {
        let log = self
            .log
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        (self.inner, log)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<D: WritableDevice> BlockDevice for RecordingDevice<D> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

impl<D: WritableDevice> WritableDevice for RecordingDevice<D> {
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        let mut log = self.lock();
        self.inner.write_at(offset, buf)?;
        log.ops.push(Op::Write {
            offset,
            data: buf.to_vec(),
        });
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        let mut log = self.lock();
        self.inner.flush()?;
        log.ops.push(Op::Flush);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::tests::Rng;
    use russet_core::MemDevice;
    use russet_core::device::ALIGN;

    const BLOCKS: usize = 64;

    #[test]
    fn a_saved_log_replayed_on_the_start_image_reproduces_the_end_image() {
        let mut rng = Rng(0x52);
        let start: Vec<u8> = (0..BLOCKS * ALIGN).map(|_| rng.next() as u8).collect();
        let dev = RecordingDevice::new(MemDevice::new(start.clone()));
        for i in 0..200 {
            let blocks = 1 + rng.below(4) as usize;
            let at = rng.below((BLOCKS + 1 - blocks) as u64) * ALIGN as u64;
            let mut buf = AlignedBuf::zeroed(blocks * ALIGN);
            buf.iter_mut().for_each(|b| *b = rng.next() as u8);
            dev.write_at(at, &buf).unwrap();
            if i % 17 == 0 {
                dev.flush().unwrap();
                dev.mark_synced(i);
            }
        }
        // A refused write is not logged.
        assert!(dev.write_at(1, &AlignedBuf::zeroed(ALIGN)).is_err());

        let (end, log) = dev.into_parts();
        assert_eq!(log.ops.iter().filter(|op| **op == Op::Flush).count(), 12);
        let at = log.ops.iter().position(|op| *op == Op::Synced { op: 187 });
        assert_eq!(at.and_then(|i| log.ops.get(i - 1)), Some(&Op::Flush));
        let mut saved = Vec::new();
        log.save(&mut saved).unwrap();
        let loaded = Log::load(saved.as_slice()).unwrap();
        assert_eq!(loaded, log);

        let copy = MemDevice::new(start);
        loaded.replay(&copy).unwrap();
        assert_eq!(copy.to_vec(), end.to_vec());
    }

    #[test]
    fn a_damaged_log_is_refused() {
        let log = Log {
            ops: vec![
                Op::Write {
                    offset: 0,
                    data: vec![1; ALIGN],
                },
                Op::Flush,
            ],
        };
        let mut saved = Vec::new();
        log.save(&mut saved).unwrap();
        assert!(Log::load(&saved[..saved.len() - 2]).is_err());
        assert!(Log::load(&saved[1..]).is_err());
        let mut bad_tag = saved.clone();
        bad_tag.push(b'X');
        assert!(Log::load(bad_tag.as_slice()).is_err());
    }
}
