use std::io::Read;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::read::GzDecoder;
use russet_core::catalog::key_header;
use russet_core::names::hash;
use russet_core::ondisk::catalog::{
    DT_REG, DrecVal, INO_EXT_TYPE_NAME, INODE_NO_RSRC_FORK, InodeVal, TYPE_DIR_REC, TYPE_INODE,
};
use russet_core::{FileKind, Inode, InodeId, MemDevice, Volume};
use zerocopy::IntoBytes;

use crate::device::{Op, RecordingDevice};

use super::*;

// After plain-ci was created and before the clocks on the acceptance hosts.
const NOW: u64 = 1_795_500_000_000_000_000;
const NAME: &[u8] = b"russet-commit";
const BS: u64 = 4096;

pub(super) struct Temp(PathBuf);

impl Temp {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "russet-commit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub(super) fn image(&self) -> PathBuf {
        self.0.join("copy.img")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn fixture() -> Vec<u8> {
    let mut image = Vec::new();
    GzDecoder::new(&include_bytes!("../../../../fixtures/out/plain-ci.img.gz")[..])
        .read_to_end(&mut image)
        .unwrap();
    image
}

fn volume(container: Arc<Container>) -> Volume {
    let info = container.volumes().unwrap().remove(0);
    Volume::open(container, &info, None, None).unwrap()
}

fn prepare<D: WritableDevice + 'static>(session: &Session<D>, name: &[u8]) -> (Prepared, Created) {
    let parent = volume(session.committed().clone()).root();
    let mut tx = session.begin().unwrap();
    let id = tx.volume_counters().next_obj_id;
    let inode = InodeVal {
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
    let mut value = inode.as_bytes().to_vec();
    let n = name.len() + 1;
    let padded = n.next_multiple_of(8);
    value.extend_from_slice(&1u16.to_le_bytes());
    value.extend_from_slice(&(padded as u16).to_le_bytes());
    value.extend_from_slice(&[INO_EXT_TYPE_NAME, 2]);
    value.extend_from_slice(&(n as u16).to_le_bytes());
    value.extend_from_slice(name);
    value.resize(value.len() + padded - name.len(), 0);
    tx.catalog_mut()
        .insert(&key_header(id, TYPE_INODE), Some(value))
        .unwrap();
    let h = hash(&tx.name_rule().canonical(name).unwrap());
    let mut key = key_header(parent.0, TYPE_DIR_REC).to_vec();
    key.extend_from_slice(&((h << 10) | n as u32).to_le_bytes());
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
    let key = key_header(parent.0, TYPE_INODE);
    let mut value = tx.catalog().get(&key).unwrap().unwrap().value.unwrap();
    let (raw, _) = InodeVal::mut_from_prefix(&mut value).unwrap();
    raw.nchildren_or_nlink = (raw.nchildren_or_nlink.get() + 1).into();
    raw.mod_time = NOW.into();
    raw.change_time = NOW.into();
    raw.write_generation_counter = (raw.write_generation_counter.get() + 1).into();
    tx.catalog_mut().replace(&key, Some(value)).unwrap();
    tx.volume_counters_mut().files += 1;
    tx.volume_counters_mut().next_obj_id += 1;
    let inode = Inode {
        id: InodeId(id),
        parent,
        kind: FileKind::File,
        mode: 0o100644,
        uid: 99,
        gid: 99,
        nlink: 1,
        size: 0,
        allocated: 0,
        atime_ns: NOW as i64,
        mtime_ns: NOW as i64,
        ctime_ns: NOW as i64,
        crtime_ns: NOW as i64,
        bsd_flags: 0,
        rdev: None,
        document_id: None,
        sparse_bytes: 0,
        private_id: id,
        name: Some(name.to_vec()),
        compression: None,
    };
    let prepared = session.prepare(tx, NOW).unwrap();
    (
        prepared,
        Created {
            parent,
            name: name.to_vec(),
            inode,
            symlink: None,
        },
    )
}

fn reopen<D: BlockDevice + 'static>(device: Arc<D>) -> Arc<Container> {
    Arc::new(Container::open(device).unwrap())
}

