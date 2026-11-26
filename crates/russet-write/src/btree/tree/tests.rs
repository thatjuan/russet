use std::io::Read;
use std::sync::Arc;

use flate2::read::GzDecoder;
use russet_core::btree::BTree;
use russet_core::cache::node_cache;
use russet_core::catalog::{compare_keys, key_header};
use russet_core::checksum;
use russet_core::names::{NameRule, hash};
use russet_core::ondisk::catalog::TYPE_DIR_REC;
use russet_core::ondisk::snapshot::SpacemanHead;
use russet_core::ondisk::{OmapPhys, parse};
use russet_core::{Container, MemDevice, Volume, WritableDevice};

use super::*;
use crate::device::tests::Rng;

const SIZE: usize = 4096;
const XID: u64 = 7;
const ROOT_OID: u64 = 1;

#[derive(Clone, Copy, Debug)]
enum Kind {
    Catalog,
    Omap,
    ExtentRef,
    Queue,
}

impl Kind {
    fn info(self) -> BtreeInfo {
        let (flags, key, val) = match self {
            Self::Catalog => (0x42u32, 0u32, 0u32),
            Self::Omap => (0x12, 16, 16),
            Self::ExtentRef => (0x52, 0, 0),
            Self::Queue => (0x0e, 16, 8),
        };
        BtreeInfo {
            flags: flags.into(),
            node_size: (SIZE as u32).into(),
            key_size: key.into(),
            val_size: val.into(),
            longest_key: 0.into(),
            longest_val: 0.into(),
            key_count: 0.into(),
            node_count: 1.into(),
        }
    }

    fn object(self, oid: u64) -> ObjHeader {
        let (storage, subtype) = match self {
            Self::Catalog => (0u32, 0x0eu32),
            Self::Omap => (OBJ_PHYSICAL, 0x0b),
            Self::ExtentRef => (OBJ_PHYSICAL, 0x0f),
            Self::Queue => (OBJ_EPHEMERAL, 0x09),
        };
        ObjHeader {
            checksum: 0.into(),
            oid: oid.into(),
            xid: XID.into(),
            type_and_flags: storage.into(),
            subtype: subtype.into(),
        }
    }

    fn max_key(self) -> usize {
        match self {
            Self::Catalog => 268,
            Self::Omap | Self::Queue => 16,
            Self::ExtentRef => 8,
        }
    }

    fn cmp(self, a: &[u8], b: &[u8]) -> Ordering {
        match self {
            Self::Catalog => compare_keys(NameRule::CaseInsensitive)(a, b),
            Self::Omap => russet_core::omap::compare_keys(a, b),
            Self::ExtentRef => compare_keys(NameRule::Exact)(a, b),
            Self::Queue => compare_free_queue_keys(a, b),
        }
    }

    fn key(self, i: u64) -> Vec<u8> {
        match self {
            Self::Catalog => {
                let name = format!("doc-{i}-{}", "x".repeat(i as usize % 64));
                let canonical = NameRule::CaseInsensitive
                    .canonical(name.as_bytes())
                    .unwrap();
                let field = (hash(&canonical) << 10) | (name.len() as u32 + 1);
                [
                    key_header(i % 13 + 2, TYPE_DIR_REC).as_slice(),
                    &field.to_le_bytes(),
                    name.as_bytes(),
                    &[0],
                ]
                .concat()
            }
            Self::Omap | Self::Queue => {
                [(i % 11 + 1).to_le_bytes(), (i * 17 + 256).to_le_bytes()].concat()
            }
            Self::ExtentRef => key_header(i + 256, 2).to_vec(),
        }
    }

