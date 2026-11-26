//! Build the pre-publication device state from Prepared, without a commit writer.
//! The overlay keeps the source image read-only, including the benchmark image.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::unwrap_used
)]

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use flate2::read::GzDecoder;
use russet_core::catalog::key_header;
use russet_core::check::{self, Candidate, Created, Expectation, Invariant, Report, WrittenRange};
use russet_core::device::AlignedBuf;
use russet_core::names::hash;
use russet_core::ondisk::btree::BtreeInfo;
use russet_core::ondisk::catalog::{
    DT_REG, DrecVal, Dstream, FileExtentVal, INO_EXT_TYPE_DSTREAM, INO_EXT_TYPE_NAME,
    INODE_NO_RSRC_FORK, InodeVal, TYPE_DIR_REC, TYPE_FILE_EXTENT, TYPE_INODE,
};
use russet_core::ondisk::object::{OBJ_PHYSICAL, TYPE_CHECKPOINT_MAP, TYPE_FS, TYPE_OMAP};
use russet_core::ondisk::{
    ApfsSuperblock, CheckpointMap, CheckpointMapping, NxSuperblock, ObjHeader,
};
use russet_core::{
    BlockDevice, Container, FileDevice, FileKind, Inode, InodeId, MemDevice, Volume,
};
use russet_write::txn::{MountSession, Prepared, Txn};
use zerocopy::{FromBytes, IntoBytes};

const BS: usize = 4096;
const NOW: u64 = 1_800_000_000_000_000_000;
const NAME: &[u8] = b"russet-delta";

struct Overlay {
    underlying: Arc<dyn BlockDevice>,
    blocks: Mutex<BTreeMap<u64, Vec<u8>>>,
    reads: AtomicU64,
}

impl Overlay {
    fn new(underlying: Arc<dyn BlockDevice>) -> Self {
        Self {
            underlying,
            blocks: Mutex::default(),
            reads: AtomicU64::new(0),
        }
    }

    fn put(&self, block: u64, bytes: &[u8]) {
        let mut overlay = self.blocks.lock().unwrap();
        let (blocks, rest) = bytes.as_chunks::<BS>();
        assert!(rest.is_empty());
        for (i, bytes) in blocks.iter().enumerate() {
            overlay.insert(block + i as u64, bytes.to_vec());
        }
    }

    fn change(&self, block: u64, edit: impl FnOnce(&mut [u8]), checksummed: bool) {
        let mut bytes = AlignedBuf::zeroed(BS);
        self.read_at(block * BS as u64, &mut bytes).unwrap();
        edit(&mut bytes);
        if checksummed {
            stamp(&mut bytes);
        }
        self.put(block, &bytes);
    }
}

impl BlockDevice for Overlay {
    fn len(&self) -> u64 {
        self.underlying.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.reads
            .fetch_add((buf.len() / BS) as u64, Ordering::Relaxed);
        self.underlying.read_at(offset, buf)?;
        let blocks = self.blocks.lock().unwrap();
        let (out, rest) = buf.as_chunks_mut::<BS>();
        assert!(rest.is_empty());
        for (i, out) in out.iter_mut().enumerate() {
            if let Some(data) = blocks.get(&(offset / BS as u64 + i as u64)) {
                out.copy_from_slice(data);
            }
        }
        Ok(())
    }
}

fn stamp(bytes: &mut [u8]) {
    let sum = russet_core::checksum::fletcher64(&bytes[8..]);
    bytes[..8].copy_from_slice(&sum.to_le_bytes());
}

fn fixture() -> Arc<dyn BlockDevice> {
    let mut image = Vec::new();
    let bytes = include_bytes!("../../../fixtures/out/plain-ci.img.gz");
    GzDecoder::new(bytes.as_slice())
        .read_to_end(&mut image)
        .unwrap();
    Arc::new(MemDevice::new(image))
}

struct Staged {
    disk: Arc<Overlay>,
    committed: Arc<Container>,
    nx: AlignedBuf,
    written: Vec<(u64, u64)>,
    created: Created,
    ranges: Vec<WrittenRange>,
    objects: Vec<(u64, ObjHeader)>,
    drec_key: Vec<u8>,
    data: Option<u64>,
}

