//! Build APFS B-tree nodes and stage changes without writing to the device.

mod node;
mod tree;

pub use node::{NodeBuilder, Record};
pub use tree::{ChangedNode, MutTree, NodeId, NodeLocation, Storage, compare_free_queue_keys};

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
    #[error("B-tree key already exists")]
    DuplicateKey,
    #[error("B-tree key is absent")]
    MissingKey,
    #[error("removing the leaf would empty its parent")]
    EmptyParent,
}