    fn value(self, rng: &mut Rng) -> Option<Vec<u8>> {
        match self {
            Self::Catalog => Some(vec![rng.next() as u8; 13 + rng.below(720) as usize]),
            Self::Omap => Some(
                [
                    0u32.to_le_bytes().as_slice(),
                    &(SIZE as u32).to_le_bytes(),
                    &rng.next().to_le_bytes(),
                ]
                .concat(),
            ),
            Self::ExtentRef => Some(
                [
                    rng.below(128).to_le_bytes().as_slice(),
                    &rng.next().to_le_bytes(),
                    &1u32.to_le_bytes(),
                ]
                .concat(),
            ),
            Self::Queue => (rng.below(3) != 0).then(|| (2 + rng.below(99)).to_le_bytes().to_vec()),
        }
    }
}

fn stamp(bytes: &mut [u8]) {
    let sum = checksum::fletcher64(&bytes[8..]);
    bytes[..8].copy_from_slice(&sum.to_le_bytes());
}

struct Image(Arc<MemDevice>);

impl Image {
    fn new() -> Self {
        Self(Arc::new(MemDevice::new(vec![0; 256 * SIZE])))
    }

    fn blocks(&self) -> Blocks {
        Blocks::new(self.0.clone(), SIZE as u32)
    }

    fn write(&self, addr: u64, mut bytes: AlignedBuf) {
        stamp(&mut bytes);
        self.0.write_at(addr * SIZE as u64, &bytes).unwrap();
    }

    fn empty(&self, kind: Kind) -> MutTree {
        let info = kind.info();
        let builder = NodeBuilder::new(&info, kind.max_key()).unwrap();
        self.write(
            ROOT_OID,
            builder
                .build(kind.object(ROOT_OID), 0, Some(&info), &[])
                .unwrap(),
        );
        self.load(kind)
    }

    fn load(&self, kind: Kind) -> MutTree {
        MutTree::load(
            &self.blocks(),
            ROOT_OID,
            kind.max_key(),
            move |a, b| kind.cmp(a, b),
            Ok,
        )
        .unwrap()
    }

    /// Reopen through the production reader after placing staged nodes at fresh
    /// addresses. Verify the entire resulting image, including separator keys.
    fn check(&self, tree: &MutTree, kind: Kind, map: &BTreeMap<Vec<u8>, Option<Vec<u8>>>) {
        let mut placed = BTreeMap::new();
        let mut addresses = BTreeMap::new();
        let mut relocated = |node: ChangedNode<'_>, addr: u64| {
            let oid = match (tree.storage(), node.id()) {
                (Storage::Physical, _) => addr,
                (_, NodeId::Existing(oid)) => oid,
                (_, NodeId::New(_)) => addr + 1000,
            };
            let bytes = node
                .encode(oid, XID + 1, |id| {
                    placed
                        .get(&id)
                        .copied()
                        .or(match id {
                            NodeId::Existing(oid) => Some(oid),
                            NodeId::New(_) => None,
                        })
                        .ok_or(Error::InvalidNode("child not placed"))
                })
                .unwrap();
            assert_eq!(&bytes[..8], &[0; 8]);
            self.write(addr, bytes);
            placed.insert(node.id(), oid);
            addresses.insert(oid, addr);
        };
        for (node, addr) in tree.changed_nodes().zip(8..) {
            relocated(node, addr);
        }
        let root = placed.get(&tree.root()).copied().unwrap_or(ROOT_OID);
        let addr = |id| addresses.get(&id).copied().unwrap_or(id);
        let blocks = self.blocks();
        let mut seen = BTreeSet::new();
        let mut todo = vec![(root, None, None::<Vec<u8>>)];
        while let Some((oid, level, first)) = todo.pop() {
            let at = addr(oid);
            assert!(seen.insert(at), "repeated node {at}");
            let bytes = blocks.read(at, SIZE, "test tree").unwrap();
            let node = Node::decode(at, bytes, tree.builder.fixed).unwrap();
            assert_eq!(node.header().unwrap().oid.get(), oid);
            if let Some(p) = level {
                assert_eq!(node.level(), p);
            }
            if let Some(first) = first {
                assert_eq!(node.key(0), Some(first.as_slice()));
            }
            if let Some(fixed) = tree.builder.fixed_toc(node.level(), node.is_root()) {
                let grown = if tree.builder.ghosts() && node.level() == 0 {
                    node.len().next_multiple_of(8) * 4
                } else {
                    0
                };
                assert_eq!(node.toc_len(), fixed.max(grown), "table of node {at}");
            }
            if node.is_root() {
                let info = node.info().unwrap();
                assert_eq!(info.key_count.get(), map.len() as u64);
                assert_eq!(info.node_count.get(), tree.info().node_count.get());
                assert_eq!(
                    info.longest_key.get(),
                    map.keys().map(Vec::len).max().unwrap_or(0) as u32
                );
                assert_eq!(
                    info.longest_val.get(),
                    map.values()
                        .filter_map(Option::as_ref)
                        .map(Vec::len)
                        .max()
                        .unwrap_or(0) as u32
                );
            } else {
                assert!(!node.is_empty());
            }
            if !node.is_leaf() {
                for i in 0..node.len() {
                    // Own the separator while visiting the child on the stack.
                    todo.push((
                        node.child(i).unwrap(),
                        Some(node.level() - 1),
                        Some(node.key(i).unwrap().to_vec()),
                    ));
                }
            }
        }
        assert_eq!(seen.len() as u64, tree.info().node_count.get());
        let reader = BTree::open(
            blocks,
            node_cache(64 * SIZE as u64),
            root,
            move |a, b| kind.cmp(a, b),
            move |id| Ok(addresses.get(&id).copied().unwrap_or(id)),
        )
        .unwrap();
        let mut actual = Vec::new();
        let mut cursor = reader.seek(&[]).unwrap();
        while let Some((k, v)) = cursor.next().unwrap() {
            actual.push((k.to_vec(), v.to_vec()));
        }
        let mut expected: Vec<_> = map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone().unwrap_or_default()))
            .collect();
        expected.sort_by(|a, b| kind.cmp(&a.0, &b.0));
        assert_eq!(actual, expected, "{kind:?}");
    }
}