#[test]
fn commit_and_unmount_flush_in_order() {
    let temp = Temp::new();
    let disk = Arc::new(RecordingDevice::new(MemDevice::new(fixture())));
    let mut session = Session::with_rollback(disk.clone(), rollback_path(&temp.image())).unwrap();
    assert!(disk.log().ops.is_empty());
    assert!(!rollback_path(&temp.image()).exists());
    let toc_len = |container: &Container| {
        use russet_core::btree::Node;
        use russet_core::ondisk::OmapPhys;

        let map = container
            .blocks()
            .read_object(container.superblock().omap_oid.get(), "omap")
            .unwrap();
        let root = OmapPhys::ref_from_prefix(&map).unwrap().0.tree_oid.get();
        let bytes = container.blocks().read_object(root, "omap root").unwrap();
        Node::decode(root, bytes, None).unwrap().toc_len()
    };
    let committed_toc_len = toc_len(session.committed());
    let (batch, created) = prepare(&session, NAME);
    let id = created.inode.id;
    let report = session.commit(batch, &[created], &[]).unwrap();
    assert!(!report.dry_run);
    let log = disk.log().ops;
    let split = log.iter().position(|op| matches!(op, Op::Flush)).unwrap();
    assert_eq!(split, report.pre_publication_writes.len());
    for (op, &(block, count)) in log[..split].iter().zip(&report.pre_publication_writes) {
        assert!(
            matches!(op, Op::Write { offset, data } if *offset == block * BS && data.len() as u64 == count * BS)
        );
    }
    assert!(
        matches!(&log[split..], [Op::Flush, Op::Write { offset, .. }, Op::Flush] if *offset == report.superblock * BS)
    );
    assert_eq!(session.committed().xid(), report.xid);
    assert_eq!(toc_len(session.committed()), committed_toc_len);
    let reopened = reopen(disk.clone());
    assert!(check::full(&reopened, &[]).is_clean());
    let view = volume(reopened);
    assert_eq!(view.lookup(view.root(), NAME).unwrap().unwrap().id, id);
    session.close_clean().unwrap();
    assert!(matches!(
        &disk.log().ops[log.len()..],
        [Op::Write { offset: 0, .. }, Op::Flush]
    ));
    let mut zero = AlignedBuf::zeroed(BS as usize);
    let mut published = AlignedBuf::zeroed(BS as usize);
    disk.read_at(0, &mut zero).unwrap();
    disk.read_at(report.superblock * BS, &mut published)
        .unwrap();
    assert_eq!(&*zero, &*published);
}

#[test]
fn dry_run_and_checker_failure() {
    let image = fixture();
    let temp = Temp::new();
    let path = temp.image();
    std::fs::write(&path, &image).unwrap();
    let mut dry = Session::dry_run(FileDevice::open(&path).unwrap()).unwrap();
    let xid = dry.committed().xid();
    let (batch, created) = prepare(&dry, NAME);
    let report = dry.commit(batch, &[created], &[]).unwrap();
    assert!(report.dry_run);
    assert!(report.xid > xid);
    assert!(volume(dry.committed().clone()).inode(InodeId(2)).is_ok());
    dry.close_clean().unwrap();
    assert!(std::fs::read(&path).unwrap() == image);
    assert!(!rollback_path(&path).exists());

    let temp = Temp::new();
    let disk = Arc::new(RecordingDevice::new(MemDevice::new(image)));
    let mut session = Session::with_rollback(disk.clone(), rollback_path(&temp.image())).unwrap();
    let (batch, mut created) = prepare(&session, NAME);
    created.inode.mode ^= 1;
    let err = session.commit(batch, &[created], &[]).unwrap_err();
    assert!(matches!(err, Error::Check(report) if report.flags(check::Invariant::Names)));
    assert!(session.is_read_only());
    assert!(matches!(session.close_clean(), Err(Error::ReadOnly)));
    assert_eq!(
        disk.log()
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Flush))
            .count(),
        1
    );
    let reopened = reopen(disk);
    assert_eq!(reopened.xid(), xid);
    assert!(check::full(&reopened, &[]).is_clean());
    let view = volume(reopened);
    assert!(view.lookup(view.root(), NAME).unwrap().is_none());
}

