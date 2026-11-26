//! File and attribute contents as the model keeps them: the changes made to a file, from
//! which its bytes are regenerated, rather than the bytes.

use sha2::{Digest, Sha256};
use std::sync::Arc;

/// The bytes a write or an attribute value of `len` bytes with `seed` carries. The
/// fuzzer, the crash tests and the macOS harness all write these, so the model can
/// regenerate any content it has seen written.
pub fn data(seed: u64, len: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    let mut word = 0u64;
    while (out.len() as u64) < len {
        word = word.wrapping_add(1);
        let block = splitmix64(seed ^ word.wrapping_mul(GOLDEN));
        let rest = usize::try_from(len - out.len() as u64).unwrap_or(8).min(8);
        out.extend_from_slice(&block.to_le_bytes()[..rest]);
    }
    out
}

/// The increment of SplitMix64's state.
pub const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;

/// SplitMix64's output for state `x + GOLDEN`: a well-mixed function of `x`, behind
/// `data` and `ops::generate`.
pub fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(GOLDEN);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The lowercase hex SHA-256 of `bytes`, as manifests write it.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A change to a file's data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// `data(seed, len)` written at `offset`.
    Write { offset: u64, len: u64, seed: u64 },
    /// The size set to this, cutting or extending with zeros.
    Truncate(u64),
}

/// What a file held before the changes the model has seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Base {
    /// Nothing: a file created in the model.
    Empty,
    /// A file from a manifest, known only by its size and hash; no hash when the
    /// manifest did not know it either.
    Recorded { size: u64, sha256: Option<String> },
    /// Verified fixture bytes, shared across independent model copies.
    Captured { bytes: Arc<[u8]>, sha256: String },
}

/// A file's data: a base and the changes since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub base: Base,
    pub changes: Vec<Change>,
}

impl Content {
    pub fn empty() -> Self {
        Self {
            base: Base::Empty,
            changes: Vec::new(),
        }
    }

    pub fn size(&self) -> u64 {
        let base = match &self.base {
            Base::Empty => 0,
            Base::Recorded { size, .. } => *size,
            Base::Captured { bytes, .. } => bytes.len() as u64,
        };
        self.changes
            .iter()
            .fold(base, |size, change| match *change {
                Change::Write { offset, len, .. } => size.max(offset.saturating_add(len)),
                Change::Truncate(to) => to,
            })
    }

    /// The bytes, available for a created file, a captured fixture file, or any file
    /// since its last truncate to zero, which no earlier byte survives.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        let emptied = self
            .changes
            .iter()
            .rposition(|change| matches!(change, Change::Truncate(0)));
        let mut bytes = match (&self.base, emptied) {
            (_, Some(_)) | (Base::Empty, None) => Vec::new(),
            (Base::Captured { bytes, .. }, None) => bytes.to_vec(),
            (Base::Recorded { .. }, None) => return None,
        };
        let since = emptied.map_or(0, |at| at.saturating_add(1));
        for change in self.changes.get(since..).unwrap_or_default() {
            match *change {
                Change::Write { offset, len, seed } => {
                    let start = usize::try_from(offset).ok()?;
                    let end = start.checked_add(usize::try_from(len).ok()?)?;
                    if bytes.len() < end {
                        bytes.resize(end, 0);
                    }
                    bytes.get_mut(start..end)?.copy_from_slice(&data(seed, len));
                }
                Change::Truncate(to) => bytes.resize(usize::try_from(to).ok()?, 0),
            }
        }
        Some(bytes)
    }

    /// The SHA-256 of the content, or `None` for a recorded file that has changed since.
    pub fn sha256(&self) -> Option<String> {
        match &self.base {
            Base::Recorded { sha256, .. } if self.changes.is_empty() => sha256.clone(),
            Base::Recorded { .. } => self.bytes().map(|b| sha256_hex(&b)),
            Base::Captured { sha256, .. } if self.changes.is_empty() => Some(sha256.clone()),
            Base::Empty | Base::Captured { .. } => self.bytes().map(|b| sha256_hex(&b)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_is_a_prefix_of_longer_data() {
        let long = data(7, 100);
        assert_eq!(data(7, 13)[..], long[..13]);
        assert_ne!(data(8, 13), data(7, 13));
    }

    #[test]
    fn changes_replay_in_order() {
        let mut c = Content::empty();
        c.changes.push(Change::Write {
            offset: 4090,
            len: 10,
            seed: 1,
        });
        c.changes.push(Change::Truncate(4095));
        c.changes.push(Change::Write {
            offset: 0,
            len: 2,
            seed: 2,
        });
        let bytes = c.bytes().unwrap();
        assert_eq!(bytes.len(), 4095);
        assert_eq!(c.size(), 4095);
        assert_eq!(bytes[..2], data(2, 2)[..]);
        assert_eq!(bytes[4090..], data(1, 10)[..5]);
        assert!(bytes[2..4090].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_recorded_file_is_known_again_after_a_truncate_to_zero() {
        let mut c = Content {
            base: Base::Recorded {
                size: 5,
                sha256: None,
            },
            changes: vec![Change::Truncate(2)],
        };
        assert_eq!(c.sha256(), None);
        c.changes.push(Change::Truncate(0));
        c.changes.push(Change::Write {
            offset: 1,
            len: 3,
            seed: 4,
        });
        let mut want = vec![0];
        want.extend(data(4, 3));
        assert_eq!(c.bytes(), Some(want.clone()));
        assert_eq!(c.sha256(), Some(sha256_hex(&want)));
    }
}