/// Ghosts take table entries but no value space, so a free-queue leaf outgrows its
/// fixed table of 144 entries before its space. Its table then grows eight entries at
/// a time, as macOS grows the leaves it writes. The step A gate (#72) failed rewriting
/// a leaf of 176 ghosts that macOS had left.
#[test]
fn a_queue_leaf_grows_its_table_past_capacity_until_its_space_runs_out() {
    let disk = Image::new();
    let kind = Kind::Queue;
    let mut tree = disk.empty(kind);
    let mut expected = BTreeMap::new();
    // A root leaf has 4,000 bytes for entries: 200 ghosts of 16 + 4 bytes.
    for i in 0..200 {
        let key = kind.key(i);
        tree.insert(&key, None).unwrap();
        expected.insert(key, None);
    }
    assert_eq!(tree.info().node_count.get(), 1);
    disk.check(&tree, kind, &expected);
    let key = kind.key(200);
    tree.insert(&key, None).unwrap();
    expected.insert(key, None);
    assert_eq!(tree.info().node_count.get(), 3);
    disk.check(&tree, kind, &expected);
}

/// A record near the largest a node holds, such as a 3,804-byte embedded attribute,
/// landing inside a full leaf: no split in two leaves room for it on either side, so
/// the leaf splits in three with the record alone in the middle.
#[test]
fn a_large_record_in_a_full_leaf_splits_it_in_three() {
    let disk = Image::new();
    let kind = Kind::Catalog;
    let mut tree = disk.empty(kind);
    let mut expected = BTreeMap::new();
    // Short names (i a multiple of 64) and 100-byte values: 29 fill a root leaf.
    let small: Vec<_> = (0..29).map(|i| kind.key(i * 64)).collect();
    for key in &small {
        tree.insert(key, Some(vec![7; 100])).unwrap();
        expected.insert(key.clone(), Some(vec![7; 100]));
    }
    assert_eq!(tree.info().node_count.get(), 1);
    let mut sorted = small.clone();
    sorted.sort_by(|a, b| kind.cmp(a, b));
    let middle = (1..)
        .map(|i| kind.key(i * 64 + 1))
        .find(|key| {
            let at = sorted.partition_point(|k| kind.cmp(k, key) == Ordering::Less);
            (10..20).contains(&at)
        })
        .unwrap();
    let large = vec![9; 3807];
    tree.insert(&middle, Some(large.clone())).unwrap();
    expected.insert(middle, Some(large));
    assert_eq!(tree.info().node_count.get(), 4);
    disk.check(&tree, kind, &expected);
}

