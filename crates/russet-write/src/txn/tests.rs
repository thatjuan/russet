use std::collections::BTreeSet;
use std::io::Read;
use std::sync::Arc;

use flate2::read::GzDecoder;
use russet_core::btree::{BTree, FixedSizes, Node};
use russet_core::cache::node_cache;
use russet_core::catalog::key_header;
use russet_core::device::Blocks;
use russet_core::names::hash;
use russet_core::omap::{self, Omap};
use russet_core::ondisk::catalog::{
    DT_REG, DrecVal, INO_EXT_TYPE_NAME, INODE_NO_RSRC_FORK, InodeVal, TYPE_DIR_REC, TYPE_INODE,
};
use russet_core::ondisk::object::{OBJ_PHYSICAL, TYPE_BTREE, TYPE_BTREE_NODE, TYPE_FS, TYPE_OMAP};
use russet_core::ondisk::{ObjHeader, OmapKey, OmapPhys};
use russet_core::{InodeId, MemDevice, Volume, WritableDevice, checksum};

use super::*;

const NOW: u64 = 1_800_000_000_000_000_000;
const OMAP_SIZES: FixedSizes = FixedSizes { key: 16, val: 16 };

fn fixture() -> (Arc<MemDevice>, Arc<Container>, Volume) {
    let fixture = include_bytes!("../../../../fixtures/out/plain-ci.img.gz");
    let mut image = Vec::new();
    GzDecoder::new(fixture.as_slice())
        .read_to_end(&mut image)
        .unwrap();
    let disk = Arc::new(MemDevice::new(image));
    let container = Arc::new(Container::open(disk.clone()).unwrap());
    let volume = Volume::open(
        container.clone(),
        &container.volumes().unwrap()[0],
        None,
        None,
    )
    .unwrap();
    (disk, container, volume)
}

fn stage_inode_change(tx: &mut Txn, volume: &Volume) -> InodeId {
    let files = volume.lookup(volume.root(), b"files").unwrap().unwrap().id;
    let inode = volume.lookup(files, b"size-4097").unwrap().unwrap().id;
    let key = key_header(inode.0, TYPE_INODE);
    let mut value = tx.catalog().get(&key).unwrap().unwrap().value.unwrap();
    InodeVal::mut_from_prefix(&mut value).unwrap().0.mod_time = NOW.into();
    tx.catalog_mut().replace(&key, Some(value)).unwrap();
    inode
}

fn header(object: &PlacedObject) -> &ObjHeader {
    parse(&object.bytes, "test staged object", object.block).unwrap()
}

fn staged_volume(prepared: &Prepared) -> &PlacedObject {
    prepared
        .objects
        .iter()
        .find(|object| header(object).kind() == TYPE_FS)
        .unwrap()
}

fn map_path(container: &Container, mut addr: u64, oid: u64) -> Vec<u64> {
    let blocks = container.blocks();
    let bytes = blocks.read_object(addr, "test object map").unwrap();
    let omap = parse::<OmapPhys>(&bytes, "test object map", addr).unwrap();
    let mut path = vec![addr];
    addr = omap.tree_oid.get();
    let wanted = OmapKey {
        oid: oid.into(),
        xid: container.xid().into(),
    };
    loop {
        path.push(addr);
        let bytes = blocks.read_object(addr, "test object-map tree").unwrap();
        let node = Node::decode(addr, bytes, Some(OMAP_SIZES)).unwrap();
        if node.is_leaf() {
            return path;
        }
        let index = (0..node.len())
            .take_while(|&i| omap::compare_keys(node.key(i).unwrap(), wanted.as_bytes()).is_le())
            .count()
            .saturating_sub(1);
        addr = node.child(index).unwrap();
    }
}

