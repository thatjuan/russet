//! Walking a B-tree node by node. Every node is read and verified, its header checked
//! against the identifier that led to it, and its keys checked to be in order, the first
//! equal to its parent's key for it and the last below the next. Only the root may be
//! empty. The tree info's key and node counts are checked once the walk ends.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use crate::btree::{FixedSizes, KeyCmp, MAX_DEPTH, Node, read_root};
use crate::device::Blocks;
use crate::ondisk::object::{OBJ_STORAGE_MASK, TYPE_BTREE, TYPE_BTREE_NODE, TYPE_MASK};
use crate::ondisk::spaceman::TYPE_SPACEMAN_FREE_QUEUE;

use super::{Findings, Invariant};

/// How a tree's child identifiers are stored, and so what a node's header must say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Storage {
    /// Identifiers are block addresses.
    Physical,
    /// Identifiers go through an object map.
    Virtual,
    /// Identifiers go through the checkpoint's mappings.
    Ephemeral,
}

impl Storage {
    fn bits(self) -> u32 {
        match self {
            Storage::Virtual => 0,
            Storage::Physical => 0x4000_0000,
            Storage::Ephemeral => 0x8000_0000,
        }
    }
}

/// A tree to walk.
pub(crate) struct Tree<'a> {
    /// Names the tree in findings, such as "catalog of volume 0".
    pub what: String,
    pub blocks: &'a Blocks,
    /// The block an identifier names, or `None` when nothing maps it.
    pub resolve: &'a dyn Fn(u64) -> Option<u64>,
    pub cmp: &'a KeyCmp,
    pub storage: Storage,
    /// The subtype every node's header carries.
    pub subtype: u32,
    /// The checkpoint's xid: no node may be newer.
    pub max_xid: u64,
}

/// What a walk saw: the address of every node it read, and the node size.
pub(crate) struct Walked {
    pub nodes: Vec<u64>,
    pub node_size: u64,
}

#[derive(Default)]
pub(super) struct DeltaWalk {
    pub nodes: Vec<(u64, u64)>,
    pub records: Vec<(Vec<u8>, Vec<u8>)>,
    frontier: Vec<Pending>,
    counts: (u64, u64),
    node_size: u64,
    sizes: Option<FixedSizes>,
}

impl DeltaWalk {
    pub(super) fn compare(&self, old: &Self, tree: &Tree<'_>, findings: &mut Findings) {
        let edge = |node: &Pending| (node.oid, node.level, node.low.clone());
        if !self
            .frontier
            .iter()
            .map(edge)
            .eq(old.frontier.iter().map(edge))
        {
            findings.add(
                Invariant::Trees,
                None,
                None,
                format!(
                    "{}: unchanged subtrees moved, disappeared or changed their first key",
                    tree.what
                ),
            );
        } else {
            for (new, old) in self.frontier.iter().zip(&old.frontier) {
                if let Some(high) = &new.high
                    && old
                        .high
                        .as_ref()
                        .is_none_or(|was| (tree.cmp)(high, was).is_lt())
                {
                    // A neighboring edit tightened this subtree's upper bound.
                    // Only its right edge can cross the new boundary.
                    tree.check_right_edge(new, self.node_size, self.sizes, findings);
                }
            }
        }
        let agrees = |new: u64, old: u64, seen: usize, was: usize| {
            new.checked_sub(seen as u64)
                .is_some_and(|n| Some(n) == old.checked_sub(was as u64))
        };
        if !agrees(
            self.counts.0,
            old.counts.0,
            self.nodes.len(),
            old.nodes.len(),
        ) || !agrees(
            self.counts.1,
            old.counts.1,
            self.records.len(),
            old.records.len(),
        ) {
            findings.add(
                Invariant::Trees,
                None,
                None,
                format!(
                    "{}: tree info counts disagree with the changed nodes or records",
                    tree.what
                ),
            );
        }
    }
}

/// A node waiting to be read, with the key range its parent allows it.
struct Pending {
    oid: u64,
    level: u16,
    low: Vec<u8>,
    high: Option<Vec<u8>>,
}

