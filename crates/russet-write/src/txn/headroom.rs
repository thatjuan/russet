//! How much room the next commit has before the main free queue's bound or the
//! free-space floor refuses it (issue 127).
//!
//! `Txn::prepare` retires the old copy of every metadata object it rewrites to the main
//! free queue and allocates a new block for each. Before it runs, the catalog changes
//! that staged file data will make, and the object-map paths every changed catalog node
//! will rewrite, are not yet known, so `Txn::headroom` bounds them from above: every
//! staged record may split its leaf up to the root, every changed catalog node may
//! rewrite a whole object-map path, and no retired block coalesces with another. How
//! many entries the queue still takes is found once per transaction by rehearsing the
//! append on a copy of the committed queue. The bound is never below what `prepare`
//! does; a test checks it.

use crate::btree::MutTree;

use super::{Error, Txn};

/// One more operation, at most: a symlink's inode, entry, target attribute and parent,
/// or a write's extent records and inode, in the catalog; a write's physical extents
/// in the extent-reference tree.
const ANOTHER_CATALOG_RECORDS: u64 = 6;
const ANOTHER_EXTENT_RECORDS: u64 = 4;
/// Catalog records a staged file adds at prepare beyond one per pending run: its inode
/// and its data-stream identifier.
const FILE_RECORDS: u64 = 2;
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
    /// Blocks a commit now retires to the queue, at most.
    pub retired: u64,
    /// The same after one more operation.
    pub retired_after_another: u64,
    /// Blocks a commit now allocates for metadata, at most.
    pub allocated: u64,
    /// The same after one more operation.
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

impl Txn {
    /// The room the next commit has. It stages nothing, and it reads only the committed
    /// main free queue, which is small; it is meant to be asked after every operation.
    pub fn headroom(&self) -> Result<Headroom, Error> {
        let now = self.cost();
        let another = now.add(self.cost_of_another());
        let (queue_limit, queue_nodes) = self.allocator.main_queue_shape();
        Ok(Headroom {
            queue_limit,
            queue_nodes,
            queue_room: self.allocator.queue_room()?,
            retired: now.retired,
            retired_after_another: another.retired,
            allocated: now.allocated,
            allocated_after_another: another.allocated,
            above_floor: self.allocator.above_floor(),
        })
    }

    /// What a commit now costs in metadata. Data already retired is in the allocator's
    /// pending retirements, which the queue projection starts from.
    fn cost(&self) -> Cost {
        // The records staged file data adds at prepare: each file's catalog records lie
        // together, its physical extents anywhere.
        let (mut file_catalog, mut file_extents) = (Batch::default(), Batch::default());
        for file in self.files.values() {
            let runs = file.staged_runs();
            let records = runs.saturating_add(FILE_RECORDS);
            file_catalog = file_catalog.and(Batch::new(
                &self.catalog,
                records,
                CATALOG_RECORD,
                Spread::Adjacent,
            ));
            file_extents = file_extents.and(Batch::new(
                &self.extentref,
                runs,
                EXTENT_RECORD,
                Spread::Scattered,
            ));
        }
        let catalog = changed(&self.catalog).add(cost(&self.catalog, Kind::Virtual, file_catalog));
        let extents =
            changed(&self.extentref).add(cost(&self.extentref, Kind::Physical, file_extents));
        catalog
            .add(extents)
            .add(self.mappings(catalog))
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

    /// What the mappings of the catalog nodes `catalog` counts cost in the volume's
    /// object map: a changed node's mapping is replaced wherever it lies, and new
    /// nodes take consecutive identifiers.
    fn mappings(&self, catalog: Cost) -> Cost {
        let tree = &self.volume_omap.tree;
        let new = catalog.allocated.saturating_sub(catalog.retired);
        let batch = Batch::new(tree, catalog.retired, OMAP_RECORD, Spread::Scattered)
            .and(Batch::new(tree, new, OMAP_RECORD, Spread::Adjacent));
        changed(tree).add(cost(tree, Kind::Physical, batch))
    }

    /// What one more operation may add to a commit.
    fn cost_of_another(&self) -> Cost {
        let catalog = records(
            &self.catalog,
            Kind::Virtual,
            ANOTHER_CATALOG_RECORDS,
            CATALOG_RECORD,
            Spread::Scattered,
        );
        let extents = records(
            &self.extentref,
            Kind::Physical,
            ANOTHER_EXTENT_RECORDS,
            EXTENT_RECORD,
            Spread::Scattered,
        );
        catalog.add(extents).add(records(
            &self.volume_omap.tree,
            Kind::Physical,
            catalog.allocated,
            OMAP_RECORD,
            Spread::Scattered,
        ))
    }
}

#[cfg(test)]
mod tests;