#[test]
fn rollback_restores_every_byte_and_refuses_a_newer_foreign_checkpoint() {
    let temp = Temp::new();
    let image = temp.image();
    let baseline = fixture();
    std::fs::write(&image, &baseline).unwrap();
    let mut session = Session::open_image(&image).unwrap();
    let initial_xid = session.committed().xid();
    for i in 0..2 {
        let name = format!("russet-commit-{i}");
        let (batch, created) = prepare(&session, name.as_bytes());
        session.commit(batch, &[created], &[]).unwrap();
    }
    session.close_clean().unwrap();
    drop(session);
    assert!(std::fs::read(&image).unwrap() != baseline);
    let device = Arc::new(FileDevice::open_rw(&image).unwrap());
    let current = reopen(device.clone());
    let mut wrong = current.blocks().read_object(0, "block zero").unwrap();
    let hdr = russet_core::ondisk::ObjHeader::mut_from_prefix(&mut wrong)
        .unwrap()
        .0;
    hdr.xid = (hdr.xid.get() + 1).into();
    stamp(&mut wrong).unwrap();
    device.write_at(0, &wrong).unwrap();
    device.flush().unwrap();
    drop(current);
    drop(device);
    assert!(matches!(
        rollback_image(&image),
        Err(Error::Rollback(
            "a checkpoint was written outside this russet session"
        ))
    ));
    assert!(rollback_path(&image).is_file());
    let device = Arc::new(FileDevice::open_rw(&image).unwrap());
    let current = reopen(device.clone());
    let at = Layout::read(&current).unwrap().descriptor.superblock();
    let sb = current
        .blocks()
        .read_object(at, "checkpoint superblock")
        .unwrap();
    device.write_at(0, &sb).unwrap();
    device.flush().unwrap();
    drop(current);
    drop(device);
    assert_eq!(rollback_image(&image).unwrap(), initial_xid);
    assert!(std::fs::read(&image).unwrap() == baseline);
    assert!(!rollback_path(&image).exists());
}

#[test]
fn thirty_commits_wrap_the_rings_and_rollback_the_reused_pool() {
    let temp = Temp::new();
    let path = temp.image();
    let original = fixture_near_ring_end();
    std::fs::write(&path, &original).unwrap();
    let mut session = Session::open_image(&path).unwrap();
    let xid = session.committed().xid();
    let mut descriptor_wrapped = false;
    let mut data_wrapped = false;
    for i in 0..30 {
        let desc = session.committed().superblock().xp_desc_next.get();
        let data = session.committed().superblock().xp_data_next.get();
        let (batch, created) = prepare(&session, format!("russet-{i}").as_bytes());
        session.commit(batch, &[created], &[]).unwrap();
        let nx = session.committed().superblock();
        assert_eq!(
            (nx.xp_desc_index.get(), nx.xp_data_index.get()),
            (desc, data)
        );
        descriptor_wrapped |= nx.xp_desc_next.get() < desc;
        if nx.xp_data_index.get() + nx.xp_data_len.get() > nx.xp_data_blocks.get() {
            data_wrapped = true;
            let slots = session.committed().checkpoint_mappings();
            assert!(
                slots
                    .iter()
                    .any(|mapping| mapping.paddr.get() == nx.xp_data_base.get())
            );
            assert!(slots.iter().any(|mapping| mapping.paddr.get()
                == nx.xp_data_base.get() + u64::from(nx.xp_data_blocks.get()) - 1));
        }
    }
    assert!(
        descriptor_wrapped && data_wrapped,
        "descriptor wrapped {descriptor_wrapped}, data wrapped {data_wrapped}, data ring size {}",
        session.committed().superblock().xp_data_blocks.get(),
    );
    assert!(check::full(session.committed(), &[]).is_clean());
    session.close_clean().unwrap();
    drop(session);
    assert_eq!(rollback_image(&path).unwrap(), xid);
    assert!(std::fs::read(&path).unwrap() == original);
}

// Keep plain-ci's geometry and allocations. Start near the end of its 232-slot
// data ring so the first transaction straddles the end on its way around.
fn fixture_near_ring_end() -> Vec<u8> {
    use russet_core::ondisk::{CheckpointMap, CheckpointMapping, NxSuperblock};

    let disk = Arc::new(MemDevice::new(fixture()));
    let current = reopen(disk.clone());
    let layout = Layout::read(&current).unwrap();
    let at = layout.descriptor.superblock();
    let mut nx_bytes = current.blocks().read_object(at, "old checkpoint").unwrap();
    let (nx, _) = NxSuperblock::mut_from_prefix(&mut nx_bytes).unwrap();
    let next = nx.xp_data_blocks.get() - 2;
    let first = next - nx.xp_data_len.get();
    nx.xp_data_index = first.into();
    nx.xp_data_next = next.into();
    let map_at = nx.xp_desc_base.get() + u64::from(nx.xp_desc_index.get());
    let base = nx.xp_data_base.get() + u64::from(first);
    let mut map = current.blocks().read_object(map_at, "old map").unwrap();
    let objects = current
        .checkpoint_mappings()
        .iter()
        .map(|m| {
            assert_eq!(u64::from(m.size.get()), BS);
            current
                .blocks()
                .read_object(m.paddr.get(), "old ephemeral")
                .unwrap()
        })
        .collect::<Vec<_>>();
    let mut entries = &mut map[size_of::<CheckpointMap>()..];
    for (i, object) in objects.iter().enumerate() {
        let (entry, rest) = CheckpointMapping::mut_from_prefix(entries).unwrap();
        entries = rest;
        let at = base + i as u64;
        entry.paddr = at.into();
        disk.write_at(at * BS, object).unwrap();
    }
    stamp(&mut map).unwrap();
    stamp(&mut nx_bytes).unwrap();
    disk.write_at(map_at * BS, &map).unwrap();
    disk.write_at(at * BS, &nx_bytes).unwrap();
    disk.write_at(0, &nx_bytes).unwrap();
    assert!(check::full(&reopen(disk.clone()), &[]).is_clean());
    disk.to_vec()
}

