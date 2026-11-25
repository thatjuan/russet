//! How the harness changes an image on Linux before macOS sees it (step 1): with
//! russet's writer (`RussetWriter`), or with none (`NoopWriter`), leaving macOS the only
//! writer.

use std::path::Path;

use russet_model::{Errno, Op};

/// Each op a writer applied, with the result it answered.
pub type Applied = Vec<(Op, Result<(), Errno>)>;

/// Applies operations to an unmounted image.
pub trait Writer {
    /// Applies `ops` to `image` in order and returns, for each op it applied, the op and
    /// its result. The model then applies exactly those, so it tracks what was done.
    /// `passphrase` unlocks an encrypted volume.
    fn apply(
        &mut self,
        image: &Path,
        ops: &[Op],
        passphrase: Option<&str>,
    ) -> Result<Applied, String>;
}

/// Applies nothing: the model stays as it was, and the round trip tests macOS and the
/// reader alone.
pub struct NoopWriter;

impl Writer for NoopWriter {
    fn apply(
        &mut self,
        _image: &Path,
        _ops: &[Op],
        _passphrase: Option<&str>,
    ) -> Result<Vec<(Op, Result<(), Errno>)>, String> {
        Ok(Vec::new())
    }
}

/// russet's writer, driven as `russet mount --read-write` drives it, through the
/// operation-sequence fuzzer's adapter (`russet_opfuzz::apply_to_image`): the kernel's
/// lookups and checks, the mount's rules, commits at `fsync`, `Commit` and `Remount`,
/// and a clean unmount at the end. Once the mount goes read-only for want of room, the
/// remaining operations are not applied.
pub struct RussetWriter {
    pub release_session_blocks: bool,
    pub step: russet_model::Step,
}

impl Writer for RussetWriter {
    fn apply(
        &mut self,
        image: &Path,
        ops: &[Op],
        passphrase: Option<&str>,
    ) -> Result<Applied, String> {
        russet_opfuzz::apply_to_image_for_step(
            image,
            ops,
            self.release_session_blocks || self.step >= russet_model::Step::C,
            self.step,
            passphrase,
        )?
        .into_iter()
        .map(|(op, result)| {
            let result = result.map_err(|code| {
                Errno::from_code(code).ok_or_else(|| format!("{op}: errno {code}"))
            });
            match result {
                Ok(()) => Ok((op, Ok(()))),
                Err(Ok(errno)) => Ok((op, Err(errno))),
                Err(Err(unknown)) => Err(unknown),
            }
        })
        .collect()
    }
}
