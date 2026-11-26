use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use russet_core::btree::{KeyCmp, MAX_DEPTH, Node};
use russet_core::device::{AlignedBuf, Blocks};
use russet_core::ondisk::btree::{NODE_FIXED_KV_SIZE, NODE_LEAF, NODE_ROOT};
use russet_core::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK, TYPE_MASK};
use russet_core::ondisk::spaceman::FreeQueueKey;
use russet_core::ondisk::{BtreeInfo, ObjHeader};
use zerocopy::FromBytes;

use super::{Error, NodeBuilder, Record};

const OBJ_EPHEMERAL: u32 = 0x8000_0000;

/// The namespace used in child pointers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    Virtual,
    Physical,
    Ephemeral,
}

/// An identity in this view. New IDs are local to the tree until placement assigns
/// them an object ID or block address. A physical node keeps its original identity
/// here even when placement gives it a new block address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeId {
    Existing(u64),
    New(u64),
}

/// The original identifier and block of a committed node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeLocation {
    pub oid: u64,
    pub block: u64,
}

/// In-memory changes above a committed tree. Loading reads the tree once to check
/// its shape and count its leaf key/value lengths. It retains the decoded nodes as
/// read-only backing. Edits copy the entries of only the nodes on the affected path.
#[derive(Clone)]
pub struct MutTree {
    committed: Arc<BTreeMap<u64, Node>>,
    changed: BTreeMap<NodeId, TreeNode>,
    removed: BTreeSet<u64>,
    root: NodeId,
    next_id: u64,
    cmp: Arc<KeyCmp>,
    builder: NodeBuilder,
    object: ObjHeader,
    storage: Storage,
    info: BtreeInfo,
    lengths: LengthCounts,
    undo: Option<Undo>,
}

#[derive(Clone)]
struct Undo {
    changed: BTreeMap<NodeId, Option<TreeNode>>,
    removed: Vec<u64>,
    next_id: u64,
    info: BtreeInfo,
    lengths: LengthCounts,
}

impl MutTree {
    /// Loads a one-block-per-node tree. The resolver maps committed child IDs to
    /// device blocks. Physical trees use the identity resolver (`Ok`).
    pub fn load(
        blocks: &Blocks,
        root: u64,
        max_key_len: usize,
        cmp: impl Fn(&[u8], &[u8]) -> Ordering + Send + Sync + 'static,
        resolve: impl Fn(u64) -> russet_core::Result<u64>,
    ) -> Result<Self, Error> {
        let read = |oid, sizes| -> Result<Node, Error> {
            let addr = resolve(oid)?;
            let bytes = blocks.read(addr, blocks.block_size() as usize, "writable B-tree node")?;
            Ok(Node::decode(addr, bytes, sizes)?)
        };
        let root_node = read(root, None)?;
        let info = *root_node
            .info()
            .ok_or(Error::InvalidNode("missing root footer"))?;
        let builder = NodeBuilder::new(&info, max_key_len)?;
        if builder.size != blocks.block_size() as usize {
            return Err(Error::Layout("multiple blocks per node"));
        }
        let object = *root_node
            .header()
            .ok_or(Error::InvalidNode("missing object header"))?;
        let storage = match object.type_and_flags.get() & OBJ_STORAGE_MASK {
            0 => Storage::Virtual,
            OBJ_PHYSICAL => Storage::Physical,
            OBJ_EPHEMERAL => Storage::Ephemeral,
            _ => return Err(Error::Layout("object storage type")),
        };
        let mut tree = Self {
            committed: Arc::default(),
            changed: BTreeMap::new(),
            removed: BTreeSet::new(),
            root: NodeId::Existing(root),
            next_id: 0,
            cmp: Arc::new(cmp),
            undo: None,
            builder,
            object,
            storage,
            info,
            lengths: LengthCounts::default(),
        };
        let mut committed = BTreeMap::new();
        let mut pending = vec![(root, root_node.level(), None)];
        let mut first = Some(root_node);
        let mut last_leaf_key: Option<Vec<u8>> = None;
        let mut keys = 0u64;
        while let Some((oid, level, separator)) = pending.pop() {
            let node = match first.take() {
                Some(root) => root,
                None => read(oid, tree.builder.fixed)?,
            };
            tree.validate_node(oid, level, separator.as_deref(), &node)?;
            if node.is_leaf() {
                if let Some(key) = node.key(0) {
                    if last_leaf_key
                        .as_ref()
                        .is_some_and(|last| (tree.cmp)(last, key) != Ordering::Less)
                    {
                        return Err(Error::InvalidNode("leaf key ranges overlap"));
                    }
                    last_leaf_key = node
                        .len()
                        .checked_sub(1)
                        .and_then(|i| node.key(i))
                        .map(<[u8]>::to_vec);
                }
                for i in 0..node.len() {
                    tree.lengths.add(Lengths::new(
                        key_at(&node, i)?.len(),
                        value_at(&node, i)?.len(),
                    )?)?;
                }
                keys = add_count(keys, node.len() as u64)?;
            } else {
                let child_level = level
                    .checked_sub(1)
                    .ok_or(Error::InvalidNode("index level"))?;
                for i in (0..node.len()).rev() {
                    let child = node.child(i).ok_or(Error::InvalidNode("missing child"))?;
                    pending.push((child, child_level, Some(key_at(&node, i)?.to_vec())));
                }
            }
            if committed.insert(oid, node).is_some() {
                return Err(Error::InvalidNode("repeated child"));
            }
        }
        if keys != tree.info.key_count.get() || committed.len() as u64 != tree.info.node_count.get()
        {
            return Err(Error::InvalidNode("root key or node count"));
        }
        tree.committed = Arc::new(committed);
        tree.lengths.set_maxima(&mut tree.info);
        Ok(tree)
    }