/// A disk whose writes become durable at flush, with one failing write or flush.
/// Reads on the live handle see pending writes, as the delta checker requires.
struct FaultDisk {
    durable: Arc<MemDevice>,
    pending: Mutex<Vec<(u64, AlignedBuf)>>,
    fail_at: u64,
    calls: AtomicU64,
    write_through: bool,
}

impl FaultDisk {
    fn step(&self) -> io::Result<()> {
        let index = self.calls.fetch_add(1, Ordering::Relaxed);
        if index >= self.fail_at {
            return Err(io::Error::other("injected device failure"));
        }
        Ok(())
    }
}

impl BlockDevice for FaultDisk {
    fn len(&self) -> u64 {
        self.durable.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.durable.read_at(offset, buf)?;
        let end = offset + buf.len() as u64;
        for (at, bytes) in self.pending.lock().unwrap().iter() {
            let from = offset.max(*at);
            let to = end.min(at + bytes.len() as u64);
            if from < to {
                buf[(from - offset) as usize..(to - offset) as usize]
                    .copy_from_slice(&bytes[(from - at) as usize..(to - at) as usize]);
            }
        }
        Ok(())
    }
}

impl WritableDevice for FaultDisk {
    fn write_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.step()?;
        if self.write_through {
            return self.durable.write_at(offset, bytes);
        }
        let mut saved = AlignedBuf::zeroed(bytes.len());
        saved.copy_from_slice(bytes);
        self.pending.lock().unwrap().push((offset, saved));
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        self.step()?;
        for (offset, bytes) in self.pending.lock().unwrap().drain(..) {
            self.durable.write_at(offset, &bytes)?;
        }
        Ok(())
    }
}

#[test]
fn every_write_and_flush_failure_stops_the_session() {
    let baseline = fixture();
    let temp = Temp::new();
    let successful = Arc::new(RecordingDevice::new(MemDevice::new(baseline.as_slice())));
    let mut session = Session::with_rollback(successful.clone(), temp.0.join("baseline")).unwrap();
    let xid = session.committed().xid();
    let (batch, created) = prepare(&session, NAME);
    let durable_xid = session.commit(batch, &[created], &[]).unwrap().xid;
    let commit_calls = successful.log().ops.len() as u64;
    session.close_clean().unwrap();
    let total_calls = successful.log().ops.len() as u64;

    for fail_at in 0..total_calls {
        let disk = Arc::new(FaultDisk {
            durable: Arc::new(MemDevice::new(baseline.as_slice())),
            pending: Mutex::default(),
            fail_at,
            calls: AtomicU64::new(0),
            write_through: false,
        });
        let mut session =
            Session::with_rollback(disk.clone(), temp.0.join(fail_at.to_string())).unwrap();
        let (batch, created) = prepare(&session, NAME);
        let err = session
            .commit(batch, &[created], &[])
            .and_then(|_| session.close_clean())
            .unwrap_err();
        assert!(
            matches!(err, Error::Io(ref e) if e.to_string().contains("injected")),
            "{fail_at}: {err:?}"
        );
        assert!(session.is_read_only());
        assert!(matches!(session.begin(), Err(Error::ReadOnly)));
        assert!(matches!(session.close_clean(), Err(Error::ReadOnly)));
        assert_eq!(disk.calls.load(Ordering::Relaxed), fail_at + 1);
        let current = reopen(disk.durable.clone());
        assert_eq!(
            current.xid(),
            if fail_at < commit_calls {
                xid
            } else {
                durable_xid
            }
        );
        assert!(check::full(&current, &[]).is_clean());
    }
}

