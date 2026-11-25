//! A B-tree loaded whole into memory, changed there, and written back as new copies of
//! the nodes it changed. A virtual tree (the catalog) keeps its node identifiers and
//! remaps them in an object map; a physical tree (an object map) copies the path from a
//! changed node to its root, since parents point at block addresses.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use crate::Result;
use crate::node::{FIXED, LEAF, Node, ROOT};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Storage {
    Virtual,
    Physical,
}

pub type Cmp = Box<dyn Fn(&[u8], &[u8]) -> Ordering>;
/// Blocks to write: address and contents.
pub type Blocks = Vec<(u64, Vec<u8>)>;

pub struct Tree {
    pub storage: Storage,
    /// The root's identifier: an object identifier, or a block address.
    pub root: u64,
    pub nodes: HashMap<u64, Node>,
    /// The block each loaded node was read from.
    pub paddr: HashMap<u64, u64>,
    pub dirty: BTreeSet<u64>,
    /// Nodes taken out of the tree: their blocks are freed at commit, and a virtual tree's
    /// mappings removed.
    pub deleted: Vec<u64>,
    /// Whether `remove` takes a leaf it empties out of the tree (otherwise it is left empty).
    pub drop_empty: bool,
    cmp: Cmp,
    bs: usize,
    /// Identifiers for new nodes of a physical tree, until they get a block.
    temp: u64,
}

/// The child identifier an index entry holds.
pub fn child(v: &Option<Vec<u8>>) -> u64 {
    v.as_ref().map_or(0, |v| {
        u64::from_le_bytes(v[..8].try_into().unwrap_or_default())
    })
}

impl Tree {
    /// Loads every node, reading each through `fetch` (identifier to block address and
    /// bytes).
    pub fn load(
        storage: Storage,
        root: u64,
        bs: usize,
        cmp: Cmp,
        fetch: &dyn Fn(u64) -> Result<(u64, Vec<u8>)>,
    ) -> Result<Tree> {
        let (at, bytes) = fetch(root)?;
        let r = Node::parse(&bytes, None)?;
        let shape = (r.fixed, r.aligned);
        let mut t = Tree {
            storage,
            root,
            nodes: HashMap::new(),
            paddr: HashMap::new(),
            dirty: BTreeSet::new(),
            deleted: Vec::new(),
            drop_empty: false,
            cmp,
            bs,
            temp: u64::MAX,
        };
        let mut todo = vec![(root, at, r)];
        while let Some((id, at, node)) = todo.pop() {
            if !node.is_leaf() {
                for (_, v) in &node.entries {
                    let c = child(v);
                    let (cat, cb) = fetch(c)?;
                    todo.push((c, cat, Node::parse(&cb, Some(shape))?));
                }
            }
            t.paddr.insert(id, at);
            t.nodes.insert(id, node);
        }
        Ok(t)
    }

    pub fn node(&self, id: u64) -> &Node {
        &self.nodes[&id]
    }

    /// The root, marked changed: its tree info is part of what a change rewrites.
    fn root_mut(&mut self) -> &mut Node {
        self.dirty.insert(self.root);
        self.nodes.get_mut(&self.root).expect("root")
    }

    /// The path from the root to the leaf where `key` belongs: each node and the index of
    /// the entry followed in it (in the leaf, the insertion point).
    pub fn path(&self, key: &[u8]) -> Vec<(u64, usize)> {
        let mut out = Vec::new();
        let mut id = self.root;
        loop {
            let n = &self.nodes[&id];
            if n.is_leaf() {
                let pos = n
                    .entries
                    .partition_point(|(k, _)| (self.cmp)(k, key) == Ordering::Less);
                out.push((id, pos));
                return out;
            }
            let i = n
                .entries
                .partition_point(|(k, _)| (self.cmp)(k, key) != Ordering::Greater)
                .saturating_sub(1);
            out.push((id, i));
            id = child(&n.entries[i].1);
        }
    }

    pub fn get(&self, key: &[u8]) -> Option<&Option<Vec<u8>>> {
        let (leaf, pos) = *self.path(key).last()?;
        let n = &self.nodes[&leaf];
        n.entries
            .get(pos)
            .filter(|(k, _)| (self.cmp)(k, key) == Ordering::Equal)
            .map(|(_, v)| v)
    }