fn random_edits(kind: Kind) {
    let disk = Image::new();
    let mut tree = disk.empty(kind);
    let mut rng = Rng(0x4ba9_02a4);
    let mut expected = BTreeMap::new();
    let mut covered = [0; 3];
    for _ in 0..470 {
        let key = kind.key(rng.below(380));
        let value = kind.value(&mut rng);
        let previous = expected.get(&key);
        if previous.is_none() {
            tree.insert(&key, value.clone()).unwrap();
            expected.insert(key.clone(), value);
            covered[0] += 1;
        } else if rng.below(3) == 0 {
            tree.remove(&key).unwrap();
            expected.remove(&key);
            covered[2] += 1;
        } else {
            tree.replace(&key, value.clone()).unwrap();
            expected.insert(key.clone(), value);
            covered[1] += 1;
        }
        assert_eq!(
            tree.get(&key).unwrap().map(|r| r.value),
            expected.get(&key).cloned()
        );
        disk.check(&tree, kind, &expected);
    }
    assert!(covered.into_iter().all(|n| n > 10));
    assert!(tree.info().node_count.get() > 1, "{kind:?} never split");
}

#[test]
fn catalog_properties() {
    random_edits(Kind::Catalog);
}
#[test]
fn object_map_properties() {
    random_edits(Kind::Omap);
}
#[test]
fn extent_reference_properties() {
    random_edits(Kind::ExtentRef);
}
#[test]
fn free_queue_properties() {
    random_edits(Kind::Queue);
}

fn add_large_catalog_record(
    tree: &mut MutTree,
    map: &mut BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    i: u64,
) {
    let name = format!("long-{i:04}-{}", "a".repeat(239));
    let field = (name.len() as u32 + 1).to_le_bytes();
    let key = [
        key_header(i + 2, TYPE_DIR_REC).as_slice(),
        &field,
        name.as_bytes(),
        &[0],
    ]
    .concat();
    let value = Some(vec![i as u8; 950]);
    tree.insert(&key, value.clone()).unwrap();
    map.insert(key, value);
}

#[test]
fn a_root_split_adds_a_level_and_updates_its_footer() {
    let disk = Image::new();
    let mut tree = disk.empty(Kind::Catalog);
    let mut map = BTreeMap::new();
    for i in 0..4 {
        add_large_catalog_record(&mut tree, &mut map, i);
    }
    assert_eq!(tree.node(tree.root()).unwrap().level, 1);
    assert_eq!(tree.info().node_count.get(), 3);
    disk.check(&tree, Kind::Catalog, &map);
}

#[test]
fn a_full_leaf_splits_below_an_existing_root() {
    let disk = Image::new();
    let mut tree = disk.empty(Kind::Catalog);
    let mut map = BTreeMap::new();
    for i in 0..6 {
        add_large_catalog_record(&mut tree, &mut map, i);
    }
    let root = tree.node(tree.root()).unwrap();
    assert_eq!((root.level, root.entries.len()), (1, 3));
    disk.check(&tree, Kind::Catalog, &map);
}