    fn validate_node(
        &self,
        oid: u64,
        level: u16,
        separator: Option<&[u8]>,
        node: &Node,
    ) -> Result<(), Error> {
        let root = NodeId::Existing(oid) == self.root;
        let header = node
            .header()
            .ok_or(Error::InvalidNode("missing object header"))?;
        let flags = (if root { NODE_ROOT } else { 0 })
            | (if level == 0 { NODE_LEAF } else { 0 })
            | (if self.builder.fixed.is_some() {
                NODE_FIXED_KV_SIZE
            } else {
                0
            });
        if node.level() != level
            || node.flags() != flags
            || (node.is_empty() && !(root && level == 0))
        {
            return Err(Error::InvalidNode(
                "node flags, level or empty non-root node",
            ));
        }
        if header.oid.get() != oid
            || (self.storage == Storage::Physical && node.addr() != oid)
            || header.subtype != self.object.subtype
            || (header.type_and_flags.get() & !TYPE_MASK)
                != (self.object.type_and_flags.get() & !TYPE_MASK)
        {
            return Err(Error::InvalidNode("node object identity or type"));
        }
        if separator.is_some_and(|first| node.key(0) != Some(first)) {
            return Err(Error::InvalidNode(
                "separator differs from the child's first key",
            ));
        }
        let mut previous = None;
        for i in 0..node.len() {
            let key = key_at(node, i)?;
            if previous.is_some_and(|p| (self.cmp)(p, key) != Ordering::Less) {
                return Err(Error::InvalidNode("keys are not strictly ordered"));
            }
            let val = value_at(node, i)?;
            self.builder
                .check_record(key.len(), self.value_len(val), node.is_leaf())?;
            previous = Some(key);
        }
        Ok(())
    }

    fn value_len(&self, val: &[u8]) -> Option<usize> {
        (!self.builder.ghosts() || !val.is_empty()).then_some(val.len())
    }

    pub fn storage(&self) -> Storage {
        self.storage
    }

