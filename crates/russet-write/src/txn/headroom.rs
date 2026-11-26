//! How much room the next commit has before the main free queue's bound or the
//! free-space floor refuses it (issues 127 and 141).
//!
//! File operations edit the catalog and the extent-reference tree as they stage data.
//! `Txn::prepare` places the changed nodes, updates their object mappings and retires
//! the old blocks. The mount's commit trigger and a write's reservation both use this
//! projection of the metadata still to allocate, plus a margin for the next change.

use crate::alloc::{self, Extent};
use crate::btree::MutTree;

use super::{Error, MAX_WRITE_BYTES, Txn};

/// One more operation, at most: a symlink's inode, entry, target attribute and parent,
/// or a creation's records in the catalog.
const ANOTHER_CATALOG_RECORDS: u64 = 6;
/// How many allocation pieces the trigger budgets for in one write. A more fragmented
/// request can still use the mount's commit-and-retry path.
const ANOTHER_WRITE_PIECES: u64 = 4;
/// The most bytes a record takes in a node, key, value and table entry: a catalog
/// record with a 255-byte name and its inode's fields; a physical extent; an
/// object-map mapping.
const CATALOG_RECORD: u64 = 700;
const EXTENT_RECORD: u64 = 64;
const OMAP_RECORD: u64 = 40;

/// The room the next commit has, from `Txn::headroom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Headroom {
    /// The main free queue's node limit; a queue within one node of it is refused.
    pub queue_limit: u16,
    /// The queue's committed nodes.
    pub queue_nodes: u64,
    /// One-block entries the queue still takes beyond the pending retirements, or
    /// `None` when it takes none.
    pub queue_room: Option<u64>,
    /// Metadata blocks a commit now retires to the queue, at most.
    pub retired: u64,
    /// Queue entries another operation and the ensuing commit may add.
    pub retired_after_another: u64,
    /// Blocks a commit now allocates for metadata, at most.
    pub allocated: u64,
    /// Blocks another operation and the ensuing commit may take, including write data.
    pub allocated_after_another: u64,
    /// Free blocks above the floor.
    pub above_floor: u64,
}

impl Headroom {
    /// Whether a commit now would pass the queue's bound and the floor.
    pub fn fits_now(&self) -> bool {
        self.queue_takes(self.retired) && self.allocated <= self.above_floor
    }

    /// Whether a commit after one more operation would still pass both.
    pub fn fits_another(&self) -> bool {
        self.queue_takes(self.retired_after_another)
            && self.allocated_after_another <= self.above_floor
    }

    /// Whether the queue's bound, rather than the floor, stops another operation.
    pub fn queue_is_full(&self) -> bool {
        !self.queue_takes(self.retired_after_another)
    }

    fn queue_takes(&self, entries: u64) -> bool {
        self.queue_room.is_some_and(|room| entries <= room)
    }
}

/// Retired and newly allocated blocks, at most.
#[derive(Clone, Copy, Default)]
struct Cost {
    retired: u64,
    allocated: u64,
}

impl Cost {
    fn add(self, other: Cost) -> Cost {
        Cost {
            retired: self.retired.saturating_add(other.retired),
            allocated: self.allocated.saturating_add(other.allocated),
        }
    }
}

/// How staged records lie in a tree's key order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spread {
    /// Next to one another, as one file's records or new identifiers are.
    Adjacent,
    /// Anywhere: each may touch a leaf of its own.
    Scattered,
}

/// Whether a tree's parents name their children by address, so that changing a node
/// copies its whole path, or through an object map, so that only a split reaches up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Virtual,
    Physical,
}

/// Staged records yet to reach a tree: the leaves they touch at most and their bytes.
#[derive(Clone, Copy, Default)]
struct Batch {
    touched: u64,
    bytes: u64,
}

impl Batch {
    /// `records` of at most `bytes` each. Scattered records touch a leaf each; adjacent
    /// ones a leaf for every half node of their bytes.
    fn new(tree: &MutTree, records: u64, bytes: u64, spread: Spread) -> Batch {
        if records == 0 {
            return Batch::default();
        }
        let total = records.saturating_mul(bytes);
        let touched = match spread {
            Spread::Adjacent => total.div_ceil(half_node(tree)).max(1),
            Spread::Scattered => records,
        };
        Batch {
            touched,
            bytes: total,
        }
    }

    fn and(self, other: Batch) -> Batch {
        Batch {
            touched: self.touched.saturating_add(other.touched),
            bytes: self.bytes.saturating_add(other.bytes),
        }
    }
}

fn half_node(tree: &MutTree) -> u64 {
    u64::from(tree.info().node_size.get() / 2).max(1)
}

/// What `batch` may cost in `tree`. A touched leaf splits at most once before new bytes
/// fill half a node, and every further half node of bytes adds a split. A physical tree
/// copies the path above every touched leaf; a virtual one copies a parent only for a
/// split, plus one path for a cascade. Each copy retires its original, capped by the
/// tree's committed nodes; each copy, each split and a new root allocate a block.
fn cost(tree: &MutTree, kind: Kind, batch: Batch) -> Cost {
    if batch.touched == 0 {
        return Cost::default();
    }
    let nodes = tree.info().node_count.get();
    let above = tree.height().saturating_sub(1);
    let touched = batch.touched.min(nodes.max(1));
    let splits = touched.saturating_add(batch.bytes.checked_div(half_node(tree)).unwrap_or(0));
    let ancestors = match kind {
        Kind::Physical => touched
            .saturating_mul(above)
            .min(nodes)
            .saturating_add(splits),
        Kind::Virtual => splits.saturating_add(above),
    };
    let copies = touched.saturating_add(ancestors);
    Cost {
        retired: copies.min(nodes),
        allocated: copies.saturating_add(splits).saturating_add(1),
    }
}

