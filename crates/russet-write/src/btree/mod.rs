//! Build APFS B-tree nodes and stage changes without writing to the device.

mod node;

pub use node::{NodeBuilder, Record};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Read(#[from] russet_core::Error),
    #[error("unsupported B-tree layout: {0}")]
    Layout(&'static str),
    #[error("invalid B-tree node: {0}")]
    InvalidNode(&'static str),
    #[error("B-tree key is {len} bytes, above its limit of {limit}")]
    KeyTooLong { len: usize, limit: usize },
    #[error("the entries cannot fit in a B-tree node")]
    NodeFull,
}
