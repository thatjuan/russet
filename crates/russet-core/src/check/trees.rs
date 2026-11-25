//! Walking a B-tree node by node. Every node is read and verified, its header checked
//! against the identifier that led to it, and its keys checked to be in order, the first
//! equal to its parent's key for it and the last below the next. Only the root may be
//! empty. The tree info's key and node counts are checked once the walk ends.

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::btree::{FixedSizes, KeyCmp, MAX_DEPTH, Node, read_root};
use crate::device::Blocks;
use crate::ondisk::object::{OBJ_STORAGE_MASK, TYPE_BTREE, TYPE_BTREE_NODE, TYPE_MASK};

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

/// A node waiting to be read, with the key range its parent allows it.
struct Pending {
    oid: u64,
    level: u16,
    low: Vec<u8>,
    high: Option<Vec<u8>>,
}

impl Tree<'_> {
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
            self.check_header(&node, &pending, addr, findings);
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

    fn check_header(&self, node: &Node, pending: &Pending, addr: u64, findings: &mut Findings) {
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