#[test]
fn a_full_index_splits_below_an_existing_root() {
    let disk = Image::new();
    let mut tree = disk.empty(Kind::Catalog);
    let mut map = BTreeMap::new();
    let mut saw_two = false;
    for i in 0..150 {
        add_large_catalog_record(&mut tree, &mut map, i);
        let root = tree.node(tree.root()).unwrap();
        if root.level == 2 && root.entries.len() == 2 {
            saw_two = true;
        }
        if root.level == 2 && root.entries.len() == 3 {
            assert!(saw_two);
            disk.check(&tree, Kind::Catalog, &map);
            return;
        }
    }
    panic!("no non-root index split");
}

fn indexed(disk: &Image, kind: Kind, leaves: &[Vec<Record>]) -> MutTree {
    let mut info = kind.info();
    let builder = NodeBuilder::new(&info, kind.max_key()).unwrap();
    let mut index = Vec::new();
    let mut cmp_leaves: Vec<_> = leaves.iter().collect();
    cmp_leaves.sort_by(|a, b| kind.cmp(&a[0].key, &b[0].key));
    for (oid, records) in (2u64..).zip(cmp_leaves) {
        index.push(Record {
            key: records[0].key.clone(),
            value: Some(oid.to_le_bytes().to_vec()),
        });
        disk.write(
            oid,
            builder.build(kind.object(oid), 0, None, records).unwrap(),
        );
    }
    info.key_count = (leaves.iter().map(Vec::len).sum::<usize>() as u64).into();
    info.node_count = (leaves.len() as u64 + 1).into();
    info.longest_key = (leaves.iter().flatten().map(|r| r.key.len()).max().unwrap() as u32).into();
    info.longest_val = (leaves
        .iter()
        .flatten()
        .filter_map(|r| r.value.as_ref())
        .map(Vec::len)
        .max()
        .unwrap() as u32)
        .into();
    disk.write(
        ROOT_OID,
        builder
            .build(kind.object(ROOT_OID), 1, Some(&info), &index)
            .unwrap(),
    );
    disk.load(kind)
}

#[test]
fn removing_the_last_record_detaches_the_leaf_and_fixes_the_separator() {
    let disk = Image::new();
    let a = Record {
        key: Kind::Catalog.key(0),
        value: Some(vec![1; 130]),
    };
    let b = Record {
        key: Kind::Catalog.key(1),
        value: Some(vec![2; 20]),
    };
    let c = Record {
        key: Kind::Catalog.key(2),
        value: Some(vec![3; 20]),
    };
    let leaves = [vec![a.clone()], vec![b.clone()], vec![c.clone()]];
    let mut tree = indexed(&disk, Kind::Catalog, &leaves);
    tree.remove(&a.key).unwrap();
    assert_eq!(
        tree.removed_nodes().collect::<Vec<_>>(),
        [NodeLocation { oid: 2, block: 2 }]
    );
    assert_eq!(
        tree.changed_nodes().map(|n| n.id()).collect::<Vec<_>>(),
        [tree.root()]
    );
    let expected = BTreeMap::from([(b.key, b.value), (c.key, c.value)]);
    disk.check(&tree, Kind::Catalog, &expected);
}

#[test]
fn a_catalog_root_takes_the_place_of_its_lone_child_and_an_object_map_root_keeps_it() {
    for kind in [Kind::Catalog, Kind::Omap] {
        let all = records(kind, 6);
        let group = |i: usize| vec![vec![all[i].clone()], vec![all[i + 1].clone()]];
        let disk = Image::new();
        let mut tree = two_indexes(&disk, kind, &[group(0), group(2), group(4)]);
        let mut expected: BTreeMap<_, _> = all
            .iter()
            .map(|r| (r.key.clone(), r.value.clone()))
            .collect();
        // Emptying the last two index nodes leaves the root one child, the first.
        for record in &all[2..6] {
            tree.remove(&record.key).unwrap();
            expected.remove(&record.key);
            disk.check(&tree, kind, &expected);
        }
        let removed: Vec<_> = tree.removed_nodes().map(|n| n.oid).collect();
        match kind {
            // The first index node (oid 200) goes into the root, which keeps its leaves.
            Kind::Catalog => {
                assert_eq!(removed, [200, 203, 204, 205, 206, 207, 208]);
                assert_eq!((tree.height(), tree.info().node_count.get()), (2, 3));
            }
            _ => {
                assert_eq!(removed, [203, 204, 205, 206, 207, 208]);
                assert_eq!((tree.height(), tree.info().node_count.get()), (3, 4));
            }
        }
        // One leaf left: the catalog's root becomes that leaf.
        tree.remove(&all[1].key).unwrap();
        expected.remove(&all[1].key);
        disk.check(&tree, kind, &expected);
        let height = match kind {
            Kind::Catalog => 1,
            _ => 3,
        };
        assert_eq!(tree.height(), height, "{kind:?}");
    }
}