impl Staged {
    fn run(&self) -> Report {
        self.run_with(&self.written)
    }

    fn run_with(&self, written_blocks: &[(u64, u64)]) -> Report {
        let candidate = match Candidate::open(&self.nx, &self.committed) {
            Ok(candidate) => candidate,
            Err(report) => return report,
        };
        check::delta(
            &candidate,
            &self.committed,
            &Expectation {
                written_blocks,
                created: std::slice::from_ref(&self.created),
                written_ranges: &self.ranges,
                keys: &[],
            },
        )
    }

    fn block(&self, test: impl Fn(&ObjHeader, u64) -> bool) -> u64 {
        self.objects
            .iter()
            .find(|(addr, header)| test(header, *addr))
            .unwrap()
            .0
    }
}

fn prepare(base: Arc<dyn BlockDevice>, with_data: bool) -> Staged {
    let disk = Arc::new(Overlay::new(base));
    let committed = Arc::new(Container::open(disk.clone()).unwrap());
    let volume = open_volume(committed.clone());
    let mut tx = Txn::begin(&committed).unwrap();
    let parent = volume.root();
    let id = tx.volume_counters().next_obj_id;
    let size = if with_data { BS as u64 } else { 0 };
    let raw = InodeVal {
        parent_id: parent.0.into(),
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
    let mut inode = raw.as_bytes().to_vec();
    let mut name = NAME.to_vec();
    name.push(0);
    let stream = Dstream {
        size: size.into(),
        alloced_size: size.into(),
        default_crypto_id: 0.into(),
        total_bytes_written: size.into(),
        total_bytes_read: 0.into(),
    };
    let mut fields = vec![(INO_EXT_TYPE_NAME, 0x02, name.as_slice())];
    if with_data {
        fields.push((INO_EXT_TYPE_DSTREAM, 0x20, stream.as_bytes()));
    }
    inode.extend_from_slice(&(fields.len() as u16).to_le_bytes());
    let used: usize = fields
        .iter()
        .map(|(_, _, v)| v.len().next_multiple_of(8))
        .sum();
    inode.extend_from_slice(&(used as u16).to_le_bytes());
    for &(kind, flags, value) in &fields {
        inode.extend_from_slice(&[kind, flags]);
        inode.extend_from_slice(&(value.len() as u16).to_le_bytes());
    }
    for (_, _, value) in fields {
        inode.extend_from_slice(value);
        inode.resize(
            inode.len() + value.len().next_multiple_of(8) - value.len(),
            0,
        );
    }
    tx.catalog_mut()
        .insert(&key_header(id, TYPE_INODE), Some(inode))
        .unwrap();
    let mut drec_key = key_header(parent.0, TYPE_DIR_REC).to_vec();
    let hash = hash(&tx.name_rule().canonical(NAME).unwrap());
    drec_key.extend_from_slice(&((hash << 10) | name.len() as u32).to_le_bytes());
    drec_key.extend_from_slice(&name);
    let entry = DrecVal {
        file_id: id.into(),
        date_added: NOW.into(),
        flags: DT_REG.into(),
    };
    tx.catalog_mut()
        .insert(&drec_key, Some(entry.as_bytes().to_vec()))
        .unwrap();
    let key = key_header(parent.0, TYPE_INODE);
    let mut value = tx.catalog().get(&key).unwrap().unwrap().value.unwrap();
    let (raw, _) = InodeVal::mut_from_prefix(&mut value).unwrap();
    raw.nchildren_or_nlink = (raw.nchildren_or_nlink.get() + 1).into();
    raw.mod_time = NOW.into();
    raw.change_time = NOW.into();
    tx.catalog_mut().replace(&key, Some(value)).unwrap();
    tx.volume_counters_mut().files += 1;
    tx.volume_counters_mut().next_obj_id += 1;
    let data = with_data.then(|| {
        let b = tx.reserve_data(1, None).unwrap().start;
        let extent = FileExtentVal {
            len_and_flags: size.into(),
            phys_block_num: b.into(),
            crypto_id: 0.into(),
        };
        let mut key = key_header(id, TYPE_FILE_EXTENT).to_vec();
        key.extend_from_slice(&0u64.to_le_bytes());
        tx.catalog_mut()
            .insert(&key, Some(extent.as_bytes().to_vec()))
            .unwrap();
        tx.catalog_mut()
            .insert(&key_header(id, 6), Some(1u32.to_le_bytes().to_vec()))
            .unwrap();
        let mut phys = (1u64 << 60 | 1).to_le_bytes().to_vec();
        phys.extend_from_slice(&id.to_le_bytes());
        phys.extend_from_slice(&1u32.to_le_bytes());
        tx.extentref_mut()
            .insert(&key_header(b, 2), Some(phys))
            .unwrap();
        b
    });
    let prepared = tx.prepare(NOW, &MountSession::default()).unwrap();
    let objects = prepared
        .objects
        .iter()
        .map(|o| (o.block, ObjHeader::read_from_prefix(&o.bytes).unwrap().0))
        .collect();
    let (nx, written) = place(&disk, &committed, prepared, data);
    let created = expected_create(parent, id, size);
    let mut ranges = Vec::new();
    if with_data {
        let hash = b"725bcd6c66d02acf6ebeab9c92410e010ea22e336876256aaf05a211f4ce1902";
        let sha256 = std::array::from_fn(|i| {
            u8::from_str_radix(std::str::from_utf8(&hash[i * 2..i * 2 + 2]).unwrap(), 16).unwrap()
        });
        ranges.push(WrittenRange {
            inode: InodeId(id),
            offset: 0,
            len: size,
            sha256,
        });
    }
    Staged {
        disk,
        committed,
        nx,
        written,
        created,
        ranges,
        objects,
        drec_key,
        data,
    }
}

fn expected_create(parent: InodeId, id: u64, size: u64) -> Created {
    Created {
        parent,
        name: NAME.to_vec(),
        inode: Inode {
            id: InodeId(id),
            parent,
            kind: FileKind::File,
            mode: 0o100644,
            uid: 99,
            gid: 99,
            nlink: 1,
            size,
            allocated: size,
            atime_ns: NOW as i64,
            mtime_ns: NOW as i64,
            ctime_ns: NOW as i64,
            crtime_ns: NOW as i64,
            bsd_flags: 0,
            rdev: None,
            document_id: None,
            sparse_bytes: 0,
            private_id: id,
            name: Some(NAME.to_vec()),
            compression: None,
        },
        symlink: None,
    }
}

fn place(
    disk: &Overlay,
    committed: &Container,
    mut prepared: Prepared,
    data: Option<u64>,
) -> (AlignedBuf, Vec<(u64, u64)>) {
    let mut written = Vec::new();
    let mut place = |block, bytes: &[u8]| {
        disk.put(block, bytes);
        written.push((block, (bytes.len() / BS) as u64));
    };
    if let Some(data) = data {
        place(data, &[0x42; BS]);
    }
    for object in &prepared.objects {
        place(object.block, &object.bytes);
    }
    for object in &prepared.allocation.pool_writes {
        place(object.block, &object.bytes);
    }
    let old_ids: Vec<_> = committed
        .checkpoint_mappings()
        .iter()
        .filter(|m| {
            m.subtype.get() != 9 && m.oid.get() != committed.superblock().spaceman_oid.get()
        })
        .collect();
    let objects: Vec<_> = prepared
        .allocation
        .ephemeral
        .iter()
        .map(|e| (e.oid, e.type_and_flags, e.subtype, e.bytes.to_vec()))
        .chain(old_ids.into_iter().map(|m| {
            let mut bytes = committed
                .blocks()
                .read_object(m.paddr.get(), "old ephemeral")
                .unwrap();
            ObjHeader::mut_from_prefix(&mut bytes).unwrap().0.xid = prepared.xid.into();
            stamp(&mut bytes);
            (
                m.oid.get(),
                m.type_and_flags.get(),
                m.subtype.get(),
                bytes.to_vec(),
            )
        }))
        .collect();
    let (nx, _) = NxSuperblock::mut_from_prefix(&mut prepared.container_superblock).unwrap();
    let mut data_slot = nx.xp_data_next.get();
    nx.xp_data_index = data_slot.into();
    let blocks: u32 = objects
        .iter()
        .map(|(_, _, _, bytes)| (bytes.len() / BS) as u32)
        .sum();
    nx.xp_data_len = blocks.into();
    for (_, _, _, bytes) in &objects {
        let block = nx.xp_data_base.get() + u64::from(data_slot);
        place(block, bytes);
        data_slot = (data_slot + (bytes.len() / BS) as u32) % nx.xp_data_blocks.get();
    }
    nx.xp_data_next = data_slot.into();
    let map_slot = nx.xp_desc_next.get();
    nx.xp_desc_index = map_slot.into();
    nx.xp_desc_len = 2.into();
    nx.xp_desc_next = ((map_slot + 2) % nx.xp_desc_blocks.get()).into();
    let map_at = nx.xp_desc_base.get() + u64::from(map_slot);
    let header = CheckpointMap {
        header: ObjHeader {
            checksum: 0.into(),
            oid: map_at.into(),
            xid: prepared.xid.into(),
            type_and_flags: (OBJ_PHYSICAL | TYPE_CHECKPOINT_MAP).into(),
            subtype: 0.into(),
        },
        count: (objects.len() as u32).into(),
        flags: 1.into(),
    };
    let mut map = header.as_bytes().to_vec();
    data_slot = nx.xp_data_index.get();
    for (oid, kind, subtype, bytes) in &objects {
        let addr = nx.xp_data_base.get() + u64::from(data_slot);
        map.extend_from_slice(
            CheckpointMapping {
                type_and_flags: (*kind).into(),
                subtype: (*subtype).into(),
                size: (bytes.len() as u32).into(),
                pad: 0.into(),
                fs_oid: 0.into(),
                oid: (*oid).into(),
                paddr: addr.into(),
            }
            .as_bytes(),
        );
        data_slot = (data_slot + (bytes.len() / BS) as u32) % nx.xp_data_blocks.get();
    }
    map.resize(BS, 0);
    stamp(&mut map);
    place(map_at, &map);
    (prepared.container_superblock, written)
}

fn open_volume(container: Arc<Container>) -> Volume {
    let info = &container.volumes().unwrap()[0];
    Volume::open(container, info, None, None).unwrap()
}

#[test]
fn prepared_create_and_data_verify_before_publication() {
    for with_data in [false, true] {
        let staged = prepare(fixture(), with_data);
        let report = staged.run();
        assert!(report.is_clean(), "{:#?}", report.findings);
        let old = open_volume(Arc::new(Container::open(staged.disk).unwrap()));
        assert!(old.lookup(old.root(), NAME).unwrap().is_none());
    }
}

#[test]
fn faults_stop_publication_and_keep_the_old_checkpoint_readable() {
    let mut staged = prepare(fixture(), true);
    let clean = staged.run();
    assert!(clean.is_clean(), "{:#?}", clean.findings);
    let rejects = |report: Report, invariant, message: &str| {
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.invariant == invariant && f.message.contains(message)),
            "expected {invariant:?} {message:?}, got {:#?}",
            report.findings,
        );
    };
    let read = |at| {
        let mut bytes = AlignedBuf::zeroed(BS);
        staged.disk.read_at(at * BS as u64, &mut bytes).unwrap();
        bytes
    };
    let fault = |block, keep_checksum, edit: fn(&mut [u8])| {
        let original = read(block);
        staged.disk.change(block, edit, keep_checksum);
        let report = staged.run();
        staged.disk.put(block, &original);
        report
    };
    // The writer attempted to write an allocated block, even though its bytes are still
    // identical. Reports must use the actual write addresses as well as the candidate graph.
    let mut written = staged.written.clone();
    let before = staged.committed.superblock();
    written.push((before.omap_oid.get(), 1));
    rejects(
        staged.run_with(&written),
        Invariant::Allocation,
        "ordinary writes",
    );

    let superblock = staged.block(|h, _| h.kind() == TYPE_FS);
    rejects(
        fault(superblock, true, |b| {
            let sb = ApfsSuperblock::mut_from_prefix(b).unwrap().0;
            sb.alloc_count = (sb.alloc_count.get() + 1).into();
        }),
        Invariant::Counts,
        "volume allocation count",
    );

    let leaf = staged.block(|h, at| {
        h.subtype.get() == 0x0e
            && read(at)
                .windows(staged.drec_key.len())
                .any(|w| w == staged.drec_key)
    });
    let leaf_oid = ObjHeader::read_from_prefix(&read(leaf))
        .unwrap()
        .0
        .oid
        .get();
    let xid = NxSuperblock::read_from_prefix(&staged.nx)
        .unwrap()
        .0
        .header
        .xid
        .get();
    let mapping_key = [leaf_oid.to_le_bytes(), xid.to_le_bytes()].concat();
    let map = staged.block(|h, at| {
        h.subtype.get() == TYPE_OMAP && read(at).windows(16).any(|k| k == mapping_key)
    });
    let original = read(map);
    staged.disk.change(
        map,
        |bytes| {
            let key = bytes.windows(16).position(|w| w == mapping_key).unwrap();
            bytes[key..key + 8].copy_from_slice(&0u64.to_le_bytes());
        },
        true,
    );
    let missing = staged.run();
    assert!(!missing.is_clean(), "missing mapping passed");
    assert!(
        missing.flags(Invariant::Mappings)
            || missing
                .findings
                .iter()
                .any(|f| f.message.contains("catalog node mapping")),
        "{:#?}",
        missing.findings
    );
    staged.disk.put(map, &original);

    rejects(
        fault(leaf, true, |bytes| {
            // Swap the first two variable-width TOC entries, preserving the records.
            let (left, right) = bytes[56..72].split_at_mut(8);
            left.swap_with_slice(right);
        }),
        Invariant::Trees,
        "out of order",
    );

    let original = read(leaf);
    staged.disk.change(
        leaf,
        |bytes| {
            let key = bytes
                .windows(staged.drec_key.len())
                .position(|w| w == staged.drec_key)
                .unwrap();
            bytes[key + 9] ^= 4;
        },
        true,
    );
    rejects(staged.run(), Invariant::Names, "name hash");
    staged.disk.put(leaf, &original);

    rejects(
        fault(staged.data.unwrap(), false, |bytes| bytes[133] ^= 1),
        Invariant::Streams,
        "staged data",
    );

    let expected = [
        (1u64 << 60 | 1).to_le_bytes().as_slice(),
        staged.created.inode.id.0.to_le_bytes().as_slice(),
        1u32.to_le_bytes().as_slice(),
    ]
    .concat();
    let extent_leaf = staged.block(|header, at| {
        header.subtype.get() == 0x0f && read(at).windows(expected.len()).any(|w| w == expected)
    });
    let original = read(extent_leaf);
    staged.disk.change(
        extent_leaf,
        |bytes| {
            let value = bytes
                .windows(expected.len())
                .position(|w| w == expected)
                .unwrap();
            bytes[value + 16..value + 20].copy_from_slice(&2u32.to_le_bytes());
        },
        true,
    );
    rejects(
        staged.run(),
        Invariant::Allocation,
        "file extent references",
    );
    staged.disk.put(extent_leaf, &original);

    let (old_spaceman, _) = staged.committed.space_manager_object().unwrap();
    rejects(
        fault(old_spaceman, false, |bytes| bytes[2048] ^= 1),
        Invariant::Objects,
        "committed checkpoint",
    );
    rejects(
        fault(leaf, true, |bytes| {
            let hdr = ObjHeader::mut_from_prefix(bytes).unwrap().0;
            hdr.xid = (hdr.xid.get() - 1).into();
        }),
        Invariant::Objects,
        "rewritten node must carry xid",
    );
    let root = staged.block(|h, _| h.subtype.get() == 0x0e && h.kind() == 2);
    rejects(
        fault(root, true, |bytes| {
            let info = BtreeInfo::mut_from_prefix(&mut bytes[BS - size_of::<BtreeInfo>()..])
                .unwrap()
                .0;
            info.node_count = (info.node_count.get() + 1).into();
        }),
        Invariant::Trees,
        "tree info counts",
    );

    let (desc, len, next) = (
        before.xp_desc_index,
        before.xp_desc_len,
        before.xp_desc_next,
    );
    let nx = NxSuperblock::mut_from_prefix(&mut staged.nx).unwrap().0;
    let (candidate_desc, candidate_len, candidate_next) =
        (nx.xp_desc_index, nx.xp_desc_len, nx.xp_desc_next);
    nx.xp_desc_index = desc;
    nx.xp_desc_len = len;
    nx.xp_desc_next = next;
    rejects(staged.run(), Invariant::Objects, "ring slots overlap");
    let nx = NxSuperblock::mut_from_prefix(&mut staged.nx).unwrap().0;
    nx.xp_desc_index = candidate_desc;
    nx.xp_desc_len = candidate_len;
    nx.xp_desc_next = candidate_next;

    let report = staged.run();
    assert!(report.is_clean(), "{:#?}", report.findings);
    // Keep the failed candidate on disk when reopening the committed state.
    staged
        .disk
        .change(staged.data.unwrap(), |bytes| bytes[133] ^= 1, false);
    rejects(staged.run(), Invariant::Streams, "staged data");
    let old = Arc::new(Container::open(staged.disk).unwrap());
    assert_eq!(old.xid(), staged.committed.xid());
    assert!(check::full(&old, &[]).is_clean());
    let old = open_volume(old);
    assert!(old.lookup(old.root(), NAME).unwrap().is_none());
}