    /// The last entry whose key is at most `key`, within the leaf `key` leads to.
    pub fn get_le(&self, key: &[u8]) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
        let (leaf, pos) = *self.path(key).last()?;
        let n = &self.nodes[&leaf];
        match n.entries.get(pos) {
            Some((k, v)) if (self.cmp)(k, key) == Ordering::Equal => Some((k.clone(), v.clone())),
            _ => pos.checked_sub(1).map(|p| n.entries[p].clone()),
        }
    }

    /// Every entry, in key order.
    pub fn entries(&self) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            let n = &self.nodes[&id];
            if n.is_leaf() {
                out.extend(n.entries.iter().cloned());
            } else {
                stack.extend(n.entries.iter().rev().map(|(_, v)| child(v)));
            }
        }
        out
    }

    /// Replaces the value of an existing key, or, with `rekey`, the key too (it must sort
    /// at the same place).
    pub fn replace(
        &mut self,
        key: &[u8],
        rekey: Option<Vec<u8>>,
        val: Option<Vec<u8>>,
    ) -> Result<()> {
        let path = self.path(key);
        let (leaf, pos) = *path.last().ok_or("empty path")?;
        let cmp = &self.cmp;
        let n = self.nodes.get_mut(&leaf).ok_or("leaf")?;
        match n.entries.get_mut(pos) {
            Some((k, v)) if cmp(k, key) == Ordering::Equal => {
                if let Some(nk) = rekey {
                    *k = nk;
                }
                *v = val;
            }
            _ => return Err("no such key to replace".into()),
        }
        self.dirty.insert(leaf);
        self.note_longest(key.len(), 0);
        self.fix_separators(&path);
        self.split_up(path)
    }

    /// Inserts a new key; `new_id` names nodes made by splits (the next object
    /// identifier for a virtual tree).
    pub fn insert(
        &mut self,
        key: Vec<u8>,
        val: Option<Vec<u8>>,
        new_id: &mut dyn FnMut() -> u64,
    ) -> Result<()> {
        let path = self.path(&key);
        let (leaf, pos) = *path.last().ok_or("empty path")?;
        {
            let cmp = &self.cmp;
            let n = &self.nodes[&leaf];
            if n.entries
                .get(pos)
                .is_some_and(|(k, _)| cmp(k, &key) == Ordering::Equal)
            {
                return Err("key already present".into());
            }
        }
        let (kl, vl) = (key.len(), val.as_ref().map_or(0, Vec::len));
        self.nodes
            .get_mut(&leaf)
            .ok_or("leaf")?
            .entries
            .insert(pos, (key, val));
        self.dirty.insert(leaf);
        if let Some(i) = self.root_mut().info.as_mut() {
            i.key_count += 1;
        }
        self.note_longest(kl, vl);
        self.fix_separators(&path);
        self.split_up_with(path, new_id)
    }

    /// Removes a key. Nodes are never merged, so a leaf may be left with one entry or
    /// none.
    pub fn remove(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let path = self.path(key);
        let (leaf, pos) = *path.last().ok_or("empty path")?;
        let cmp = &self.cmp;
        let n = self.nodes.get_mut(&leaf).ok_or("leaf")?;
        match n.entries.get(pos) {
            Some((k, _)) if cmp(k, key) == Ordering::Equal => {}
            _ => return Err("no such key to remove".into()),
        }
        let (_, v) = n.entries.remove(pos);
        self.dirty.insert(leaf);
        if let Some(i) = self.root_mut().info.as_mut() {
            i.key_count -= 1;
        }
        self.fix_separators(&path);
        if self.drop_empty && path.len() > 1 && self.nodes[&leaf].entries.is_empty() {
            let (pid, pi) = path[path.len() - 2];
            let p = self.nodes.get_mut(&pid).ok_or("parent")?;
            if p.entries.len() < 2 {
                return Err("the parent would be left empty too".into());
            }
            p.entries.remove(pi);
            self.dirty.insert(pid);
            self.dirty.remove(&leaf);
            self.nodes.remove(&leaf);
            self.deleted.push(leaf);
            if let Some(i) = self.root_mut().info.as_mut() {
                i.node_count -= 1;
            }
        }
        Ok(v)
    }

    fn note_longest(&mut self, k: usize, v: usize) {
        if let Some(i) = self.root_mut().info.as_mut() {
            i.longest_key = i.longest_key.max(k as u32);
            i.longest_val = i.longest_val.max(v as u32);
        }
    }

    /// Keeps each index entry's key equal to its child's first key, as `fsck_apfs`
    /// requires ("minkey is less than index 0 (should be equal)"), after a change at the
    /// front of a child. An empty child keeps its entry's key.
    fn fix_separators(&mut self, path: &[(u64, usize)]) {
        for w in (1..path.len()).rev() {
            let (cid, _) = path[w];
            let (pid, pi) = path[w - 1];
            let Some(first) = self.nodes[&cid].entries.first().map(|(k, _)| k.clone()) else {
                continue;
            };
            let p = self.nodes.get_mut(&pid).expect("parent");
            if p.entries[pi].0 != first {
                p.entries[pi].0 = first;
                self.dirty.insert(pid);
            }
        }
    }

    fn split_up(&mut self, path: Vec<(u64, usize)>) -> Result<()> {
        let mut no_new = || -> u64 { u64::MAX };
        self.split_up_with(path, &mut no_new)
    }

    /// Splits each node on `path`, from the leaf up, that no longer fits a block.
    fn split_up_with(
        &mut self,
        path: Vec<(u64, usize)>,
        new_id: &mut dyn FnMut() -> u64,
    ) -> Result<()> {
        for level in (0..path.len()).rev() {
            let (id, _) = path[level];
            if self.nodes[&id].fits(self.bs) {
                continue;
            }
            let mut fresh = || -> Result<u64> {
                let v = match self.storage {
                    Storage::Virtual => new_id(),
                    Storage::Physical => {
                        self.temp -= 1;
                        self.temp
                    }
                };
                if v == u64::MAX {
                    Err("a split needs a new node".into())
                } else {
                    Ok(v)
                }
            };
            let n = self.nodes[&id].clone();
            let m = split_point(&n);
            let (left, right) = (n.entries[..m].to_vec(), n.entries[m..].to_vec());
            let child_type = (n.type_and_flags & 0xffff_0000) | 0x03;
            let make = |entries: Vec<(Vec<u8>, Option<Vec<u8>>)>, nid: u64| Node {
                oid: nid,
                xid: 0,
                type_and_flags: child_type,
                subtype: n.subtype,
                flags: n.flags & !ROOT,
                level: n.level,
                entries,
                info: None,
                fixed: n.fixed,
                aligned: n.aligned,
                toc_len: if n.fixed.is_some() { n.toc_len } else { 0 },
            };
            if n.is_root() {
                let (lid, rid) = (fresh()?, fresh()?);
                let index = |nid: u64, e: &[(Vec<u8>, Option<Vec<u8>>)]| {
                    (e[0].0.clone(), Some(nid.to_le_bytes().to_vec()))
                };
                let mut root = n.clone();
                root.entries = vec![index(lid, &left), index(rid, &right)];
                root.level += 1;
                root.flags = (n.flags & FIXED) | ROOT;
                if let Some(i) = root.info.as_mut() {
                    i.node_count += 2;
                }
                self.nodes.insert(lid, make(left, lid));
                self.nodes.insert(rid, make(right, rid));
                self.nodes.insert(id, root);
                self.dirty.extend([id, lid, rid]);
                if self.nodes[&lid].level == 0 {
                    self.nodes.get_mut(&lid).expect("left").flags |= LEAF;
                    self.nodes.get_mut(&rid).expect("right").flags |= LEAF;
                }
                return Ok(());
            }
            let rid = fresh()?;
            let first = right[0].0.clone();
            self.nodes.get_mut(&id).expect("node").entries = left;
            self.nodes.insert(rid, make(right, rid));
            self.dirty.extend([id, rid]);
            let (pid, pi) = path[level - 1];
            self.nodes
                .get_mut(&pid)
                .expect("parent")
                .entries
                .insert(pi + 1, (first, Some(rid.to_le_bytes().to_vec())));
            self.dirty.insert(pid);
            if let Some(i) = self.root_mut().info.as_mut() {
                i.node_count += 1;
            }
        }
        Ok(())
    }

    /// Writes new copies of the changed nodes with `xid`. `alloc` gives a free block,
    /// `free` takes the block a replaced copy occupied, and for a virtual tree `map`
    /// records each node's new block. Returns the blocks to write and the root's address
    /// (its identifier, for a virtual tree).
    pub fn commit(
        &mut self,
        xid: u64,
        alloc: &mut dyn FnMut() -> u64,
        free: &mut dyn FnMut(u64),
        map: &mut dyn FnMut(u64, u64),
    ) -> Result<(Blocks, u64)> {
        let mut out = Vec::new();
        match self.storage {
            Storage::Virtual => {
                for &id in &self.deleted {
                    if let Some(&old) = self.paddr.get(&id) {
                        free(old);
                    }
                }
                for &id in &self.dirty {
                    let at = alloc();
                    if let Some(&old) = self.paddr.get(&id) {
                        free(old);
                    }
                    map(id, at);
                    let n = self.nodes.get_mut(&id).ok_or("dirty node")?;
                    n.xid = xid;
                    n.oid = id;
                    out.push((at, n.write(self.bs)?));
                }
                Ok((out, self.root))
            }
            Storage::Physical => {
                // Every ancestor of a changed node changes too: it points at a new block.
                let order = self.post_order();
                let mut parent: HashMap<u64, u64> = HashMap::new();
                for &p in &order {
                    let n = &self.nodes[&p];
                    if !n.is_leaf() {
                        parent.extend(n.entries.iter().map(|(_, v)| (child(v), p)));
                    }
                }
                let mut dirty = self.dirty.clone();
                for &id in &self.dirty {
                    let mut c = id;
                    while let Some(&p) = parent.get(&c) {
                        dirty.insert(p);
                        c = p;
                    }
                }
                let mut moved: HashMap<u64, u64> = HashMap::new();
                for &id in order.iter().filter(|id| dirty.contains(id)) {
                    let at = alloc();
                    if let Some(&old) = self.paddr.get(&id) {
                        free(old);
                    }
                    moved.insert(id, at);
                    let n = self.nodes.get_mut(&id).ok_or("dirty node")?;
                    if !n.is_leaf() {
                        for (_, v) in n.entries.iter_mut() {
                            if let Some(&to) = moved.get(&child(v)) {
                                *v = Some(to.to_le_bytes().to_vec());
                            }
                        }
                    }
                    n.xid = xid;
                    n.oid = at;
                    out.push((at, n.write(self.bs)?));
                }
                Ok((out, moved.get(&self.root).copied().unwrap_or(self.root)))
            }
        }
    }

    /// Node identifiers, children before parents.
    fn post_order(&self) -> Vec<u64> {
        let mut out = Vec::new();
        let mut stack = vec![(self.root, false)];
        while let Some((id, seen)) = stack.pop() {
            let n = &self.nodes[&id];
            if seen || n.is_leaf() {
                out.push(id);
            } else {
                stack.push((id, true));
                stack.extend(n.entries.iter().map(|(_, v)| (child(v), false)));
            }
        }
        out
    }
}

/// Where to split a node in two: the first entry at which the bytes before it reach half.
fn split_point(n: &Node) -> usize {
    let size = |(k, v): &(Vec<u8>, Option<Vec<u8>>)| {
        k.len().div_ceil(8) * 8 + v.as_ref().map_or(0, |v| v.len().div_ceil(8) * 8) + 8
    };
    let total: usize = n.entries.iter().map(size).sum();
    let mut acc = 0;
    for (i, e) in n.entries.iter().enumerate() {
        acc += size(e);
        if acc * 2 >= total {
            return (i + 1).clamp(1, n.entries.len() - 1);
        }
    }
    n.entries.len() / 2
}
