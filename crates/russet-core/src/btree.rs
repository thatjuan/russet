//! The generic B-tree reader behind the object maps, the catalog and the other trees.
//!
//! A `Node` is decoded once: its checksum verified and its whole table of contents
//! checked to lie inside the key and value areas, so later key and value accesses are
//! plain bounds-checked slices. A `BTree` walks nodes from the root with a comparator
//! and a resolver supplied by the tree's user.

use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

use crate::cache::NodeCache;
use crate::device::{AlignedBuf, Blocks};
use crate::ondisk::btree::{NODE_FIXED_KV_SIZE, NODE_HASHED, NODE_LEAF, NODE_ROOT, OFF_INVALID};
use crate::ondisk::object::{TYPE_BTREE, TYPE_BTREE_NODE};
use crate::ondisk::{BtreeInfo, KvLoc, KvOff, NodeHeader, ObjHeader, parse};
use crate::{Result, checksum, corrupt};
use zerocopy::FromBytes;
use zerocopy::little_endian::U16;

/// A tree may have at most this many levels, so a corrupt tree cannot loop forever.
pub const MAX_DEPTH: u16 = 16;
/// The largest node size accepted (the largest block size).
const MAX_NODE_SIZE: usize = 65536;
const HEADER_LEN: usize = size_of::<NodeHeader>();
const INFO_LEN: usize = size_of::<BtreeInfo>();
/// A child pointer is an 8-byte object identifier, possibly followed by a hash.
const CHILD_LEN: usize = 8;
/// The room for a child hash in a hashed tree (`BTREE_NODE_HASH_SIZE_MAX`).
const CHILD_HASH_LEN: usize = 64;

/// Orders two keys.
pub type KeyCmp = dyn Fn(&[u8], &[u8]) -> Ordering + Send + Sync;
/// Turns a child identifier into a physical block address.
pub type Resolver = dyn Fn(u64) -> Result<u64> + Send + Sync;

/// Key and value sizes of a tree with fixed-size entries, from its root's info.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedSizes {
    pub key: usize,
    pub val: usize,
}

/// Byte ranges of one entry inside the node.
#[derive(Clone, Debug)]
struct Entry {
    key: Range<usize>,
    val: Range<usize>,
}

/// A decoded, verified B-tree node.
#[derive(Debug)]
pub struct Node {
    addr: u64,
    bytes: AlignedBuf,
    flags: u16,
    level: u16,
    toc_len: usize,
    entries: Vec<Entry>,
    info: Option<BtreeInfo>,
}