#[test]
fn a_new_session_replaces_the_backup_and_an_interrupted_restore_can_resume() {
    let disk = Arc::new(MemDevice::new(fixture()));
    let temp = Temp::new();
    let path = rollback_path(&temp.image());
    let mut first = Session::with_rollback(disk.clone(), path.clone()).unwrap();
    let (batch, created) = prepare(&first, NAME);
    let xid = first.commit(batch, &[created], &[]).unwrap().xid;
    first.close_clean().unwrap();
    drop(first);
    let baseline = disk.to_vec();

    let mut second = Session::with_rollback(disk.clone(), path.clone()).unwrap();
    let (batch, created) = prepare(&second, b"russet-commit-again");
    second.commit(batch, &[created], &[]).unwrap();
    second.close_clean().unwrap();
    drop(second);
    let damaged_restore = Partition::open(Arc::new(FaultDisk {
        durable: disk.clone(),
        pending: Mutex::default(),
        fail_at: 16,
        calls: AtomicU64::new(0),
        write_through: true,
    }))
    .unwrap();
    assert!(matches!(
        rollback::restore(damaged_restore, &path),
        Err(Error::Io(_))
    ));
    assert!(path.exists() && disk.to_vec() != baseline);
    let resumed = Partition::open(disk.clone()).unwrap();
    assert_eq!(rollback::restore(resumed, &path).unwrap(), xid);
    assert!(disk.to_vec() == baseline);
}

#[cfg(feature = "crash")]
#[test]
fn every_crash_state_of_a_real_commit_passes() {
    use russet_model::{Model, Op as WorkOp, Step};
    use serde_json::Value;

    let initial = fixture();
    let raw = Arc::new(MemDevice::new(initial.as_slice()));
    let current = volume(reopen(raw));
    let mut manifest: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/out/plain-ci.manifest.json"
    ))
    .unwrap();
    for entry in manifest["entries"].as_array_mut().unwrap() {
        let inode = current
            .inode(InodeId(entry["inode"].as_u64().unwrap()))
            .unwrap();
        entry["uid"] = inode.uid.into();
        entry["gid"] = inode.gid.into();
    }
    let model = Model::from_manifest(&manifest.to_string(), Step::A).unwrap();
    let path = std::str::from_utf8(NAME).unwrap().to_owned();
    let ops = [
        WorkOp::Create {
            path: path.clone(),
            mode: 0o644,
        },
        WorkOp::Fsync { path },
    ];
    let temp = Temp::new();
    let start = crate::crash::Image::from(initial.clone());
    let (_log, report) = crate::crash::run(&start, &model, &ops, &[], |disk, _| {
        let mut session = Session::with_rollback(disk.clone(), temp.0.join("before")).unwrap();
        let (batch, created) = prepare(&session, NAME);
        session.commit(batch, &[created], &[]).unwrap();
        disk.mark_synced(1);
        session.close_clean().unwrap();
        Ok(vec![Ok(()), Ok(())])
    })
    .unwrap();
    println!(
        "{} crash states, {} before, {} after, {} failed",
        report.total(),
        report.before,
        report.after,
        report.failed
    );
    assert_eq!(report.failed, 0, "{:?}", report.first_failure);
    assert!(report.before != 0 && report.after != 0);
}

#[test]
#[ignore = "exports a plain-ci commit image and its expected manifest for russet and macOS"]
fn export_commit_fixture() {
    use serde_json::{Value, json};

    let dir = PathBuf::from(std::env::var_os("RUSSET_COMMIT_FIXTURE").unwrap());
    let image = dir.join("russet-commit.img");
    std::fs::write(&image, fixture()).unwrap();
    let mut session = Session::open_image(&image).unwrap();
    let (batch, entry) = prepare(&session, NAME);
    let inode = entry.inode.id;
    session.commit(batch, &[entry], &[]).unwrap();
    session.close_clean().unwrap();
    let mut manifest: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/out/plain-ci.manifest.json"
    ))
    .unwrap();
    let name = std::str::from_utf8(NAME).unwrap();
    manifest["image"] = name.into();
    // macOS substitutes the current user for stored owner/group 99. Match
    // the owner and group of this fixture's original Mac-side manifest.
    let entries = manifest["entries"].as_array_mut().unwrap();
    let uid = entries[0]["uid"].clone();
    let gid = entries[0]["gid"].clone();
    entries.push(json!({
        "path": name, "type": "file", "mode": 0o644, "uid": uid, "gid": gid,
        "nlink": 1, "inode": inode.0, "size": 0,
        "mtime_ns": NOW, "atime_ns": NOW, "ctime_ns": NOW, "btime_ns": NOW, "flags": 0,
        "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "symlink_target": null, "decmpfs_type": null, "xattrs": {},
        "other_case": {"name": name.to_ascii_uppercase(), "found": name}, "other_form": null,
    }));
    std::fs::write(
        dir.join("russet-commit.manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}