fn records(tree: &MutTree, kind: Kind, records: u64, bytes: u64, spread: Spread) -> Cost {
    cost(tree, kind, Batch::new(tree, records, bytes, spread))
}

/// What the nodes changed so far cost.
fn changed(tree: &MutTree) -> Cost {
    let mut cost = Cost::default();
    for node in tree.changed_nodes() {
        cost.allocated = cost.allocated.saturating_add(1);
        if node.original().is_some() {
            cost.retired = cost.retired.saturating_add(1);
        }
    }
    let removed = tree.removed_nodes().count() as u64;
    cost.retired = cost.retired.saturating_add(removed);
    cost
}

/// The metadata one more operation may add to a commit. `pieces` is the number of
/// extents the allocator hands to a write before adjacent ranges are merged.
fn operation_cost(catalog: &MutTree, extentref: &MutTree, omap: &MutTree, pieces: u64) -> Cost {
    // Each new piece can replace an old run and merge with a pending neighbor on
    // either side. At the edges of the write, allow for the old run fragments or a
    // new sparse gap, and count the inode and data-stream identifier in the catalog.
    let runs = pieces.saturating_mul(4).saturating_add(2);
    let catalog = records(
        catalog,
        Kind::Virtual,
        ANOTHER_CATALOG_RECORDS.max(runs.saturating_add(2)),
        CATALOG_RECORD,
        Spread::Scattered,
    );
    let extents = records(
        extentref,
        Kind::Physical,
        runs,
        EXTENT_RECORD,
        Spread::Scattered,
    );
    let mappings = records(
        omap,
        Kind::Physical,
        catalog.allocated.saturating_add(catalog.retired),
        OMAP_RECORD,
        Spread::Scattered,
    );
    catalog.add(extents).add(mappings).add(Cost {
        // A replacement can queue one old data run per piece. A run with a length
        // value takes more room than a one-block entry, so allow two entries for it.
        retired: pieces.saturating_mul(2),
        allocated: 0,
    })
}

impl Txn {
    /// The room the next commit has. It stages nothing, and it reads only the committed
    /// main free queue, which is small; it is meant to be asked after every operation.
    pub fn headroom(&self) -> Result<Headroom, Error> {
        let now = self.commit_cost();
        let another = now.add(operation_cost(
            &self.catalog,
            &self.extentref,
            &self.volume_omap.tree,
            ANOTHER_WRITE_PIECES,
        ));
        // An unaligned request can touch one more block than its length alone needs.
        let write_blocks = u64::from(MAX_WRITE_BYTES)
            .saturating_add(self.block_size().saturating_sub(1))
            .div_ceil(self.block_size());
        let (queue_limit, queue_nodes) = self.allocator.main_queue_shape();
        Ok(Headroom {
            queue_limit,
            queue_nodes,
            queue_room: self.allocator.queue_room()?,
            retired: now.retired,
            retired_after_another: another.retired,
            allocated: now.allocated,
            allocated_after_another: another.allocated.saturating_add(write_blocks),
            above_floor: self.allocator.above_floor(),
        })
    }

    /// What a commit now costs in metadata. Data already retired is in the allocator's
    /// pending retirements, which the queue projection starts from.
    fn commit_cost(&self) -> Cost {
        let doc_ids = self.doc_ids.as_ref().map_or_else(Cost::default, changed);
        let virtual_nodes = changed(&self.catalog).add(doc_ids);
        virtual_nodes
            .add(changed(&self.extentref))
            .add(self.mappings(virtual_nodes))
            .add(Cost {
                // The two object-map objects and the volume superblock.
                retired: 3,
                allocated: 3,
            })
            // The container's object map changes the volume superblock's mapping.
            .add(records(
                &self.container_omap.tree,
                Kind::Physical,
                1,
                OMAP_RECORD,
                Spread::Scattered,
            ))
    }

    /// What the mappings of the virtual-tree nodes `catalog` counts, the catalog's and
    /// the document-id index's, cost in the volume's object map: a changed node's
    /// mapping is replaced wherever it lies, and new nodes take consecutive identifiers.
    fn mappings(&self, catalog: Cost) -> Cost {
        let tree = &self.volume_omap.tree;
        let removed = [Some(&self.catalog), self.doc_ids.as_ref()]
            .into_iter()
            .flatten()
            .map(|t| t.removed_nodes().count() as u64)
            .sum::<u64>();
        let new = catalog
            .allocated
            .saturating_sub(catalog.retired.saturating_sub(removed));
        let batch = Batch::new(tree, catalog.retired, OMAP_RECORD, Spread::Scattered)
            .and(Batch::new(tree, new, OMAP_RECORD, Spread::Adjacent));
        changed(tree).add(cost(tree, Kind::Physical, batch))
    }

    pub(crate) fn reserve_write(
        &mut self,
        needs: &[u64],
        hint: Option<u64>,
    ) -> Result<Vec<Vec<Extent>>, alloc::Error> {
        let now = self.commit_cost();
        let extents = self.allocator.alloc_scattered(needs, hint, |pieces| {
            now.add(operation_cost(
                &self.catalog,
                &self.extentref,
                &self.volume_omap.tree,
                pieces as u64,
            ))
            .allocated
        })?;
        self.data_extents.extend(extents.iter().flatten().copied());
        Ok(extents)
    }
}

#[cfg(test)]
mod tests;