impl Node {
    /// Decodes the node at block `addr`. `sizes` gives the entry sizes of a fixed-size
    /// tree for nodes that are not the root; a root takes them from its own info.
    pub fn decode(addr: u64, bytes: AlignedBuf, sizes: Option<FixedSizes>) -> Result<Node> {
        let bad = |what| corrupt(what, addr);
        if !checksum::verify(&bytes) {
            return Err(bad("B-tree node checksum"));
        }
        let header: &NodeHeader = parse(&bytes, "B-tree node header", addr)?;
        let flags = header.flags.get();
        let is_root = flags & NODE_ROOT != 0;
        let is_leaf = flags & NODE_LEAF != 0;
        let level = header.level.get();
        let expected_kind = if is_root { TYPE_BTREE } else { TYPE_BTREE_NODE };
        if header.header.kind() != expected_kind {
            return Err(bad("B-tree node type"));
        }
        if is_leaf != (level == 0) || level >= MAX_DEPTH {
            return Err(bad("B-tree node level"));
        }

        // Areas, as absolute byte ranges: header, table of contents, keys, free space,
        // values, and in a root the info footer.
        let mut info = None;
        let mut value_end = bytes.len();
        if is_root {
            value_end = value_end
                .checked_sub(INFO_LEN)
                .ok_or(bad("B-tree node size"))?;
            let footer = bytes.get(value_end..).unwrap_or_default();
            info = Some(*parse::<BtreeInfo>(footer, "B-tree info", addr)?);
        }
        // Each term is at most 64 KiB, so these sums cannot saturate.
        let after = |start: usize, len: U16| start.saturating_add(usize::from(len.get()));
        let toc_start = after(HEADER_LEN, header.table_space.off);
        let key_start = after(toc_start, header.table_space.len);
        let key_end = after(key_start, header.free_space.off);
        let val_start = after(key_end, header.free_space.len);
        if val_start > value_end {
            return Err(bad("B-tree node areas"));
        }
        let toc = bytes.get(toc_start..key_start).unwrap_or_default();

        let fixed = if flags & NODE_FIXED_KV_SIZE != 0 {
            let sizes = match &info {
                Some(info) => FixedSizes {
                    key: info.key_size.get() as usize,
                    val: info.val_size.get() as usize,
                },
                None => sizes.ok_or(bad("B-tree fixed sizes"))?,
            };
            // Index nodes of a fixed-size tree hold child identifiers, not values, each
            // followed by a child hash in a hashed tree (`btn_index_node_val_t`).
            let index_val = if flags & NODE_HASHED != 0 {
                CHILD_LEN.saturating_add(CHILD_HASH_LEN)
            } else {
                CHILD_LEN
            };
            Some(FixedSizes {
                key: sizes.key,
                val: if is_leaf { sizes.val } else { index_val },
            })
        } else {
            None
        };

        let nkeys = header.nkeys.get() as usize;
        let entry_len = if fixed.is_some() {
            size_of::<KvOff>()
        } else {
            size_of::<KvLoc>()
        };
        if nkeys
            .checked_mul(entry_len)
            .is_none_or(|len| len > toc.len())
        {
            return Err(bad("B-tree table of contents"));
        }
        let key_area = key_start..key_end;
        let val_area = val_start..value_end;
        let mut entries = Vec::with_capacity(nkeys);
        for raw in toc.chunks_exact(entry_len).take(nkeys) {
            let ((k_off, k_len), (v_off, v_len)) = match fixed {
                Some(sizes) => {
                    let e: &KvOff = parse(raw, "B-tree table of contents", addr)?;
                    ((e.k.get(), sizes.key), (e.v.get(), sizes.val))
                }
                None => {
                    let e: &KvLoc = parse(raw, "B-tree table of contents", addr)?;
                    let (k, v) = (&e.k, &e.v);
                    (
                        (k.off.get(), usize::from(k.len.get())),
                        (v.off.get(), usize::from(v.len.get())),
                    )
                }
            };
            let key = key_start.saturating_add(usize::from(k_off));
            let key = key..key.saturating_add(k_len);
            // A ghost (no value) becomes an empty range at the end of the value area.
            let val = if v_off == OFF_INVALID {
                value_end..value_end
            } else {
                let start = value_end
                    .checked_sub(usize::from(v_off))
                    .ok_or(bad("B-tree entry location"))?;
                start..start.saturating_add(v_len)
            };
            if !within(&key, &key_area) || !within(&val, &val_area) {
                return Err(bad("B-tree entry location"));
            }
            if !is_leaf && val.len() < CHILD_LEN {
                return Err(bad("B-tree child pointer"));
            }
            entries.push(Entry { key, val });
        }
        let toc_len = toc.len();
        Ok(Node {
            addr,
            bytes,
            flags,
            level,
            toc_len,
            entries,
            info,
        })
    }