impl Tree<'_> {
    /// Walks only nodes identified by the write set (or the corresponding retirements).
    /// Unchanged child IDs remain in the frontier and must match between the walks.
    pub(super) fn walk_delta(
        &self,
        root: u64,
        changed: impl Fn(u64) -> bool,
        bridges: &HashSet<u64>,
        exact_xid: bool,
        findings: &mut Findings,
    ) -> DeltaWalk {
        let mut result = DeltaWalk::default();
        let Some(addr) = self.resolve_or_report(root, findings) else {
            return result;
        };
        let root_node = match read_root(self.blocks, addr) {
            Ok(node) => node,
            Err(err) => {
                findings.add(
                    Invariant::Objects,
                    Some(addr),
                    Some(root),
                    format!("{} root: {err}", self.what),
                );
                return result;
            }
        };
        let Some(info) = root_node.info() else {
            return result;
        };
        let sizes = match (info.key_size.get(), info.val_size.get()) {
            (0, _) | (_, 0) => None,
            (key, val) => Some(FixedSizes {
                key: key as usize,
                val: val as usize,
            }),
        };
        let len = u64::from(info.node_size.get());
        result.node_size = len;
        result.sizes = sizes;
        result.counts = (info.node_count.get(), info.key_count.get());
        let mut seen = HashSet::new();
        let mut stack = vec![(
            Pending {
                oid: root,
                level: root_node.level(),
                low: Vec::new(),
                high: None,
            },
            Some((addr, root_node)),
        )];
        while let Some((pending, loaded)) = stack.pop() {
            if !seen.insert(pending.oid) {
                findings.add(
                    Invariant::Trees,
                    None,
                    Some(pending.oid),
                    format!("{}: identifier reached twice", self.what),
                );
                continue;
            }
            let rewritten = changed(pending.oid);
            if !rewritten && !bridges.contains(&pending.oid) {
                result.frontier.push(pending);
                continue;
            }
            let Some((addr, node)) = loaded.or_else(|| self.load(&pending, len, sizes, findings))
            else {
                continue;
            };
            self.check_header(&node, &pending, addr, sizes, findings);
            if exact_xid && rewritten && node.header().is_none_or(|h| h.xid.get() != self.max_xid) {
                findings.add(
                    Invariant::Objects,
                    Some(addr),
                    Some(pending.oid),
                    format!(
                        "{}: rewritten node must carry xid {}",
                        self.what, self.max_xid
                    ),
                );
            }
            self.check_keys(&node, &pending, addr, findings);
            if rewritten {
                result.nodes.push((pending.oid, addr));
            }
            if node.is_leaf() {
                result.records.extend(
                    (0..node.len())
                        .filter_map(|i| Some((node.key(i)?.to_vec(), node.value(i)?.to_vec()))),
                );
            } else if pending.level >= MAX_DEPTH || pending.level == 0 {
                findings.add(
                    Invariant::Trees,
                    Some(addr),
                    Some(pending.oid),
                    format!("{}: invalid index level {}", self.what, pending.level),
                );
            } else {
                for i in (0..node.len()).rev() {
                    let (Some(key), Some(oid)) = (node.key(i), node.child(i)) else {
                        findings.add(
                            Invariant::Trees,
                            Some(addr),
                            Some(pending.oid),
                            format!("{}: invalid child at entry {i}", self.what),
                        );
                        continue;
                    };
                    let high = node
                        .key(i.saturating_add(1))
                        .map(<[u8]>::to_vec)
                        .or_else(|| pending.high.clone());
                    stack.push((
                        Pending {
                            oid,
                            level: pending.level.saturating_sub(1),
                            low: key.to_vec(),
                            high,
                        },
                        None,
                    ));
                }
            }
        }
        result
    }

    fn check_right_edge(
        &self,
        boundary: &Pending,
        node_size: u64,
        sizes: Option<FixedSizes>,
        findings: &mut Findings,
    ) {
        let mut pending = Pending {
            oid: boundary.oid,
            level: boundary.level,
            low: boundary.low.clone(),
            high: boundary.high.clone(),
        };
        while let Some((addr, node)) = self.load(&pending, node_size, sizes, findings) {
            self.check_header(&node, &pending, addr, sizes, findings);
            self.check_keys(&node, &pending, addr, findings);
            if node.is_leaf() || node.level() == 0 {
                break;
            }
            let last = node.len().saturating_sub(1);
            let (Some(oid), Some(low)) = (node.child(last), node.key(last)) else {
                break;
            };
            pending = Pending {
                oid,
                level: node.level().saturating_sub(1),
                low: low.to_vec(),
                high: pending.high,
            };
        }
    }

    /// A virtual child can be remapped without rewriting its ancestors. Route each
    /// changed node's first key through the normal child IDs to find those paths.
    pub(super) fn virtual_paths(
        &self,
        root: u64,
        changed: &BTreeMap<u64, u64>,
        findings: &mut Findings,
    ) -> HashSet<u64> {
        let mut found = HashSet::new();
        let Some(addr) = self.resolve_or_report(root, findings) else {
            return found;
        };
        let Ok(root_node) = read_root(self.blocks, addr) else {
            return found; // The delta walk reports the root error.
        };
        let mut loaded = BTreeMap::from([(root, root_node)]);
        for (&oid, &at) in changed {
            if oid == root {
                continue;
            }
            let target = self
                .blocks
                .read(
                    at,
                    self.blocks.block_size() as usize,
                    "changed catalog node",
                )
                .and_then(|b| Node::decode(at, b, None));
            let Ok(target) = target else {
                findings.add(
                    Invariant::Objects,
                    Some(at),
                    Some(oid),
                    "cannot decode changed catalog node".into(),
                );
                continue;
            };
            let Some(key) = target.key(0) else {
                findings.add(
                    Invariant::Trees,
                    Some(at),
                    Some(oid),
                    "a changed catalog node below the root is empty".into(),
                );
                continue;
            };
            let mut parent = root;
            while parent != oid {
                let Some(node) = loaded.get(&parent) else {
                    break;
                };
                if node.level() > MAX_DEPTH || node.level() <= target.level() || node.is_leaf() {
                    break;
                }
                found.insert(parent);
                let index = (0..node.len())
                    .take_while(|&i| node.key(i).is_some_and(|k| !(self.cmp)(k, key).is_gt()))
                    .count()
                    .saturating_sub(1);
                let Some(child) = node.child(index) else {
                    break;
                };
                if child != oid && !loaded.contains_key(&child) {
                    let pending = Pending {
                        oid: child,
                        level: node.level().saturating_sub(1),
                        low: Vec::new(),
                        high: None,
                    };
                    let Some((_, child_node)) = self.load(
                        &pending,
                        u64::from(self.blocks.block_size()),
                        None,
                        findings,
                    ) else {
                        break;
                    };
                    loaded.insert(child, child_node);
                }
                parent = child;
            }
            if parent != oid {
                findings.add(
                    Invariant::Mappings,
                    Some(at),
                    Some(oid),
                    "changed catalog node is outside the path for its first key".into(),
                );
            }
        }
        found
    }

    /// Walks the tree whose root has identifier `root`, calling `leaf` with each record
    /// and the address of its node, in key order.
    pub fn walk(
        &self,
        root: u64,
        findings: &mut Findings,
        mut leaf: impl FnMut(&[u8], &[u8], u64, &mut Findings),
    ) -> Walked {
        let mut walked = Walked {
            nodes: Vec::new(),
            node_size: 0,
        };
        let Some(addr) = self.resolve_or_report(root, findings) else {
            return walked;
        };
        let root_node = match read_root(self.blocks, addr) {
            Ok(node) => node,
            Err(err) => {
                findings.add(
                    Invariant::Objects,
                    Some(addr),
                    Some(root),
                    format!("{} root: {err}", self.what),
                );
                return walked;
            }
        };
        let Some(info) = root_node.info().copied() else {
            return walked;
        };
        walked.node_size = u64::from(info.node_size.get());
        let sizes = {
            let (key, val) = (info.key_size.get() as usize, info.val_size.get() as usize);
            (key != 0 && val != 0).then_some(FixedSizes { key, val })
        };
        let mut seen = HashSet::new();
        let mut keys = 0u64;
        let mut stack = vec![(
            Pending {
                oid: root,
                level: root_node.level(),
                low: Vec::new(),
                high: None,
            },
            Some((addr, root_node)),
        )];
        while let Some((pending, loaded)) = stack.pop() {
            let (addr, node) = match loaded {
                Some(found) => found,
                None => match self.load(&pending, walked.node_size, sizes, findings) {
                    Some(found) => found,
                    None => continue,
                },
            };
            // The header first: a mapping to another node shows as that node's identifier.
            self.check_header(&node, &pending, addr, sizes, findings);
            if !seen.insert(addr) {
                let msg = format!("{}: node reached twice", self.what);
                findings.add(Invariant::Allocation, Some(addr), Some(pending.oid), msg);
                continue;
            }
            walked.nodes.push(addr);
            self.check_keys(&node, &pending, addr, findings);
            if node.is_leaf() {
                keys = keys.saturating_add(node.len() as u64);
                for i in 0..node.len() {
                    if let (Some(k), Some(v)) = (node.key(i), node.value(i)) {
                        leaf(k, v, addr, findings);
                    }
                }
                continue;
            }
            if pending.level >= MAX_DEPTH {
                findings.add(
                    Invariant::Trees,
                    Some(addr),
                    None,
                    format!("{}: deeper than {MAX_DEPTH} levels", self.what),
                );
                continue;
            }
            // Children are pushed last first, so the walk visits them in key order.
            for i in (0..node.len()).rev() {
                let (Some(key), Some(child)) = (node.key(i), node.child(i)) else {
                    continue;
                };
                let high = match node.key(i.saturating_add(1)) {
                    Some(next) => Some(next.to_vec()),
                    None => pending.high.clone(),
                };
                let next = Pending {
                    oid: child,
                    level: node.level().saturating_sub(1),
                    low: key.to_vec(),
                    high,
                };
                stack.push((next, None));
            }
        }
        if keys != info.key_count.get() {
            let msg = format!(
                "{}: the tree info counts {} records, the leaves hold {keys}",
                self.what,
                info.key_count.get()
            );
            findings.add(Invariant::Trees, Some(addr), None, msg);
        }
        let nodes = walked.nodes.len() as u64;
        if nodes != info.node_count.get() {
            let msg = format!(
                "{}: the tree info counts {} nodes, the walk found {nodes}",
                self.what,
                info.node_count.get()
            );
            findings.add(Invariant::Trees, Some(addr), None, msg);
        }
        walked
    }

    fn resolve_or_report(&self, oid: u64, findings: &mut Findings) -> Option<u64> {
        let found = (self.resolve)(oid);
        if found.is_none() {
            findings.add(
                Invariant::Mappings,
                None,
                Some(oid),
                format!("{}: identifier {oid:#x} has no mapping", self.what),
            );
        }
        found
    }

    fn load(
        &self,
        pending: &Pending,
        node_size: u64,
        sizes: Option<FixedSizes>,
        findings: &mut Findings,
    ) -> Option<(u64, Node)> {
        let addr = self.resolve_or_report(pending.oid, findings)?;
        let len = usize::try_from(node_size).ok()?;
        let node = self
            .blocks
            .read(addr, len, "B-tree node")
            .and_then(|bytes| Node::decode(addr, bytes, sizes));
        match node {
            Ok(node) if node.level() == pending.level && !node.is_root() => Some((addr, node)),
            Ok(node) => {
                let msg = format!(
                    "{}: node at level {} (root: {}) where level {} was expected",
                    self.what,
                    node.level(),
                    node.is_root(),
                    pending.level
                );
                findings.add(Invariant::Trees, Some(addr), Some(pending.oid), msg);
                None
            }
            Err(err) => {
                findings.add(
                    Invariant::Objects,
                    Some(addr),
                    Some(pending.oid),
                    format!("{}: {err}", self.what),
                );
                None
            }
        }
    }

    fn check_header(
        &self,
        node: &Node,
        pending: &Pending,
        addr: u64,
        sizes: Option<FixedSizes>,
        findings: &mut Findings,
    ) {
        let ghosts = self.subtype == TYPE_SPACEMAN_FREE_QUEUE;
        if let Some(capacity) = sizes.and_then(|s| fixed_toc(s, node))
            && !table_ok(node.toc_len(), node.len(), capacity, ghosts)
        {
            let want = if ghosts { "at least " } else { "" };
            let msg = format!(
                "{}: table of contents of {} bytes, where a fixed-size node at level {} has \
                 {want}{capacity}",
                self.what,
                node.toc_len(),
                node.level()
            );
            findings.add(Invariant::Trees, Some(addr), Some(pending.oid), msg);
        }
        let Some(header) = node.header() else {
            return;
        };
        let expected_oid = match self.storage {
            Storage::Physical => addr,
            Storage::Virtual | Storage::Ephemeral => pending.oid,
        };
        if header.oid.get() != expected_oid {
            // A virtual identifier that maps to a block carrying another identifier.
            let invariant = match self.storage {
                Storage::Physical => Invariant::Objects,
                _ => Invariant::Mappings,
            };
            let msg = format!(
                "{}: node carries identifier {:#x}, reached as {expected_oid:#x}",
                self.what,
                header.oid.get()
            );
            findings.add(invariant, Some(addr), Some(pending.oid), msg);
        }
        let xid = header.xid.get();
        if xid == 0 || xid > self.max_xid {
            let msg = format!("{}: node xid {xid} outside 1..={}", self.what, self.max_xid);
            findings.add(Invariant::Objects, Some(addr), Some(pending.oid), msg);
        }
        let type_and_flags = header.type_and_flags.get();
        let kind = if node.is_root() {
            TYPE_BTREE
        } else {
            TYPE_BTREE_NODE
        };
        if type_and_flags & TYPE_MASK != kind
            || type_and_flags & OBJ_STORAGE_MASK != self.storage.bits()
        {
            let msg = format!("{}: node type {type_and_flags:#x}", self.what);
            findings.add(Invariant::Objects, Some(addr), Some(pending.oid), msg);
        }
        if header.subtype.get() != self.subtype {
            let msg = format!(
                "{}: node subtype {:#x}, expected {:#x}",
                self.what,
                header.subtype.get(),
                self.subtype
            );
            findings.add(Invariant::Objects, Some(addr), Some(pending.oid), msg);
        }
    }

    /// Keys strictly increase within the node, the first equals the parent's key for it,
    /// and the last is below the parent's next key. Only a root may hold no entries:
    /// `fsck_apfs` rejects an empty node below it.
    fn check_keys(&self, node: &Node, pending: &Pending, addr: u64, findings: &mut Findings) {
        let cmp = self.cmp;
        if node.is_empty() && !node.is_root() {
            findings.add(
                Invariant::Trees,
                Some(addr),
                Some(pending.oid),
                format!("{}: a node below the root with no entries", self.what),
            );
        }
        let mut previous: Option<&[u8]> = None;
        for i in 0..node.len() {
            let Some(key) = node.key(i) else {
                continue;
            };
            if let Some(prev) = previous
                && cmp(prev, key) != Ordering::Less
            {
                findings.add(
                    Invariant::Trees,
                    Some(addr),
                    None,
                    format!(
                        "{}: keys {} and {i} out of order",
                        self.what,
                        i.saturating_sub(1)
                    ),
                );
            }
            // `fsck_apfs` wants an index entry's key equal to its child's first key, not
            // only at or below it ("minkey is less than index 0 (should be equal)").
            if i == 0 && !pending.low.is_empty() && cmp(key, &pending.low) != Ordering::Equal {
                findings.add(
                    Invariant::Trees,
                    Some(addr),
                    None,
                    format!("{}: first key differs from its parent's key", self.what),
                );
            }
            if let Some(high) = &pending.high
                && cmp(key, high) != Ordering::Less
            {
                findings.add(
                    Invariant::Trees,
                    Some(addr),
                    None,
                    format!("{}: key {i} not below the parent's next key", self.what),
                );
            }
            previous = Some(key);
        }
    }
}

