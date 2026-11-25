//! How the harness changes an image on Linux before macOS sees it (step 1). russet's
//! writer will implement `Writer` in milestone 5; until then `NoopWriter` stands in and
//! macOS is the only writer.

use std::path::Path;

use russet_model::{Errno, Op};

/// Each op a writer applied, with the result it answered.
pub type Applied = Vec<(Op, Result<(), Errno>)>;

/// Applies operations to an unmounted image.
pub trait Writer {
    /// Applies `ops` to `image` in order and returns, for each op it applied, the op and
    /// its result. The model then applies exactly those, so it tracks what was done.
    fn apply(&mut self, image: &Path, ops: &[Op]) -> Result<Applied, String>;
}

/// Applies nothing: the model stays as it was, and the round trip tests macOS and the
/// reader alone.
pub struct NoopWriter;

impl Writer for NoopWriter {
    fn apply(
        &mut self,
        _image: &Path,
        _ops: &[Op],
    ) -> Result<Vec<(Op, Result<(), Errno>)>, String> {
        Ok(Vec::new())
    }
}