    pub fn addr(&self) -> u64 {
        self.addr
    }
    pub fn level(&self) -> u16 {
        self.level
    }
    pub fn flags(&self) -> u16 {
        self.flags
    }
    /// The committed table-of-contents capacity in bytes.
    pub fn toc_len(&self) -> usize {
        self.toc_len
    }
    pub fn is_leaf(&self) -> bool {
        self.flags & NODE_LEAF != 0
    }
    pub fn is_root(&self) -> bool {
        self.flags & NODE_ROOT != 0
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    /// The node size in bytes.
    pub fn size(&self) -> usize {
        self.bytes.len()
    }
    /// The object header at the start of the node.
    pub fn header(&self) -> Option<&ObjHeader> {
        ObjHeader::ref_from_prefix(&self.bytes).ok().map(|(h, _)| h)
    }
    /// The tree info of a root node.
    pub fn info(&self) -> Option<&BtreeInfo> {
        self.info.as_ref()
    }
    pub fn key(&self, index: usize) -> Option<&[u8]> {
        self.bytes.get(self.entries.get(index)?.key.clone())
    }
    pub fn value(&self, index: usize) -> Option<&[u8]> {
        self.bytes.get(self.entries.get(index)?.val.clone())
    }
    /// The child identifier of an index-node entry; a hash after it is skipped.
    pub fn child(&self, index: usize) -> Option<u64> {
        let (oid, _) = self.value(index)?.split_first_chunk::<CHILD_LEN>()?;
        Some(u64::from_le_bytes(*oid))
    }

    /// The index of the last entry whose key is less than or equal to `key`.
    fn last_le(&self, key: &[u8], cmp: &KeyCmp) -> Option<usize> {
        let count = self.entries.partition_point(|e| {
            let k = self.bytes.get(e.key.clone()).unwrap_or_default();
            cmp(k, key) != Ordering::Greater
        });
        count.checked_sub(1)
    }
}

fn within(inner: &Range<usize>, outer: &Range<usize>) -> bool {
    inner.start >= outer.start && inner.end <= outer.end && inner.start <= inner.end
}

/// A B-tree read through a comparator for its keys and a resolver for its child
/// identifiers (the identity for physical trees). Nodes below the root come from a node
/// cache that the trees of one volume share.
pub struct BTree {
    blocks: Blocks,
    root: Arc<Node>,
    node_size: usize,
    sizes: Option<FixedSizes>,
    cmp: Box<KeyCmp>,
    resolve: Box<Resolver>,
    nodes: NodeCache,
}

impl BTree {
    /// Opens the tree whose root has identifier `root`, keeping its other nodes in
    /// `nodes`.
    pub fn open(
        blocks: Blocks,
        nodes: NodeCache,
        root: u64,
        cmp: impl Fn(&[u8], &[u8]) -> Ordering + Send + Sync + 'static,
        resolve: impl Fn(u64) -> Result<u64> + Send + Sync + 'static,
    ) -> Result<BTree> {
        let addr = resolve(root)?;
        let root = read_root(&blocks, addr)?;
        let info = root.info().ok_or(corrupt("B-tree root", addr))?;
        let node_size = info.node_size.get() as usize;
        let (key, val) = (info.key_size.get() as usize, info.val_size.get() as usize);
        let sizes = (key != 0 && val != 0).then_some(FixedSizes { key, val });
        Ok(BTree {
            blocks,
            root: Arc::new(root),
            node_size,
            sizes,
            cmp: Box::new(cmp),
            resolve: Box::new(resolve),
            nodes,
        })
    }

    pub fn root(&self) -> &Arc<Node> {
        &self.root
    }

    /// The value stored under exactly `key`.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let cursor = self.seek(key)?;
        Ok(cursor
            .entry()
            .filter(|(k, _)| (self.cmp)(k, key) == Ordering::Equal)
            .map(|(_, v)| v.to_vec()))
    }