fn verify_placement(prepared: &Prepared, container: &Container) {
    let all: BTreeSet<_> = prepared.objects.iter().map(|o| o.block).collect();
    let mut seen = BTreeSet::new();
    for object in &prepared.objects {
        let edge = |child| {
            assert!(
                !all.contains(&child) || seen.contains(&child),
                "child {child} has not been placed"
            )
        };
        assert!(!prepared.committed_bitmap.get(object.block));
        assert!(prepared.allocation.bitmap.get(object.block));
        assert_eq!(object.bytes.len(), container.block_size() as usize);
        let h = header(object);
        assert_eq!(h.xid.get(), prepared.xid);
        let physical = h.type_and_flags.get() & OBJ_STORAGE_MASK == OBJ_PHYSICAL;
        if physical {
            assert_eq!(h.oid.get(), object.block);
        }
        assert!(checksum::verify(&object.bytes));
        match h.kind() {
            TYPE_BTREE | TYPE_BTREE_NODE => {
                let mut bytes = AlignedBuf::zeroed(object.bytes.len());
                bytes.copy_from_slice(&object.bytes);
                let sizes = (h.subtype.get() == TYPE_OMAP).then_some(OMAP_SIZES);
                let node = Node::decode(object.block, bytes, sizes).unwrap();
                if physical && !node.is_leaf() {
                    for i in 0..node.len() {
                        edge(node.child(i).unwrap());
                    }
                }
            }
            TYPE_FS => {
                let volume =
                    parse::<ApfsSuperblock>(&object.bytes, "test volume superblock", object.block)
                        .unwrap();
                edge(volume.omap_oid.get());
                edge(volume.extentref_tree_oid.get());
            }
            TYPE_OMAP => {
                let map =
                    parse::<OmapPhys>(&object.bytes, "test object map", object.block).unwrap();
                edge(map.tree_oid.get());
            }
            kind => panic!("unexpected object type {kind:#x}"),
        }
        seen.insert(object.block);
    }
}

struct Readback {
    container_map: Omap,
    volume_map: Arc<Omap>,
    volume: AlignedBuf,
    catalog: BTree,
}

/// Opens the proposed object graph after placing its ordinary blocks. The reader of
/// the committed checkpoint still uses the old roots and has separate caches.
fn read_ordinary(
    disk: &Arc<MemDevice>,
    container: &Container,
    volume: &Volume,
    prepared: &Prepared,
) -> Readback {
    let size = container.block_size();
    let blocks = Blocks::new(disk.clone(), size);
    for object in &prepared.objects {
        disk.write_at(object.block * u64::from(size), &object.bytes)
            .unwrap();
    }
    let nx = parse::<NxSuperblock>(&prepared.container_superblock, "test candidate", 0).unwrap();
    assert_eq!(nx.header.xid.get(), prepared.xid);
    assert_eq!(nx.next_xid.get(), prepared.xid + 1);
    assert_eq!(nx.next_oid.get(), prepared.allocation.next_oid);
    assert_eq!(nx.header.checksum.get(), 0);
    let cache = node_cache(1 << 20);
    let container_map = Omap::open(blocks.clone(), nx.omap_oid.get(), cache.clone(), 100).unwrap();
    let moved = container_map
        .lookup(volume.superblock().header.oid.get(), prepared.xid)
        .unwrap()
        .unwrap();
    assert_eq!(moved.paddr, staged_volume(prepared).block);
    let volume_bytes = blocks
        .read_object(moved.paddr, "test candidate volume")
        .unwrap();
    let new_volume =
        parse::<ApfsSuperblock>(&volume_bytes, "test candidate volume", moved.paddr).unwrap();
    let volume_map = Arc::new(
        Omap::open(
            blocks.clone(),
            new_volume.omap_oid.get(),
            cache.clone(),
            1024,
        )
        .unwrap(),
    );
    let xid = prepared.xid;
    let resolve = volume_map.clone();
    let catalog = BTree::open(
        blocks,
        cache,
        new_volume.root_tree_oid.get(),
        compare_keys(volume.name_rule()),
        move |id| {
            resolve
                .lookup(id, xid)?
                .map(|entry| entry.paddr)
                .ok_or(russet_core::Error::NotFound)
        },
    )
    .unwrap();
    Readback {
        container_map,
        volume_map,
        volume: volume_bytes,
        catalog,
    }
}