/// Whether a fixed-size node's table of contents of `toc` bytes, holding `entries`, is
/// one macOS writes for a table of `capacity`. An object map's tables are exactly the
/// capacity. A free queue's leaves hold ghosts, entries without values, and macOS grows
/// their tables past the capacity in steps of eight entries as they fill (608 to 704
/// bytes seen after macOS 27 and 26 wrote round-trip images, which `fsck_apfs` passed),
/// so there a table is at least the capacity, whole steps of eight, and room for its
/// entries.
fn table_ok(toc: usize, entries: usize, capacity: usize, ghosts: bool) -> bool {
    const STEP: usize = 8 * 4;
    if !ghosts {
        return toc == capacity;
    }
    toc >= capacity && toc.is_multiple_of(STEP) && entries.saturating_mul(4) <= toc
}

/// The table of contents macOS gives a node of a fixed-size tree: room for as many
/// entries as the node could hold, rounded up to four, an index entry's value being its
/// child's 8-byte identifier (a document-id index's root leaf has 250 rounded to 252,
/// docs/format/document-ids.md). Every fixed-size node of the fixtures has it, and
/// `fsck_apfs` rejects an object-map index root without it ("invalid btn_table_space").
/// A free queue's leaves may grow past it (`table_ok`).
fn fixed_toc(sizes: FixedSizes, node: &Node) -> Option<usize> {
    const NODE_HEADER: usize = 56;
    const FOOTER: usize = 40;
    const ENTRY: usize = 4;
    let footer = if node.is_root() { FOOTER } else { 0 };
    let space = node.size().checked_sub(NODE_HEADER)?.checked_sub(footer)?;
    let val = if node.is_leaf() {
        sizes.val
    } else {
        size_of::<u64>()
    };
    let entries = space.checked_div(sizes.key.checked_add(val)?.checked_add(ENTRY)?)?;
    entries.checked_next_multiple_of(4)?.checked_mul(ENTRY)
}

#[cfg(test)]
mod table_tests {
    use super::table_ok;

    #[test]
    fn free_queue_tables_may_grow_past_their_capacity_as_macos_grows_them() {
        // An object map: exactly the capacity.
        assert!(table_ok(448, 100, 448, false));
        assert!(!table_ok(480, 100, 448, false));
        // A main free queue's leaf as macOS 27 and 26 left them: 576 to 704 bytes.
        for toc in [576, 608, 640, 672, 704] {
            assert!(table_ok(toc, toc / 4, 576, true), "{toc}");
        }
        assert!(!table_ok(544, 100, 576, true));
        assert!(!table_ok(620, 100, 576, true));
        assert!(!table_ok(608, 153, 576, true));
    }
}