/// A tree of three levels over `groups`: the root, one index node for each group, and
/// one leaf for each list of records in it. Identifiers count up from 200 in key order,
/// each index node before its leaves, clear of the blocks `Image::check` places at.
fn two_indexes(disk: &Image, kind: Kind, groups: &[Vec<Vec<Record>>]) -> MutTree {
    let mut info = kind.info();
    let builder = NodeBuilder::new(&info, kind.max_key()).unwrap();
    let pointer = |key: &[u8], oid: u64| Record {
        key: key.to_vec(),
        value: Some(oid.to_le_bytes().to_vec()),
    };
    let mut ids = 200u64..;
    let mut top = Vec::new();
    for leaves in groups {
        let index_oid = ids.next().unwrap();
        let mut index = Vec::new();
        for records in leaves {
            let oid = ids.next().unwrap();
            index.push(pointer(&records[0].key, oid));
            let leaf = builder.build(kind.object(oid), 0, None, records).unwrap();
            disk.write(oid, leaf);
        }
        top.push(pointer(&index[0].key, index_oid));
        let node = builder.build(kind.object(index_oid), 1, None, &index);
        disk.write(index_oid, node.unwrap());
    }
    let records: Vec<&Record> = groups.iter().flatten().flatten().collect();
    info.key_count = (records.len() as u64).into();
    info.node_count = (ids.next().unwrap() - 199).into();
    info.longest_key = (records.iter().map(|r| r.key.len()).max().unwrap() as u32).into();
    let longest_val = records
        .iter()
        .filter_map(|r| r.value.as_ref())
        .map(Vec::len);
    info.longest_val = (longest_val.max().unwrap() as u32).into();
    let root = builder.build(kind.object(ROOT_OID), 2, Some(&info), &top);
    disk.write(ROOT_OID, root.unwrap());
    disk.load(kind)
}

/// `count` records of `kind` in key order.
fn records(kind: Kind, count: u64) -> Vec<Record> {
    let mut rng = Rng(0x5eed);
    let mut out: Vec<_> = (0..count)
        .map(|i| Record {
            key: kind.key(i),
            value: kind.value(&mut rng).or(Some(vec![1; 8])),
        })
        .collect();
    out.sort_by(|a, b| kind.cmp(&a.key, &b.key));
    out
}

#[test]
fn emptying_an_index_node_detaches_it_and_repairs_the_separators_above() {
    for kind in [Kind::Catalog, Kind::Omap, Kind::ExtentRef] {
        let all = records(kind, 8);
        let group = |i: usize| vec![vec![all[i].clone()], vec![all[i + 1].clone()]];
        let disk = Image::new();
        let mut tree = two_indexes(&disk, kind, &[group(0), group(2), group(4), group(6)]);
        let mut expected: BTreeMap<_, _> = all
            .iter()
            .map(|r| (r.key.clone(), r.value.clone()))
            .collect();
        // The second index node (oid 203) goes with its two leaves, then the first, whose
        // removal changes the root's first separator.
        for i in [2, 3, 0, 1] {
            tree.remove(&all[i].key).unwrap();
            expected.remove(&all[i].key);
            disk.check(&tree, kind, &expected);
        }
        let removed: Vec<_> = tree.removed_nodes().map(|n| n.oid).collect();
        assert_eq!(removed, [200, 201, 202, 203, 204, 205], "{kind:?}");
        assert_eq!(tree.info().node_count.get(), 7, "{kind:?}");
        assert_eq!(tree.height(), 3, "{kind:?}");
    }
}