#[test]
fn replacing_one_leaf_places_just_the_leaf_and_its_mapping_chain() {
    let (disk, container, volume) = fixture();
    let before = disk.to_vec();
    let mut tx = Txn::begin(&container).unwrap();
    assert!(tx.is_empty());
    assert_eq!(tx.xid(), container.superblock().next_xid.get());
    let inode = stage_inode_change(&mut tx, &volume);
    let key = key_header(inode.0, TYPE_INODE);
    assert_eq!(tx.catalog().changed_nodes().count(), 1);
    let old_leaf = volume.catalog().seek(&key).unwrap().addr();
    let leaf_bytes = container
        .blocks()
        .read_object(old_leaf, "test catalog leaf")
        .unwrap();
    let leaf = Node::decode(old_leaf, leaf_bytes, None).unwrap();
    let leaf_oid = leaf.header().unwrap().oid.get();
    let old_volume = volume.superblock();
    let volume_oid = old_volume.header.oid.get();
    let volume_block = container
        .omap()
        .lookup(volume_oid, container.xid())
        .unwrap()
        .unwrap()
        .paddr;
    let mut expected = vec![old_leaf, volume_block];
    expected.extend(map_path(&container, old_volume.omap_oid.get(), leaf_oid));
    expected.extend(map_path(
        &container,
        container.superblock().omap_oid.get(),
        volume_oid,
    ));
    assert_eq!(expected.len(), 7);

    let prepared = tx.prepare(NOW, &MountSession::default()).unwrap();
    assert_eq!(prepared.objects.len(), 7);
    let old_addresses: BTreeSet<_> = prepared.retired_extents.iter().map(|e| e.start).collect();
    assert_eq!(old_addresses, expected.into_iter().collect());
    assert!(
        prepared
            .objects
            .windows(2)
            .all(|w| w[0].block + 1 == w[1].block)
    );
    verify_placement(&prepared, &container);
    assert!(disk.to_vec() == before);

    let candidate = read_ordinary(&disk, &container, &volume, &prepared);
    assert!(
        candidate
            .container_map
            .lookup(volume_oid, container.xid())
            .unwrap()
            .is_none()
    );
    assert!(
        candidate
            .volume_map
            .lookup(leaf_oid, container.xid())
            .unwrap()
            .is_none()
    );
    let leaf = candidate
        .volume_map
        .lookup(leaf_oid, prepared.xid)
        .unwrap()
        .unwrap();
    assert_eq!(leaf.paddr, prepared.objects[0].block);
    let record = candidate.catalog.get(&key).unwrap().unwrap();
    assert_eq!(
        parse::<InodeVal>(&record, "test placed inode", leaf.paddr)
            .unwrap()
            .mod_time
            .get(),
        NOW
    );

    let reopened = Arc::new(Container::open(disk).unwrap());
    assert_eq!(reopened.xid(), container.xid());
    let committed_volume = Volume::open(
        reopened.clone(),
        &reopened.volumes().unwrap()[0],
        None,
        None,
    )
    .unwrap();
    assert_ne!(committed_volume.inode(inode).unwrap().mtime_ns, NOW as i64);
}