    /// A cursor at the last entry whose key is less than or equal to `key`. When every
    /// key is greater, the cursor sits before the first entry: `entry` is `None` and
    /// `next` moves to the first entry.
    pub fn seek(&self, key: &[u8]) -> Result<Cursor<'_>> {
        let mut path = Vec::new();
        let mut node = Arc::clone(&self.root);
        loop {
            let found = node.last_le(key, &self.cmp);
            if node.is_leaf() {
                let before_first = found.is_none();
                path.push((node, found.unwrap_or(0)));
                return Ok(Cursor {
                    tree: self,
                    path,
                    before_first,
                });
            }
            let index = found.unwrap_or(0);
            let child = self.child(&node, index)?;
            path.push((node, index));
            node = child;
        }
    }

    /// Calls `f` with each entry from `start` on (an entry equal to `start` included)
    /// and the address of its leaf, until `f` returns false or the tree ends.
    pub fn scan(
        &self,
        start: &[u8],
        mut f: impl FnMut(&[u8], &[u8], u64) -> Result<bool>,
    ) -> Result<()> {
        let mut cursor = self.seek(start)?;
        if cursor
            .entry()
            .is_none_or(|(k, _)| (self.cmp)(k, start) != Ordering::Equal)
        {
            cursor.next()?;
        }
        loop {
            let at = cursor.addr();
            let Some((k, v)) = cursor.entry() else {
                return Ok(());
            };
            if !f(k, v, at)? {
                return Ok(());
            }
            cursor.next()?;
        }
    }

    /// Loads the child at `index` of index node `parent`, checking that it sits one
    /// level below.
    fn child(&self, parent: &Node, index: usize) -> Result<Arc<Node>> {
        let oid = parent
            .child(index)
            .ok_or(corrupt("B-tree index node", parent.addr))?;
        let node = self.node((self.resolve)(oid)?)?;
        if parent.level.checked_sub(1) != Some(node.level) {
            return Err(corrupt("B-tree node level", node.addr));
        }
        Ok(node)
    }

    fn node(&self, addr: u64) -> Result<Arc<Node>> {
        let node = self.nodes.get_or_load(&addr, || {
            let bytes = self.blocks.read(addr, self.node_size, "B-tree node")?;
            let node = Node::decode(addr, bytes, self.sizes)?;
            if node.is_root() {
                return Err(corrupt("B-tree node flags", addr));
            }
            Ok(Arc::new(node))
        })?;
        // The cache is keyed by address alone; a node another tree cached there, which
        // only a corrupt image can produce, must still be the size this tree reads.
        if node.size() != self.node_size {
            return Err(corrupt("B-tree node size", addr));
        }
        Ok(node)
    }
}

/// Reads a root node. Its size is only known from its own footer, so try one block
/// first and then each larger power of two until the checksum and the footer agree.
pub(crate) fn read_root(blocks: &Blocks, addr: u64) -> Result<Node> {
    let mut size = blocks.block_size() as usize;
    loop {
        let bytes = blocks.read(addr, size, "B-tree root")?;
        if checksum::verify(&bytes) {
            let node = Node::decode(addr, bytes, None)?;
            let node_size = node.info().map(|info| info.node_size.get() as usize);
            if !node.is_root() || node_size != Some(size) {
                return Err(corrupt("B-tree root", addr));
            }
            return Ok(node);
        }
        size = size.saturating_mul(2);
        if size > MAX_NODE_SIZE {
            return Err(corrupt("B-tree node checksum", addr));
        }
    }
}

/// A position in a tree. `next` walks forward across leaves.
pub struct Cursor<'t> {
    tree: &'t BTree,
    /// The node and entry index at each level, root first.
    path: Vec<(Arc<Node>, usize)>,
    before_first: bool,
}