#[test]
#[ignore = "requires the read-only 500,000-entry benchmark image on spider"]
fn one_create_reads_fewer_than_300_blocks_on_the_benchmark_image() {
    let base = FileDevice::open("/srv/russet/bench/bench-plain.img").unwrap();
    let base = russet_core::gpt::container_device(Arc::new(base)).unwrap();
    let disk = Arc::new(Overlay::new(base));
    let committed = Arc::new(Container::open(disk.clone()).unwrap());
    let parent = open_volume(committed.clone()).root();
    assert_eq!(committed.xid(), 191);

    // The existing benchmark image has two CIBs, one more than the production
    // allocator supports. Replay a create recorded on this image by Prepared with
    // a test-only allocator that loaded both CIBs and reserved in the first.
    let saved = include_bytes!("fixtures/delta-benchmark-create.bin.gz");
    let mut decoded = GzDecoder::new(saved.as_slice());
    let mut id = [0; 8];
    decoded.read_exact(&mut id).unwrap();
    let created = expected_create(parent, u64::from_le_bytes(id), 0);
    let mut nx = AlignedBuf::zeroed(BS);
    decoded.read_exact(&mut nx).unwrap();
    let mut writes = Vec::new();
    decoded.read_to_end(&mut writes).unwrap();
    let (records, remainder) = writes.as_chunks::<{ 8 + BS }>();
    assert!(remainder.is_empty());
    let written_blocks = records
        .iter()
        .map(|record| {
            let (at, bytes) = record.split_first_chunk::<8>().unwrap();
            let at = u64::from_le_bytes(*at);
            disk.put(at, bytes);
            (at, 1)
        })
        .collect::<Vec<_>>();

    disk.reads.store(0, Ordering::Relaxed);
    let candidate = Candidate::open(&nx, &committed).unwrap();
    let report = check::delta(
        &candidate,
        &committed,
        &Expectation {
            written_blocks: &written_blocks,
            created: &[created],
            written_ranges: &[],
            keys: &[],
        },
    );
    let reads = disk.reads.load(Ordering::Relaxed);
    println!("delta read {reads} blocks");
    assert!(report.is_clean(), "{:#?}", report.findings);
    assert!(reads < 300, "read {reads} blocks for one create");
}