#[test]
fn stamping_the_volume_changes_only_the_commit_fields_and_xid_copies() {
    let (_, container, volume) = fixture();
    let mut tx = Txn::begin(&container).unwrap();
    let previous = container
        .blocks()
        .read_object(tx.volume_block, "test original volume")
        .unwrap();
    stage_inode_change(&mut tx, &volume);
    let mut session = MountSession::default();
    let prepared = tx.prepare(NOW, &session).unwrap();
    let written = staged_volume(&prepared);
    let actual =
        parse::<ApfsSuperblock>(&written.bytes, "test candidate volume", written.block).unwrap();
    let mut expected = previous.to_vec();
    let (superblock, _) = ApfsSuperblock::mut_from_prefix(&mut expected).unwrap();
    superblock.header.xid = prepared.xid.into();
    superblock.omap_oid = actual.omap_oid;
    superblock.last_mod_time = NOW.into();
    superblock.modified_by.copy_within(0..7, 1);
    let mut id = [0u8; 32];
    let name = format!("russet ({})", env!("CARGO_PKG_VERSION"));
    id[..name.len()].copy_from_slice(name.as_bytes());
    superblock.modified_by[0] = ModifiedBy {
        id,
        timestamp: NOW.into(),
        last_xid: prepared.xid.into(),
    };
    for offset in VOLUME_XID_OFFSETS {
        expected[offset..offset + 8].copy_from_slice(&prepared.xid.to_le_bytes());
    }
    let sum = checksum::fletcher64(&expected[8..]);
    expected[..8].copy_from_slice(&sum.to_le_bytes());
    assert_eq!(expected, &*written.bytes);
    assert!(!session.stamped);

    // Reuse the first commit's record for a second preparation on the same mount.
    // The session advances at durability, independently of either transaction object.
    session.mark_durable();
    let mut second = Txn::begin(&container).unwrap();
    second.volume_superblock.copy_from_slice(&written.bytes);
    stage_inode_change(&mut second, &volume);
    let again = second.prepare(NOW + 1, &session).unwrap();
    let v = parse::<ApfsSuperblock>(&staged_volume(&again).bytes, "test second volume", 0).unwrap();
    assert_eq!(v.modified_by.as_bytes(), actual.modified_by.as_bytes());
    assert_eq!(v.last_mod_time.get(), NOW + 1);
}

#[test]
fn abandoning_a_transaction_leaves_the_device_byte_identical() {
    let (disk, container, volume) = fixture();
    let before = disk.to_vec();
    let empty = Txn::begin(&container).unwrap();
    assert!(matches!(
        empty.prepare(NOW, &MountSession::default()),
        Err(Error::Empty)
    ));
    let mut tx = Txn::begin(&container).unwrap();
    stage_inode_change(&mut tx, &volume);
    assert_eq!(tx.reserve_data(2, None).unwrap().blocks, 2);
    tx.abandon();
    assert!(disk.to_vec() == before);
}

/// The acceptance experiment's one-file workload, expressed as raw staged records.
fn stage_empty_file(tx: &mut Txn, parent: u64, name: &[u8]) -> (u64, Vec<u8>) {
    let id = tx.volume_counters().next_obj_id;
    let inode = InodeVal {
        parent_id: parent.into(),
        private_id: id.into(),
        create_time: NOW.into(),
        mod_time: NOW.into(),
        change_time: NOW.into(),
        access_time: NOW.into(),
        internal_flags: INODE_NO_RSRC_FORK.into(),
        nchildren_or_nlink: 1.into(),
        default_protection_class: 0.into(),
        write_generation_counter: 1.into(),
        bsd_flags: 0.into(),
        owner: 99.into(),
        group: 99.into(),
        mode: 0o100644.into(),
        pad1: 0.into(),
        uncompressed_size: 0.into(),
    };
    let mut value = inode.as_bytes().to_vec();
    let length = name.len() + 1;
    let padding = length.next_multiple_of(8);
    value.extend_from_slice(&1u16.to_le_bytes());
    value.extend_from_slice(&(padding as u16).to_le_bytes());
    value.extend_from_slice(&[INO_EXT_TYPE_NAME, 0x02]);
    value.extend_from_slice(&(length as u16).to_le_bytes());
    value.extend_from_slice(name);
    value.resize(value.len() + padding - name.len(), 0);
    tx.catalog_mut()
        .insert(&key_header(id, TYPE_INODE), Some(value))
        .unwrap();

    let name_hash = hash(&tx.name_rule().canonical(name).unwrap());
    let mut key = key_header(parent, TYPE_DIR_REC).to_vec();
    key.extend_from_slice(&((name_hash << 10) | length as u32).to_le_bytes());
    key.extend_from_slice(name);
    key.push(0);
    let entry = DrecVal {
        file_id: id.into(),
        date_added: NOW.into(),
        flags: DT_REG.into(),
    };
    tx.catalog_mut()
        .insert(&key, Some(entry.as_bytes().to_vec()))
        .unwrap();

    let parent_key = key_header(parent, TYPE_INODE);
    let mut at = tx
        .catalog()
        .get(&parent_key)
        .unwrap()
        .unwrap()
        .value
        .unwrap();
    let (parent, _) = InodeVal::mut_from_prefix(&mut at).unwrap();
    parent.nchildren_or_nlink = (parent.nchildren_or_nlink.get() + 1).into();
    parent.write_generation_counter = (parent.write_generation_counter.get() + 1).into();
    parent.mod_time = NOW.into();
    parent.change_time = NOW.into();
    tx.catalog_mut().replace(&parent_key, Some(at)).unwrap();
    let counters = tx.volume_counters_mut();
    counters.next_obj_id += 1;
    counters.files += 1;
    (id, key)
}