impl Cursor<'_> {
    /// The block address of the leaf the cursor is in, for error reports.
    pub fn addr(&self) -> u64 {
        let leaf = self.path.last().map(|(leaf, _)| leaf);
        leaf.unwrap_or(&self.tree.root).addr
    }

    /// The key and value under the cursor, or `None` before the first entry or past
    /// the last.
    pub fn entry(&self) -> Option<(&[u8], &[u8])> {
        if self.before_first {
            return None;
        }
        let (leaf, index) = self.path.last()?;
        Some((leaf.key(*index)?, leaf.value(*index)?))
    }

    /// Moves to the next entry and returns it, or `None` at the end of the tree. Not an
    /// `Iterator`: the entry borrows from the cursor.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        let moved = if self.before_first {
            self.before_first = false;
            match self.path.last() {
                Some((leaf, _)) if !leaf.is_empty() => true,
                _ => self.advance()?,
            }
        } else {
            self.advance()?
        };
        Ok(if moved { self.entry() } else { None })
    }

    /// Steps to the following entry, climbing to the nearest level that has one and
    /// descending to the leftmost leaf below it. Clears the path at the end.
    ///
    /// Each key must follow the one before. Index entries that share a child would
    /// otherwise make a scan visit that subtree once per path to it, which a few
    /// corrupt nodes turn into billions of entries.
    fn advance(&mut self) -> Result<bool> {
        // The leaf being left, kept only when the step crosses into another one.
        let mut left: Option<(Arc<Node>, usize)> = None;
        loop {
            let next_level = self
                .path
                .iter()
                .rposition(|(node, index)| index.checked_add(1).is_some_and(|i| i < node.len()));
            let Some(level) = next_level else {
                self.path.clear();
                return Ok(false);
            };
            if left.is_none() && level.saturating_add(1) < self.path.len() {
                left = self.path.last().map(|(leaf, i)| (Arc::clone(leaf), *i));
            }
            self.path.truncate(level.saturating_add(1));
            let Some((node, index)) = self.path.last_mut() else {
                return Ok(false);
            };
            *index = index.saturating_add(1);
            let (mut node, mut index) = (Arc::clone(node), *index);
            while !node.is_leaf() {
                let child = self.tree.child(&node, index)?;
                self.path.push((Arc::clone(&child), 0));
                (node, index) = (child, 0);
            }
            if !node.is_empty() {
                self.check_order(left.as_ref())?;
                return Ok(true);
            }
        }
    }

    /// Checks that the entry under the cursor follows the previous one: the entry before
    /// it in its leaf, or the entry `left` when the cursor has just crossed leaves. Keys
    /// the comparator calls equal must at least differ in their bytes.
    fn check_order(&self, left: Option<&(Arc<Node>, usize)>) -> Result<()> {
        let Some((leaf, index)) = self.path.last() else {
            return Ok(());
        };
        let before = match left {
            Some((node, i)) => node.key(*i),
            None => index.checked_sub(1).and_then(|i| leaf.key(i)),
        };
        let (Some(before), Some(key)) = (before, leaf.key(*index)) else {
            return Ok(());
        };
        match (self.tree.cmp)(before, key) {
            Ordering::Less => Ok(()),
            Ordering::Equal if before != key => Ok(()),
            _ => Err(corrupt("B-tree key order", leaf.addr)),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::cache::node_cache;
    use crate::ondisk::btree::Nloc;
    use std::sync::Arc;
    use zerocopy::IntoBytes;

    /// Builds a single-node tree (root and leaf) with fixed 16-byte keys and values,
    /// laid out the way the reference describes: table of contents, keys growing up,
    /// values growing down from the info footer.
    pub(crate) fn fixed_leaf(entries: &[([u8; 16], [u8; 16])]) -> Vec<u8> {
        let entries: Vec<_> = entries.iter().map(|(k, v)| (*k, v.to_vec())).collect();
        fixed_node(true, 0, &entries)
    }

    /// A node of a tree with fixed 16-byte keys and values at `level`: a leaf holds the
    /// values given, an index node 8-byte child identifiers. A root ends in the info.
    fn fixed_node(root: bool, level: u16, entries: &[([u8; 16], Vec<u8>)]) -> Vec<u8> {
        let size = 4096;
        let mut node = vec![0u8; size];
        let toc_len = 4 * entries.len().max(1);
        let key_start = HEADER_LEN + toc_len;
        let value_end = if root { size - INFO_LEN } else { size };
        let mut vals_len = 0;
        for (i, (k, v)) in entries.iter().enumerate() {
            vals_len += v.len();
            let (k_off, v_off) = (16 * i, vals_len);
            let at = HEADER_LEN + 4 * i;
            node[at..at + 2].copy_from_slice(&(k_off as u16).to_le_bytes());
            node[at + 2..at + 4].copy_from_slice(&(v_off as u16).to_le_bytes());
            node[key_start + k_off..][..16].copy_from_slice(k);
            node[value_end - v_off..][..v.len()].copy_from_slice(v);
        }
        let keys_len = 16 * entries.len();
        let kind = if root { TYPE_BTREE } else { TYPE_BTREE_NODE };
        let mut flags = NODE_FIXED_KV_SIZE;
        if root {
            flags |= NODE_ROOT;
        }
        if level == 0 {
            flags |= NODE_LEAF;
        }
        let header = NodeHeader {
            header: crate::ondisk::ObjHeader {
                checksum: 0.into(),
                oid: 100.into(),
                xid: 1.into(),
                type_and_flags: (kind | 0x4000_0000).into(),
                subtype: 0x0b.into(),
            },
            flags: flags.into(),
            level: level.into(),
            nkeys: (entries.len() as u32).into(),
            table_space: Nloc {
                off: 0.into(),
                len: (toc_len as u16).into(),
            },
            free_space: Nloc {
                off: (keys_len as u16).into(),
                len: ((value_end - key_start - keys_len - vals_len) as u16).into(),
            },
            key_free_list: Nloc {
                off: OFF_INVALID.into(),
                len: 0.into(),
            },
            val_free_list: Nloc {
                off: OFF_INVALID.into(),
                len: 0.into(),
            },
        };
        node[..HEADER_LEN].copy_from_slice(header.as_bytes());
        if root {
            let info = BtreeInfo {
                flags: 0x10.into(),
                node_size: (size as u32).into(),
                key_size: 16.into(),
                val_size: 16.into(),
                longest_key: 16.into(),
                longest_val: 16.into(),
                key_count: (entries.len() as u64).into(),
                node_count: 1.into(),
            };
            node[value_end..].copy_from_slice(info.as_bytes());
        }
        stamp(&mut node);
        node
    }

    pub(crate) fn stamp(object: &mut [u8]) {
        let sum = checksum::fletcher64(&object[8..]);
        object[..8].copy_from_slice(&sum.to_le_bytes());
    }

    fn buf(bytes: &[u8]) -> AlignedBuf {
        let mut buf = AlignedBuf::zeroed(bytes.len());
        buf.copy_from_slice(bytes);
        buf
    }

    fn key(n: u64) -> [u8; 16] {
        let mut k = [0u8; 16];
        k[..8].copy_from_slice(&n.to_le_bytes());
        k
    }

    fn by_first_u64(a: &[u8], b: &[u8]) -> Ordering {
        let n = |k: &[u8]| u64::from_le_bytes(k[..8].try_into().unwrap());
        n(a).cmp(&n(b))
    }

    #[test]
    fn fixed_leaf_round_trips() {
        let entries: Vec<_> = (0..5).map(|i| (key(i * 10), [i as u8; 16])).collect();
        let node = Node::decode(7, buf(&fixed_leaf(&entries)), None).unwrap();
        assert_eq!(node.len(), 5);
        for (i, (k, v)) in entries.iter().enumerate() {
            assert_eq!(node.key(i).unwrap(), k);
            assert_eq!(node.value(i).unwrap(), v);
        }
        assert_eq!(node.last_le(&key(25), &by_first_u64), Some(2));
        assert_eq!(node.last_le(&key(0), &by_first_u64), Some(0));
        assert_eq!(node.last_le(&key(99), &by_first_u64), Some(4));
    }

    #[test]
    fn toc_pointing_outside_the_node_is_corrupt() {
        let mut bytes = fixed_leaf(&[(key(1), [1; 16])]);
        // Point the first value 4000 bytes back from the footer, before the value area.
        bytes[HEADER_LEN + 2..HEADER_LEN + 4].copy_from_slice(&4000u16.to_le_bytes());
        stamp(&mut bytes);
        let err = Node::decode(9, buf(&bytes), None).unwrap_err();
        assert!(
            matches!(err, crate::Error::Corrupt { block: 9, .. }),
            "{err}"
        );

        // A key count far beyond the table of contents.
        let mut bytes = fixed_leaf(&[(key(1), [1; 16])]);
        bytes[36..40].copy_from_slice(&u32::MAX.to_le_bytes());
        stamp(&mut bytes);
        assert!(Node::decode(9, buf(&bytes), None).is_err());
    }

    /// Counts reads, each slow enough for the other threads to arrive meanwhile.
    struct Counting {
        inner: crate::MemDevice,
        reads: std::sync::atomic::AtomicU64,
    }

    impl crate::BlockDevice for Counting {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(20));
            self.inner.read_at(offset, buf)
        }
        fn len(&self) -> u64 {
            self.inner.len()
        }
    }

    #[test]
    fn sixteen_threads_missing_one_node_read_it_once() {
        let entries: Vec<_> = (1..=4).map(|i| (key(i), [i as u8; 16])).collect();
        let root = fixed_leaf(&entries);
        // Block 2: the same entries as a leaf below a root, with no info footer.
        let mut leaf = root.clone();
        leaf[24..28].copy_from_slice(&(TYPE_BTREE_NODE | 0x4000_0000).to_le_bytes());
        leaf[32..34].copy_from_slice(&(NODE_LEAF | NODE_FIXED_KV_SIZE).to_le_bytes());
        stamp(&mut leaf);
        let mut image = vec![0u8; 4096];
        image.extend(root);
        image.extend(leaf);
        let dev = Arc::new(Counting {
            inner: crate::MemDevice::new(image),
            reads: 0.into(),
        });
        let blocks = Blocks::new(dev.clone(), 4096);
        let tree = BTree::open(blocks, node_cache(1 << 20), 1, by_first_u64, Ok).unwrap();
        let before = dev.reads.load(std::sync::atomic::Ordering::Relaxed);

        let barrier = std::sync::Barrier::new(16);
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    barrier.wait();
                    assert_eq!(tree.node(2).unwrap().len(), 4);
                });
            }
        });
        let reads = dev.reads.load(std::sync::atomic::Ordering::Relaxed) - before;
        assert_eq!(reads, 1);
        let stats = tree.nodes.stats();
        assert_eq!((stats.misses, stats.hits), (1, 15));
    }

    /// Index nodes whose entries all point at one child make a tree with few nodes and
    /// exponentially many paths: four levels of 100 entries list 10^8 entries. A scan
    /// must stop at the first entry that does not follow the one before it.
    #[test]
    fn a_child_shared_by_every_entry_ends_the_scan() {
        let index = |child: u64| -> Vec<_> {
            (0..100)
                .map(|i| (key(i), child.to_le_bytes().to_vec()))
                .collect()
        };
        let leaf: Vec<_> = (0..100).map(|i| (key(i), vec![i as u8; 16])).collect();
        let mut image = vec![0u8; 4096];
        image.extend(fixed_node(true, 3, &index(2)));
        image.extend(fixed_node(false, 2, &index(3)));
        image.extend(fixed_node(false, 1, &index(4)));
        image.extend(fixed_node(false, 0, &leaf));
        let blocks = Blocks::new(Arc::new(crate::MemDevice::new(image)), 4096);
        let tree = BTree::open(blocks, node_cache(1 << 20), 1, by_first_u64, Ok).unwrap();

        let mut seen = 0;
        let result = tree.scan(&key(0), |_, _, _| {
            seen += 1;
            Ok(seen < 1_000_000)
        });
        assert!(
            matches!(result, Err(crate::Error::Corrupt { block: 4, .. })),
            "{result:?} after {seen} entries"
        );
        assert_eq!(seen, 100);
    }

    #[test]
    fn tree_seek_get_and_walk() {
        let entries: Vec<_> = (1..=4).map(|i| (key(i * 10), [i as u8; 16])).collect();
        let mut image = vec![0u8; 4096];
        image.extend(fixed_leaf(&entries));
        let blocks = Blocks::new(Arc::new(crate::MemDevice::new(image)), 4096);
        let tree = BTree::open(blocks, node_cache(1 << 20), 1, by_first_u64, Ok).unwrap();

        assert_eq!(tree.get(&key(30)).unwrap(), Some(vec![3; 16]));
        assert_eq!(tree.get(&key(31)).unwrap(), None);

        let mut cursor = tree.seek(&key(5)).unwrap();
        assert!(cursor.entry().is_none());
        let mut seen = Vec::new();
        while let Some((k, _)) = cursor.next().unwrap() {
            seen.push(k[0]);
        }
        assert_eq!(seen, [10, 20, 30, 40]);
    }
}