    pub(crate) fn height(&self) -> u64 {
        let root = self.root;
        let level = self.changed.get(&root).map(|node| node.level).or_else(|| {
            let NodeId::Existing(oid) = root else {
                return None;
            };
            self.committed.get(&oid).map(Node::level)
        });
        u64::from(level.unwrap_or_default()).saturating_add(1)
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Counts and current leaf key/value maxima, including staged edits.
    pub fn info(&self) -> &BtreeInfo {
        &self.info
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Record>, Error> {
        let mut id = self.root;
        loop {
            let node = self.node(id)?;
            if node.level == 0 {
                let pos = node
                    .entries
                    .partition_point(|e| (self.cmp)(&e.key, key) == Ordering::Less);
                return node
                    .entries
                    .get(pos)
                    .filter(|e| (self.cmp)(&e.key, key) == Ordering::Equal)
                    .map(TreeEntry::record)
                    .transpose();
            }
            id = node
                .entries
                .get(self.branch(&node, key))
                .ok_or(Error::InvalidNode("missing branch"))?
                .child()?;
        }
    }

    /// The last leaf record whose key is at most `key`.
    pub(crate) fn at_or_before(&self, key: &[u8]) -> Result<Option<Record>, Error> {
        let mut id = self.root;
        loop {
            let node = self.node(id)?;
            let end = node
                .entries
                .partition_point(|e| (self.cmp)(&e.key, key) != Ordering::Greater);
            let Some(entry) = end.checked_sub(1).and_then(|i| node.entries.get(i)) else {
                return Ok(None);
            };
            if node.level == 0 {
                return entry.record().map(Some);
            }
            id = entry.child()?;
        }
    }

    /// Current leaf records in key order, including ghosts.
    pub fn records(&self) -> Result<Vec<Record>, Error> {
        let mut out = Vec::new();
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            let node = self.node(id)?;
            if node.level == 0 {
                for entry in node.entries {
                    out.push(entry.record()?);
                }
            } else {
                for entry in node.entries.iter().rev() {
                    stack.push(entry.child()?);
                }
            }
        }
        Ok(out)
    }

    /// Visits the current leaf records in key order, staged edits included, from the
    /// first key not below `from`, for as long as `visit` returns true. Reads only the
    /// nodes on the way.
    pub fn scan(&self, from: &[u8], mut visit: impl FnMut(&Record) -> bool) -> Result<(), Error> {
        self.scan_node(self.root, from, &mut visit).map(drop)
    }

    /// `scan` below `id`; false once `visit` has asked to stop.
    fn scan_node(
        &self,
        id: NodeId,
        from: &[u8],
        visit: &mut dyn FnMut(&Record) -> bool,
    ) -> Result<bool, Error> {
        let node = self.node(id)?;
        let start = if node.level == 0 {
            node.entries
                .partition_point(|e| (self.cmp)(&e.key, from) == Ordering::Less)
        } else {
            self.branch(&node, from)
        };
        for entry in node.entries.get(start..).unwrap_or_default() {
            let more = if node.level == 0 {
                visit(&entry.record()?)
            } else {
                self.scan_node(entry.child()?, from, visit)?
            };
            if !more {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn insert(&mut self, key: &[u8], value: Option<Vec<u8>>) -> Result<(), Error> {
        self.edit(key, Edit::Insert(value))
    }

    /// Replaces an existing record's value, retaining its key bytes.
    pub fn replace(&mut self, key: &[u8], value: Option<Vec<u8>>) -> Result<(), Error> {
        self.edit(key, Edit::Replace(value))
    }

    /// Removes an existing record. A node the removal empties is detached, and so is
    /// each ancestor that detaching leaves empty; an emptied root becomes an empty leaf.
    /// In a virtual tree a root left with one child takes that child's place.
    pub fn remove(&mut self, key: &[u8]) -> Result<(), Error> {
        self.edit(key, Edit::Remove)
    }

    /// Saves just the paths an operation edits, so a later failed edit can undo
    /// earlier successful ones in the same operation.
    pub(crate) fn begin_edits(&mut self) {
        debug_assert!(self.undo.is_none());
        self.undo = Some(Undo {
            changed: BTreeMap::new(),
            removed: Vec::new(),
            next_id: self.next_id,
            info: self.info,
            lengths: self.lengths.clone(),
        });
    }

    pub(crate) fn finish_edits(&mut self, keep: bool) {
        if let Some(undo) = self.undo.take()
            && !keep
        {
            for (id, node) in undo.changed {
                match node {
                    Some(node) => self.changed.insert(id, node),
                    None => self.changed.remove(&id),
                };
            }
            for oid in undo.removed {
                self.removed.remove(&oid);
            }
            self.next_id = undo.next_id;
            self.info = undo.info;
            self.lengths = undo.lengths;
        }
    }

    /// Nodes to place at commit, in children-before-parents order. Physical trees
    /// include the full path above each changed node to let the caller rewrite pointers.
    pub fn changed_nodes(&self) -> impl Iterator<Item = ChangedNode<'_>> {
        let mut ordered: Vec<_> = self.changed.iter().collect();
        ordered.sort_unstable_by_key(|(id, node)| (node.level, **id));
        ordered.into_iter().map(|(&id, node)| ChangedNode {
            tree: self,
            id,
            node,
        })
    }

    /// Committed nodes detached from the current tree. A node created and dropped
    /// within this view has no committed block or mapping to retire.
    pub fn removed_nodes(&self) -> impl Iterator<Item = NodeLocation> + '_ {
        self.removed
            .iter()
            .filter_map(|&oid| self.original(NodeId::Existing(oid)))
    }

    /// Stages every remaining ephemeral node for the next checkpoint's data ring.
    pub fn rewrite_all_ephemeral(&mut self) -> Result<(), Error> {
        if self.storage != Storage::Ephemeral {
            return Err(Error::Layout(
                "only ephemeral nodes are all rewritten at checkpoint",
            ));
        }
        let mut added = BTreeMap::new();
        for &oid in self.committed.keys() {
            let id = NodeId::Existing(oid);
            if !self.removed.contains(&oid) && !self.changed.contains_key(&id) {
                added.insert(id, self.node(id)?);
            }
        }
        self.changed.extend(added);
        Ok(())
    }

    fn original(&self, id: NodeId) -> Option<NodeLocation> {
        let NodeId::Existing(oid) = id else {
            return None;
        };
        Some(NodeLocation {
            oid,
            block: self.committed.get(&oid)?.addr(),
        })
    }

    fn node(&self, id: NodeId) -> Result<TreeNode, Error> {
        if let Some(node) = self.changed.get(&id) {
            return Ok(node.clone());
        }
        let NodeId::Existing(oid) = id else {
            return Err(Error::InvalidNode("unplaced child is missing"));
        };
        if self.removed.contains(&oid) {
            return Err(Error::InvalidNode("child was removed"));
        }
        let node = self
            .committed
            .get(&oid)
            .ok_or(Error::InvalidNode("committed child is missing"))?;
        let entries = (0..node.len())
            .map(|i| {
                let key = key_at(node, i)?.to_vec();
                let value = if node.is_leaf() {
                    let bytes = value_at(node, i)?;
                    EntryValue::Leaf(self.value_len(bytes).map(|_| bytes.to_vec()))
                } else {
                    EntryValue::Child(NodeId::Existing(
                        node.child(i).ok_or(Error::InvalidNode("missing child"))?,
                    ))
                };
                Ok(TreeEntry { key, value })
            })
            .collect::<Result<_, Error>>()?;
        Ok(TreeNode {
            level: node.level(),
            toc_len: node.toc_len(),
            entries,
        })
    }

    fn edit(&mut self, key: &[u8], edit: Edit) -> Result<(), Error> {
        if let Edit::Insert(value) | Edit::Replace(value) = &edit {
            self.builder
                .check_record(key.len(), value.as_ref().map(Vec::len), true)?;
        }
        // Plan and check every split and separator before publishing anything. For
        // example, a leaf edit can fail later when its parent cannot be emptied.
        let mut plan = Plan {
            next_id: self.next_id,
            ..Plan::default()
        };
        self.edit_node(self.root, key, edit, &mut plan, true)?;
        if self.storage == Storage::Virtual {
            self.collapse_root(&mut plan)?;
        }
        let mut lengths = self.lengths.clone();
        let mut info = self.info;
        if let Some(old) = plan.old {
            lengths.remove(old)?;
        }
        if let Some(new) = plan.new {
            lengths.add(new)?;
        }
        let count = sub_count(info.key_count.get(), u64::from(plan.old.is_some()))?;
        info.key_count = add_count(count, u64::from(plan.new.is_some()))?.into();
        let count = sub_count(info.node_count.get(), plan.removed.len() as u64)?;
        let added = sub_count(plan.next_id, self.next_id)?;
        info.node_count = add_count(count, added)?.into();
        lengths.set_maxima(&mut info);
        let prior_footer = if self.changed.contains_key(&self.root) {
            &self.info
        } else {
            let NodeId::Existing(root) = self.root else {
                return Err(Error::InvalidNode("missing root"));
            };
            self.committed
                .get(&root)
                .and_then(Node::info)
                .ok_or(Error::InvalidNode("missing root footer"))?
        };
        if footer_counts(prior_footer) != footer_counts(&info)
            && !plan.changed.contains_key(&self.root)
        {
            let root = self.node(self.root)?;
            plan.changed.insert(self.root, root);
        }
        for id in plan.removed {
            let previous = self.changed.remove(&id);
            if let Some(undo) = &mut self.undo {
                undo.changed.entry(id).or_insert(previous);
            }
            if let NodeId::Existing(oid) = id
                && self.removed.insert(oid)
                && let Some(undo) = &mut self.undo
            {
                undo.removed.push(oid);
            }
        }
        for (id, node) in plan.changed {
            let previous = self.changed.insert(id, node);
            if let Some(undo) = &mut self.undo {
                undo.changed.entry(id).or_insert(previous);
            }
        }
        self.next_id = plan.next_id;
        self.info = info;
        self.lengths = lengths;
        Ok(())
    }

    /// Pulls a root's only child into it while the child's entries fit there, as
    /// macOS does with the catalog (`docs/format/empty-parents.md`): the root keeps its
    /// identifier and takes the child's level and entries, and the child goes. The
    /// other trees keep a lone child, as macOS's object map does.
    fn collapse_root(&self, plan: &mut Plan) -> Result<(), Error> {
        loop {
            let Some(root) = plan.changed.get(&self.root) else {
                return Ok(());
            };
            let ([only], 1..) = (root.entries.as_slice(), root.level) else {
                return Ok(());
            };
            let child = only.child()?;
            let entries = match plan.changed.get(&child) {
                Some(node) => node.clone(),
                None => self.node(child)?,
            };
            let pulled = TreeNode {
                level: entries.level,
                toc_len: root.toc_len,
                entries: entries.entries,
            };
            if !self.fits(&pulled, true)? {
                return Ok(());
            }
            plan.changed.remove(&child);
            plan.removed.push(child);
            plan.changed.insert(self.root, pulled);
        }
    }

    fn branch(&self, node: &TreeNode, key: &[u8]) -> usize {
        node.entries
            .partition_point(|e| (self.cmp)(&e.key, key) != Ordering::Greater)
            .saturating_sub(1)
    }

    /// `rightmost` says whether `id` is the last node of its level, where a free queue's
    /// new entries go.
    fn edit_node(
        &self,
        id: NodeId,
        key: &[u8],
        edit: Edit,
        plan: &mut Plan,
        rightmost: bool,
    ) -> Result<Update, Error> {
        let mut node = self.node(id)?;
        let root = id == self.root;
        // Whether the edit added an entry after every other entry of the node.
        let appended;
        if node.level == 0 {
            let inserting = matches!(edit, Edit::Insert(_));
            self.edit_leaf(&mut node, key, edit, plan)?;
            appended = inserting && node.entries.last().is_some_and(|e| e.key == key);
            if node.entries.is_empty() && !root {
                plan.removed.push(id);
                return Ok(Update {
                    first: None,
                    right: Vec::new(),
                });
            }
        } else {
            let i = self.branch(&node, key);
            let last = i.saturating_add(1) == node.entries.len();
            let branch = node
                .entries
                .get_mut(i)
                .ok_or(Error::InvalidNode("missing branch"))?;
            let child = self.edit_node(branch.child()?, key, edit, plan, rightmost && last)?;
            appended = last && !child.right.is_empty();
            let mut changed = self.storage == Storage::Physical;
            if let Some(first) = child.first {
                changed |= first != branch.key;
                branch.key = first;
            } else {
                node.entries.remove(i);
                if node.entries.is_empty() {
                    if !root {
                        plan.removed.push(id);
                        return Ok(Update {
                            first: None,
                            right: Vec::new(),
                        });
                    }
                    node.level = 0;
                }
                changed = true;
            }
            changed |= !child.right.is_empty();
            for (k, right) in child.right.into_iter().enumerate() {
                let next = i
                    .checked_add(1)
                    .and_then(|n| n.checked_add(k))
                    .ok_or(Error::NodeFull)?;
                node.entries.insert(next, right);
            }
            if !changed {
                return Ok(Update {
                    first: node.first(),
                    right: Vec::new(),
                });
            }
        }
        let right = if self.fits(&node, root)? {
            Vec::new()
        } else {
            let left_toc = if root { 0 } else { node.toc_len };
            // A free queue only grows at its end, as macOS's does: there the full node
            // keeps its entries and a new one starts with the new entry, as macOS's
            // leaves show (docs/format/free-queues.md). Elsewhere, halves.
            let packed = self.storage == Storage::Ephemeral && rightmost && appended;
            let (points, left_toc) = if packed {
                self.packed_split(&node, left_toc)?
            } else {
                self.split_points(&node, left_toc)?
            };
            node.toc_len = left_toc;
            let mut right = Vec::new();
            for at in points.into_iter().rev() {
                let piece = TreeNode {
                    level: node.level,
                    toc_len: 0,
                    entries: node.entries.split_off(at),
                };
                right.push(plan.new_branch(piece)?);
            }
            right.reverse();
            if root {
                let level = node
                    .level
                    .checked_add(1)
                    .filter(|&l| l < MAX_DEPTH)
                    .ok_or(Error::NodeFull)?;
                let root_toc = node.toc_len;
                node.toc_len = 0;
                let mut entries = vec![plan.new_branch(node)?];
                entries.append(&mut right);
                node = TreeNode {
                    level,
                    toc_len: root_toc,
                    entries,
                };
                if !self.fits(&node, true)? {
                    return Err(Error::NodeFull);
                }
            }
            right
        };
        let first = node.first();
        plan.changed.insert(id, node);
        Ok(Update { first, right })
    }

    fn edit_leaf(
        &self,
        node: &mut TreeNode,
        key: &[u8],
        edit: Edit,
        plan: &mut Plan,
    ) -> Result<(), Error> {
        let pos = node
            .entries
            .partition_point(|e| (self.cmp)(&e.key, key) == Ordering::Less);
        let existing = node
            .entries
            .get_mut(pos)
            .filter(|e| (self.cmp)(&e.key, key) == Ordering::Equal);
        match (edit, existing) {
            (Edit::Insert(value), None) => {
                let entry = TreeEntry {
                    key: key.to_vec(),
                    value: EntryValue::Leaf(value),
                };
                plan.new = Some(entry.lengths()?);
                node.entries.insert(pos, entry);
            }
            (Edit::Insert(_), Some(_)) => return Err(Error::DuplicateKey),
            (Edit::Replace(value), Some(entry)) => {
                plan.old = Some(entry.lengths()?);
                entry.value = EntryValue::Leaf(value);
                plan.new = Some(entry.lengths()?);
            }
            (Edit::Remove, Some(entry)) => {
                plan.old = Some(entry.lengths()?);
                node.entries.remove(pos);
            }
            (_, None) => return Err(Error::MissingKey),
        }
        Ok(())
    }

    fn payload(&self, node: &TreeNode) -> Result<usize, Error> {
        node.entries.iter().try_fold(0usize, |total, e| {
            let bytes = self.builder.payload(e.key.len(), e.value_len())?;
            total.checked_add(bytes).ok_or(Error::NodeFull)
        })
    }

    fn fits(&self, node: &TreeNode, root: bool) -> Result<bool, Error> {
        match self.builder.retaining_toc(node.toc_len).used(
            node.entries.len(),
            self.payload(node)?,
            node.level,
            root,
        ) {
            Ok(bytes) => Ok(bytes <= self.builder.size),
            Err(Error::NodeFull) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Where to split a node that no longer fits, and the table its left piece keeps.
    /// In two if a split exists where both halves fit, otherwise in three. Three are
    /// needed when a record near the largest a node holds, such as an embedded
    /// attribute of 3,804 bytes, joins a full node: then no split in two leaves room
    /// for it on either side. The left piece keeps the node's table where it can, and
    /// otherwise takes the smallest, as every new piece does.
    fn split_points(&self, node: &TreeNode, left_toc: usize) -> Result<(Vec<usize>, usize), Error> {
        // The node's own table first, then the smallest; once if they are the same.
        let tables = [Some(left_toc), (left_toc != 0).then_some(0)];
        let tables = tables.iter().flatten();
        for &toc in tables.clone() {
            if let Ok(at) = self.split_point(node, toc) {
                return Ok((vec![at], toc));
            }
        }
        for &toc in tables {
            if let Ok(points) = self.split_three(node, toc) {
                return Ok((points, toc));
            }
        }
        Err(Error::NodeFull)
    }

    /// The split that leaves the most entries on the left, for a node that grew at its
    /// end; `split_points` when none in two fits.
    fn packed_split(&self, node: &TreeNode, left_toc: usize) -> Result<(Vec<usize>, usize), Error> {
        let sizes: Vec<usize> = node
            .entries
            .iter()
            .map(|e| self.builder.payload(e.key.len(), e.value_len()))
            .collect::<Result<_, _>>()?;
        let total = sizes.iter().try_fold(0usize, |t, &b| t.checked_add(b));
        let total = total.ok_or(Error::NodeFull)?;
        let fits = |count: usize, payload: usize, toc: Option<usize>| {
            let builder = match toc {
                Some(toc) => self.builder.retaining_toc(toc),
                None => self.builder,
            };
            builder
                .used(count, payload, node.level, false)
                .is_ok_and(|bytes| bytes <= self.builder.size)
        };
        let mut before = total;
        for i in (1..node.entries.len()).rev() {
            let last = sizes.get(i).copied().ok_or(Error::NodeFull)?;
            before = before.checked_sub(last).ok_or(Error::NodeFull)?;
            let right = total.checked_sub(before).ok_or(Error::NodeFull)?;
            let right_count = node.entries.len().checked_sub(i).ok_or(Error::NodeFull)?;
            if fits(i, before, Some(left_toc)) && fits(right_count, right, None) {
                return Ok((vec![i], left_toc));
            }
        }
        self.split_points(node, left_toc)
    }

    /// The split in three whose largest piece is smallest.
    fn split_three(&self, node: &TreeNode, left_toc: usize) -> Result<Vec<usize>, Error> {
        // before[k]: the packed bytes of the first k entries.
        let mut before = vec![0usize];
        for e in &node.entries {
            let bytes = self.builder.payload(e.key.len(), e.value_len())?;
            let last = before.last().copied().unwrap_or_default();
            before.push(last.checked_add(bytes).ok_or(Error::NodeFull)?);
        }
        let used = |range: std::ops::Range<usize>, toc: usize| {
            let payload = before
                .get(range.end)?
                .checked_sub(*before.get(range.start)?)?;
            let count = range.len();
            let bytes = self
                .builder
                .retaining_toc(toc)
                .used(count, payload, node.level, false)
                .ok()?;
            (bytes <= self.builder.size).then_some(bytes)
        };
        let n = node.entries.len();
        let mut best: Option<(usize, usize, usize)> = None;
        for i in 1..n {
            let Some(left) = used(0..i, left_toc) else {
                break;
            };
            for j in i.saturating_add(1)..n {
                let (Some(mid), Some(right)) = (used(i..j, 0), used(j..n, 0)) else {
                    continue;
                };
                let worst = left.max(mid).max(right);
                if best.is_none_or(|(old, _, _)| worst < old) {
                    best = Some((worst, i, j));
                }
            }
        }
        best.map(|(_, i, j)| vec![i, j]).ok_or(Error::NodeFull)
    }

    /// Chooses the closest split to half the packed bytes for which both halves fit.
    fn split_point(&self, node: &TreeNode, left_toc: usize) -> Result<usize, Error> {
        let total = self.payload(node)?;
        let mut before = 0usize;
        let mut best = None;
        for (i, entry) in (1..node.entries.len()).zip(&node.entries) {
            before = before
                .checked_add(self.builder.payload(entry.key.len(), entry.value_len())?)
                .ok_or(Error::NodeFull)?;
            let right_count = node.entries.len().checked_sub(i).ok_or(Error::NodeFull)?;
            let right_payload = total.checked_sub(before).ok_or(Error::NodeFull)?;
            let Ok(left) = self
                .builder
                .retaining_toc(left_toc)
                .used(i, before, node.level, false)
            else {
                continue;
            };
            let Ok(right) = self
                .builder
                .used(right_count, right_payload, node.level, false)
            else {
                continue;
            };
            if left.max(right) <= self.builder.size {
                let diff = left.abs_diff(right);
                if best.is_none_or(|(old, _)| diff < old) {
                    best = Some((diff, i));
                }
            }
        }
        best.map(|(_, i)| i).ok_or(Error::NodeFull)
    }
}

/// The last node of each level of a free queue's tree, as entry and payload counts: what
/// appending after every key would make of it, without making it. A free queue grows
/// only at its end, where a full node keeps its entries and a new one starts with the
/// new entry (`MutTree::packed_split`), so the counts decide every split; a free queue's
/// records have fixed sizes, so they decide the table too. `queue_room` and the queue
/// bound's checks ask it how many nodes their appends take (#176).
#[derive(Clone)]
pub struct AppendEdge {
    builder: NodeBuilder,
    /// From the leaf up to the root: entries and payload bytes of each level's last node.
    path: Vec<(usize, usize)>,
    nodes: u64,
}

impl AppendEdge {
    /// The tree's node count after the appends so far.
    pub fn nodes(&self) -> u64 {
        self.nodes
    }

    /// Appends an entry whose key sorts after every other, with a value of `val` bytes
    /// or none, as `MutTree::insert` would.
    pub fn push(&mut self, key: usize, val: Option<usize>) -> Result<(), Error> {
        let mut bytes = self.builder.payload(key, val.unwrap_or(0))?;
        let mut level = 0usize;
        loop {
            let root = level.saturating_add(1) == self.path.len();
            let (count, payload) = self
                .path
                .get_mut(level)
                .ok_or(Error::InvalidNode("append edge"))?;
            let grown = (
                count.checked_add(1).ok_or(Error::NodeFull)?,
                payload.checked_add(bytes).ok_or(Error::NodeFull)?,
            );
            let height = u16::try_from(level).map_err(|_| Error::NodeFull)?;
            let fits = |(count, payload): (usize, usize), root: bool| {
                self.builder
                    .used(count, payload, height, root)
                    .is_ok_and(|used| used <= self.builder.size)
            };
            if fits(grown, root) {
                *count = grown.0;
                *payload = grown.1;
                return Ok(());
            }
            // The full node keeps its entries; a new one holds the new entry, and its
            // parent gains an index entry for it.
            if !fits((1, bytes), false) {
                return Err(Error::NodeFull);
            }
            *count = 1;
            *payload = bytes;
            let index = self.builder.payload(key, size_of::<u64>())?;
            if root {
                // The root's entries move to a new node beside the new one, under a
                // new root over the two.
                self.nodes = self.nodes.checked_add(2).ok_or(Error::NodeFull)?;
                if level.saturating_add(1) >= usize::from(MAX_DEPTH) {
                    return Err(Error::NodeFull);
                }
                self.path
                    .push((2, index.checked_mul(2).ok_or(Error::NodeFull)?));
                return Ok(());
            }
            self.nodes = self.nodes.checked_add(1).ok_or(Error::NodeFull)?;
            bytes = index;
            level = level.saturating_add(1);
        }
    }
}

impl MutTree {
    /// This free queue's `AppendEdge`, staged edits included.
    pub fn append_edge(&self) -> Result<AppendEdge, Error> {
        if self.storage != Storage::Ephemeral || self.builder.fixed.is_none() {
            return Err(Error::InvalidNode("only a free queue grows at its end"));
        }
        let mut path = Vec::new();
        let mut id = self.root;
        loop {
            let node = self.node(id)?;
            path.push((node.entries.len(), self.payload(&node)?));
            if node.level == 0 {
                break;
            }
            id = node
                .entries
                .last()
                .ok_or(Error::InvalidNode("empty index node"))?
                .child()?;
        }
        path.reverse();
        Ok(AppendEdge {
            builder: self.builder,
            path,
            nodes: self.info.node_count.get(),
        })
    }
}

/// A staged node awaiting placement. The writer assigns its new xid, object ID and
/// child pointers, then checksums the resulting bytes.
pub struct ChangedNode<'a> {
    tree: &'a MutTree,
    id: NodeId,
    node: &'a TreeNode,
}

impl ChangedNode<'_> {
    pub fn id(&self) -> NodeId {
        self.id
    }
    pub fn level(&self) -> u16 {
        self.node.level
    }
    pub fn original(&self) -> Option<NodeLocation> {
        self.tree.original(self.id)
    }

    /// Encodes the node using the caller's placed child IDs. A resolver normally
    /// leaves existing virtual/ephemeral IDs alone and substitutes new addresses
    /// for changed physical children. The checksum is still zero on return.
    pub fn encode(
        &self,
        oid: u64,
        xid: u64,
        mut resolve: impl FnMut(NodeId) -> Result<u64, Error>,
    ) -> Result<AlignedBuf, Error> {
        let mut object = self.tree.object;
        object.oid = oid.into();
        object.xid = xid.into();
        let records = self
            .node
            .entries
            .iter()
            .map(|e| match e.value {
                EntryValue::Leaf(_) => e.record(),
                EntryValue::Child(child) => Ok(Record {
                    key: e.key.clone(),
                    value: Some(resolve(child)?.to_le_bytes().to_vec()),
                }),
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let footer = (self.id == self.tree.root).then_some(&self.tree.info);
        self.tree.builder.retaining_toc(self.node.toc_len).build(
            object,
            self.node.level,
            footer,
            &records,
        )
    }
}

/// Free-queue keys order by the freeing transaction, then by physical address.
pub fn compare_free_queue_keys(a: &[u8], b: &[u8]) -> Ordering {
    let key = |bytes: &[u8]| {
        FreeQueueKey::read_from_bytes(bytes)
            .ok()
            .map(|k| (k.xid.get(), k.paddr.get()))
    };
    key(a).cmp(&key(b))
}

#[derive(Clone)]
struct TreeNode {
    level: u16,
    toc_len: usize,
    entries: Vec<TreeEntry>,
}

impl TreeNode {
    fn first(&self) -> Option<Vec<u8>> {
        self.entries.first().map(|e| e.key.clone())
    }
}

#[derive(Clone)]
struct TreeEntry {
    key: Vec<u8>,
    value: EntryValue,
}

impl TreeEntry {
    fn child(&self) -> Result<NodeId, Error> {
        match self.value {
            EntryValue::Child(id) => Ok(id),
            EntryValue::Leaf(_) => Err(Error::InvalidNode("index entry has leaf value")),
        }
    }

    fn record(&self) -> Result<Record, Error> {
        let EntryValue::Leaf(value) = &self.value else {
            return Err(Error::InvalidNode("leaf entry has child"));
        };
        Ok(Record {
            key: self.key.clone(),
            value: value.clone(),
        })
    }

    fn value_len(&self) -> usize {
        match &self.value {
            EntryValue::Leaf(value) => value.as_ref().map_or(0, Vec::len),
            EntryValue::Child(_) => size_of::<u64>(),
        }
    }

    fn lengths(&self) -> Result<Lengths, Error> {
        Lengths::new(self.key.len(), self.value_len())
    }
}

#[derive(Clone)]
enum EntryValue {
    Leaf(Option<Vec<u8>>),
    Child(NodeId),
}

enum Edit {
    Insert(Option<Vec<u8>>),
    Replace(Option<Vec<u8>>),
    Remove,
}

#[derive(Default)]
struct Plan {
    changed: BTreeMap<NodeId, TreeNode>,
    removed: Vec<NodeId>,
    next_id: u64,
    old: Option<Lengths>,
    new: Option<Lengths>,
}

impl Plan {
    fn new_branch(&mut self, node: TreeNode) -> Result<TreeEntry, Error> {
        let key = node.first().ok_or(Error::NodeFull)?;
        let id = NodeId::New(self.next_id);
        self.next_id = add_count(self.next_id, 1)?;
        self.changed.insert(id, node);
        Ok(TreeEntry {
            key,
            value: EntryValue::Child(id),
        })
    }
}

struct Update {
    first: Option<Vec<u8>>,
    /// New siblings to the right of the edited node, in key order.
    right: Vec<TreeEntry>,
}

#[derive(Clone, Copy)]
struct Lengths {
    key: u32,
    val: u32,
}

impl Lengths {
    fn new(key: usize, val: usize) -> Result<Self, Error> {
        Ok(Self {
            key: u32::try_from(key).map_err(|_| Error::NodeFull)?,
            val: u32::try_from(val).map_err(|_| Error::NodeFull)?,
        })
    }
}

/// Multiplicities let a removal or a shorter replacement lower an exact maximum.
#[derive(Clone, Default)]
struct LengthCounts {
    keys: BTreeMap<u32, u64>,
    vals: BTreeMap<u32, u64>,
}

impl LengthCounts {
    fn add(&mut self, len: Lengths) -> Result<(), Error> {
        for (map, len) in [(&mut self.keys, len.key), (&mut self.vals, len.val)] {
            let n = map.entry(len).or_default();
            *n = add_count(*n, 1)?;
        }
        Ok(())
    }

    fn remove(&mut self, len: Lengths) -> Result<(), Error> {
        for (map, len) in [(&mut self.keys, len.key), (&mut self.vals, len.val)] {
            let n = map
                .get_mut(&len)
                .ok_or(Error::InvalidNode("missing record length"))?;
            *n = sub_count(*n, 1)?;
            if *n == 0 {
                map.remove(&len);
            }
        }
        Ok(())
    }

    fn set_maxima(&self, info: &mut BtreeInfo) {
        info.longest_key = self.keys.last_key_value().map_or(0, |(&len, _)| len).into();
        info.longest_val = self.vals.last_key_value().map_or(0, |(&len, _)| len).into();
    }
}

fn footer_counts(info: &BtreeInfo) -> (u64, u64, u32, u32) {
    (
        info.key_count.get(),
        info.node_count.get(),
        info.longest_key.get(),
        info.longest_val.get(),
    )
}

fn add_count(count: u64, delta: u64) -> Result<u64, Error> {
    count
        .checked_add(delta)
        .ok_or(Error::InvalidNode("tree count overflow"))
}

fn sub_count(count: u64, delta: u64) -> Result<u64, Error> {
    count
        .checked_sub(delta)
        .ok_or(Error::InvalidNode("tree count underflow"))
}

fn key_at(node: &Node, i: usize) -> Result<&[u8], Error> {
    node.key(i).ok_or(Error::InvalidNode("missing key"))
}

fn value_at(node: &Node, i: usize) -> Result<&[u8], Error> {
    node.value(i).ok_or(Error::InvalidNode("missing value"))
}

#[cfg(test)]
mod tests;