#[test]
fn one_file_create_places_split_catalog_nodes_and_their_new_mappings() {
    let (disk, container, volume) = fixture();
    let next_oid = container.superblock().next_oid.get();
    let mut tx = Txn::begin(&container).unwrap();
    let (id, key) = stage_empty_file(&mut tx, volume.root().0, b"russet-accept");
    let new_nodes = tx
        .catalog()
        .changed_nodes()
        .filter(|n| matches!(n.id(), NodeId::New(_)))
        .count();
    assert!(
        new_nodes > 0,
        "the acceptance case should split a catalog node"
    );
    let prepared = tx.prepare(NOW, &MountSession::default()).unwrap();
    verify_placement(&prepared, &container);
    let candidate = read_ordinary(&disk, &container, &volume, &prepared);
    let sb = parse::<ApfsSuperblock>(&candidate.volume, "test placed volume", 0).unwrap();
    let old = volume.superblock();
    assert_eq!(sb.num_files.get(), old.num_files.get() + 1);
    assert_eq!(sb.next_obj_id.get(), id + 1);
    assert_eq!(sb.root_tree_oid, old.root_tree_oid);
    let drec = candidate.catalog.get(&key).unwrap().unwrap();
    assert_eq!(
        parse::<DrecVal>(&drec, "test placed entry", 0)
            .unwrap()
            .file_id
            .get(),
        id
    );
    let inode = candidate
        .catalog
        .get(&key_header(id, TYPE_INODE))
        .unwrap()
        .unwrap();
    assert_eq!(
        parse::<InodeVal>(&inode, "test placed inode", 0)
            .unwrap()
            .create_time
            .get(),
        NOW
    );
    let mut fresh = 0;
    let mut ids = BTreeSet::new();
    candidate
        .volume_map
        .records(|oid, xid, entry| {
            assert!(ids.insert(oid), "multiple live versions for {oid}");
            if oid >= next_oid {
                assert!(oid < prepared.allocation.next_oid);
                assert_eq!(xid, prepared.xid);
                let node = prepared
                    .objects
                    .iter()
                    .find(|o| o.block == entry.paddr)
                    .unwrap();
                assert_eq!(header(node).oid.get(), oid);
                fresh += 1;
            }
            true
        })
        .unwrap();
    assert_eq!(fresh, new_nodes);
}

#[test]
fn relocating_an_extent_reference_tree_only_changes_its_physical_path() {
    let (disk, container, volume) = fixture();
    let old = volume.superblock();
    let mut tx = Txn::begin(&container).unwrap();
    let record = tx.extentref().records().unwrap().remove(0);
    tx.extentref_mut()
        .replace(&record.key, record.value.clone())
        .unwrap();
    let prepared = tx.prepare(NOW, &MountSession::default()).unwrap();
    verify_placement(&prepared, &container);
    let candidate = read_ordinary(&disk, &container, &volume, &prepared);
    let sb = parse::<ApfsSuperblock>(&candidate.volume, "test placed volume", 0).unwrap();
    assert_ne!(sb.extentref_tree_oid, old.extentref_tree_oid);
    assert_eq!(sb.omap_oid, old.omap_oid);
    assert_eq!(sb.alloc_count, old.alloc_count);
    let blocks = Blocks::new(disk, container.block_size());
    let extents = BTree::open(
        blocks,
        node_cache(1 << 20),
        sb.extentref_tree_oid.get(),
        compare_keys(NameRule::Exact),
        Ok,
    )
    .unwrap();
    assert_eq!(extents.get(&record.key).unwrap(), record.value);
}