#[test]
fn removing_every_record_leaves_an_empty_leaf_root() {
    for kind in [Kind::Catalog, Kind::Omap, Kind::ExtentRef, Kind::Queue] {
        let all = records(kind, 4);
        let leaf = |i: usize| vec![all[i].clone()];
        let disk = Image::new();
        let mut tree = two_indexes(
            &disk,
            kind,
            &[vec![leaf(0), leaf(1)], vec![leaf(2), leaf(3)]],
        );
        for record in &all {
            tree.remove(&record.key).unwrap();
        }
        assert_eq!(tree.info().node_count.get(), 1, "{kind:?}");
        assert_eq!(tree.removed_nodes().count(), 6, "{kind:?}");
        assert_eq!(tree.height(), 1, "{kind:?}");
        disk.check(&tree, kind, &BTreeMap::new());
    }
}

#[test]
fn a_relocated_physical_child_copies_the_parent_while_a_virtual_child_keeps_its_id() {
    for (kind, expected) in [
        (Kind::Omap, vec![NodeId::Existing(2), NodeId::Existing(1)]),
        (Kind::Catalog, vec![NodeId::Existing(2)]),
    ] {
        let disk = Image::new();
        let key = kind.key(0);
        let record = Record {
            key: key.clone(),
            value: Some(vec![1; 16]),
        };
        let mut tree = indexed(&disk, kind, &[vec![record]]);
        let original = disk.0.to_vec();
        let value = Some(vec![2; 16]);
        tree.replace(&key, value.clone()).unwrap();
        assert_eq!(
            tree.changed_nodes().map(|n| n.id()).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(disk.0.to_vec(), original);
        disk.check(&tree, kind, &BTreeMap::from([(key, value)]));
        assert_eq!(&disk.0.to_vec()[..3 * SIZE], &original[..3 * SIZE]);
    }
}

#[test]
fn size_errors_leave_the_tree_unchanged() {
    let disk = Image::new();
    let mut tree = disk.empty(Kind::Catalog);
    assert!(matches!(
        tree.insert(&[0; 269], Some(vec![1])),
        Err(Error::KeyTooLong {
            len: 269,
            limit: 268
        })
    ));
    assert!(matches!(
        tree.insert(&Kind::Catalog.key(0), Some(vec![2; SIZE])),
        Err(Error::NodeFull)
    ));
    assert_eq!(tree.changed_nodes().count(), 0);
    disk.check(&tree, Kind::Catalog, &BTreeMap::new());
}

/// A record near the largest a node holds, first in a crowded leaf read from disk: the
/// leaf's own table leaves no room for it beside the record, so the left piece takes
/// the smallest table, as a new piece does. The operation fuzzer found it replacing an
/// attribute with one of 3,804 bytes.
#[test]
fn a_large_first_record_lets_its_leaf_take_a_smaller_table() {
    let disk = Image::new();
    let kind = Kind::Catalog;
    let mut tree = disk.empty(kind);
    let mut expected = BTreeMap::new();
    let mut keys: Vec<_> = (0..200).map(|i| kind.key(i * 64)).collect();
    for key in &keys {
        tree.insert(key, Some(vec![7; 40])).unwrap();
        expected.insert(key.clone(), Some(vec![7; 40]));
    }
    // The tables a commit gives these nodes, as a later transaction reads them back.
    for node in tree.changed.values_mut() {
        // Eight entries at a time, of 8 bytes each in a tree of variable-size records.
        node.toc_len = node.entries.len().next_multiple_of(8) * 8;
    }
    keys.sort_by(|a, b| kind.cmp(a, b));
    let first = tree.node(tree.root()).unwrap().entries[0].child().unwrap();
    assert!(tree.node(first).unwrap().toc_len >= 256);
    let large = vec![9; 3807];
    tree.replace(&keys[0], Some(large.clone())).unwrap();
    expected.insert(keys[0].clone(), Some(large));
    disk.check(&tree, kind, &expected);
}

#[test]
fn every_plain_ci_catalog_leaf_rebuilds_with_the_same_records() {
    let mut image = Vec::new();
    let fixture = include_bytes!("../../../../../fixtures/out/plain-ci.img.gz");
    GzDecoder::new(fixture.as_slice())
        .read_to_end(&mut image)
        .unwrap();
    let container = Arc::new(Container::open(Arc::new(MemDevice::new(image))).unwrap());
    let volume = Volume::open(
        container.clone(),
        &container.volumes().unwrap()[0],
        None,
        None,
    )
    .unwrap();
    let blocks = container.blocks();
    let root = volume.catalog().root().header().unwrap().oid.get();
    let catalog = MutTree::load(blocks, root, 268, compare_keys(volume.name_rule()), |oid| {
        volume
            .omap()
            .lookup(oid, container.xid())?
            .map(|m| m.paddr)
            .ok_or(russet_core::Error::NotFound)
    })
    .unwrap();
    let mut leaves = 0;
    for (&oid, leaf) in catalog.committed.iter().filter(|(_, n)| n.is_leaf()) {
        leaves += 1;
        let node = catalog.node(NodeId::Existing(oid)).unwrap();
        let records = node
            .entries
            .into_iter()
            .map(|e| e.record().unwrap())
            .collect::<Vec<_>>();
        let mut bytes = catalog
            .builder
            .build(*leaf.header().unwrap(), 0, leaf.info(), &records)
            .unwrap();
        stamp(&mut bytes);
        let decoded = Node::decode(leaf.addr(), bytes, catalog.builder.fixed).unwrap();
        assert_eq!(decoded.len(), leaf.len());
        for i in 0..leaf.len() {
            assert_eq!(decoded.key(i), leaf.key(i), "leaf {}, key {i}", leaf.addr());
            assert_eq!(
                decoded.value(i),
                leaf.value(i),
                "leaf {}, value {i}",
                leaf.addr()
            );
        }
    }
    assert!(leaves > 100);

    let addr = container.superblock().omap_oid.get();
    let bytes = blocks.read_object(addr, "object map").unwrap();
    let root = parse::<OmapPhys>(&bytes, "object map", addr)
        .unwrap()
        .tree_oid
        .get();
    assert_eq!(
        MutTree::load(blocks, root, 16, russet_core::omap::compare_keys, Ok)
            .unwrap()
            .storage(),
        Storage::Physical
    );
    let root = volume.superblock().extentref_tree_oid.get();
    assert_eq!(
        MutTree::load(blocks, root, 8, compare_keys(NameRule::Exact), Ok)
            .unwrap()
            .storage(),
        Storage::Physical
    );

    // The next issue uses the same view for both of the actual ephemeral queues.
    let locate = |oid| {
        container
            .checkpoint_mappings()
            .iter()
            .find(|m| m.oid.get() == oid)
            .map(|m| m.paddr.get())
            .ok_or(russet_core::Error::NotFound)
    };
    let addr = locate(container.superblock().spaceman_oid.get()).unwrap();
    let bytes = blocks.read_object(addr, "space manager").unwrap();
    let sm = parse::<SpacemanHead>(&bytes, "space manager", addr).unwrap();
    for queue in &sm.free_queues[..2] {
        let mut tree = MutTree::load(
            blocks,
            queue.tree_oid.get(),
            16,
            compare_free_queue_keys,
            locate,
        )
        .unwrap();
        assert_eq!(tree.storage(), Storage::Ephemeral);
        tree.rewrite_all_ephemeral().unwrap();
        assert_eq!(
            tree.changed_nodes().count() as u64,
            tree.info().node_count.get()
        );
    }
}
