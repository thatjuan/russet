#![allow(clippy::unwrap_used)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::sync::Arc;

use russet_core::catalog::key_header;
use russet_core::ondisk::c_string;
use russet_core::ondisk::catalog::{InodeVal, PRIV_DIR_INO_NUM, TYPE_INODE};
use russet_core::{Container, FileDevice, InodeId, Volume, VolumeKey, check, unlock};
use russet_write::eligibility::{
    INODE_DIR_STATS_ORIGIN, INODE_IS_PURGEABLE, INODE_WANTS_TO_BE_PURGEABLE, SF_DATALESS,
};
use russet_write::{alloc::Allocator, commit::Session, ops};
use zerocopy::FromBytes;

const ROOT: InodeId = InodeId(2);
const NOW: u64 = 1_795_600_000_000_000_000;

fn open_volume(container: Arc<Container>, key: Option<VolumeKey>) -> Volume {
    let info = common::first_volume(&container);
    Volume::open(container, &info, key, None).unwrap()
}

#[test]
fn insufficient_room_leaves_the_public_entry_and_transaction_unchanged() {
    let session = Session::dry_run(FileDevice::open(common::fixture("plain-ci")).unwrap()).unwrap();
    let floor = Allocator::load(session.committed()).unwrap().free_blocks();
    let mut tx = session.begin_with_floor(floor).unwrap();
    let mut staged = Vec::new();
    let error = ops::rmdir(&session, &mut tx, &mut staged, ROOT, b"empty", NOW).unwrap_err();
    assert_eq!(error.errno(), libc::ENOSPC);
    assert!(tx.is_empty());
    assert!(staged.is_empty());
    assert!(ops::lookup_entry(&tx, ROOT, b"empty").unwrap().is_some());
}

#[test]
fn deletion_refuses_statistics_and_protected_file_state() {
    let session = Session::dry_run(FileDevice::open(common::fixture("plain-ci")).unwrap()).unwrap();
    let initial = session.begin().unwrap();
    let files = ops::lookup_entry(&initial, ROOT, b"files")
        .unwrap()
        .unwrap()
        .id;
    let file = ops::lookup_entry(&initial, files, b"size-4096")
        .unwrap()
        .unwrap()
        .id;
    for (id, internal, bsd) in [
        (ROOT, INODE_DIR_STATS_ORIGIN, 0),
        (file, INODE_IS_PURGEABLE, 0),
        (file, INODE_WANTS_TO_BE_PURGEABLE, 0),
        (file, 0, SF_DATALESS),
    ] {
        let mut tx = initial.clone();
        let key = key_header(id.0, TYPE_INODE);
        let mut value = tx.catalog().get(&key).unwrap().unwrap().value.unwrap();
        let (raw, _) = InodeVal::mut_from_prefix(&mut value).unwrap();
        raw.internal_flags = (raw.internal_flags.get() | internal).into();
        raw.bsd_flags = (raw.bsd_flags.get() | bsd).into();
        tx.catalog_mut().replace(&key, Some(value)).unwrap();
        let error =
            ops::unlink(&session, &mut tx, &mut Vec::new(), files, b"size-4096", NOW).unwrap_err();
        assert_eq!(error.errno(), libc::EPERM);
        assert_eq!(
            ops::lookup_entry(&tx, files, b"size-4096")
                .unwrap()
                .unwrap()
                .id,
            file
        );
    }
}

#[test]
fn a_preexisting_orphan_needs_a_writable_macos_mount() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("orphan");
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join("interrupted.img");
    std::fs::copy(common::fixture("plain-ci"), &image).unwrap();
    let journal = russet_write::commit::rollback_path(&image);
    let _ = std::fs::remove_file(&journal);

    let mut session = Session::open_image(&image).unwrap();
    let before = open_volume(session.committed().clone(), None);
    let parent = before.lookup(ROOT, b"files").unwrap().unwrap().id;
    let id = before.lookup(parent, b"size-4096").unwrap().unwrap().id;
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    let unlinked =
        ops::unlink_open(&session, &mut tx, &mut staged, parent, b"size-4096", NOW).unwrap();
    assert_eq!(unlinked.inode, id);
    assert!(unlinked.retained);
    let prepared = session.prepare(tx, NOW).unwrap();
    session.commit(prepared, &staged, &[]).unwrap();
    let after = open_volume(session.committed().clone(), None);
    let orphan = russet_core::catalog::unlinked_name(id);
    assert!(after.lookup(parent, b"size-4096").unwrap().is_none());
    assert!(
        after
            .lookup(InodeId(PRIV_DIR_INO_NUM), orphan.as_bytes())
            .unwrap()
            .is_some()
    );
    assert_eq!(after.inode(id).unwrap().nlink, 0);
    let report = check::full(session.committed(), &[]);
    assert!(report.is_clean(), "{report:?}");

    // Leave the orphan but synchronize block zero to reach the orphan check at admission.
    session.close_clean().unwrap();
    drop((before, after, session));
    let result = Session::open_image(&image);
    std::fs::remove_file(image).unwrap();
    std::fs::remove_file(journal).unwrap();
    assert!(
        result
            .err()
            .is_some_and(|err| err.to_string().contains("awaits cleanup"))
    );
}

#[test]
fn the_first_delete_stamps_the_volume_and_preserves_fsevents() {
    let fixture = "enc-new-100";
    let image = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("delete-fsevents.img");
    std::fs::copy(common::fixture(fixture), &image).unwrap();
    let journal = russet_write::commit::rollback_path(&image);
    let _ = std::fs::remove_file(&journal);
    let manifest = common::manifest(fixture);
    let passphrase = manifest
        .pointer("/volume/passphrase")
        .and_then(serde_json::Value::as_str)
        .unwrap();
    let key = {
        let container = Container::open(Arc::new(FileDevice::open(&image).unwrap())).unwrap();
        let (_, sb) = container.volume_superblocks().unwrap().remove(0);
        unlock(&container, &sb, passphrase.as_bytes(), None).unwrap()
    };
    let reader_key = || VolumeKey::from_bytes(*key.bytes());
    let mut session = Session::open_image_keyed(&image, Some(reader_key())).unwrap();
    let before = open_volume(session.committed().clone(), Some(reader_key()));
    let fsevents = |volume: &Volume| {
        let dir = volume.lookup(ROOT, b".fseventsd").unwrap().unwrap();
        let mut logs = Vec::new();
        volume
            .read_dir(dir.id, None, &mut |entry, _| {
                let inode = volume.inode(entry.id).unwrap();
                let mut content = vec![0; usize::try_from(inode.size).unwrap()];
                assert_eq!(
                    volume.read(entry.id, 0, &mut content).unwrap(),
                    content.len()
                );
                logs.push((entry.clone(), content));
                true
            })
            .unwrap();
        assert!(
            logs.iter()
                .any(|(entry, _)| entry.name == b"fseventsd-uuid")
        );
        assert!(
            logs.iter()
                .any(|(entry, _)| entry.name != b"fseventsd-uuid")
        );
        logs
    };
    let expected = fsevents(&before);
    let parent = before.lookup(ROOT, b"files").unwrap().unwrap().id;
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    ops::unlink(&session, &mut tx, &mut staged, parent, b"size-4097", NOW).unwrap();
    let prepared = session.prepare(tx, NOW).unwrap();
    let report = session.commit(prepared, &staged, &[]).unwrap();
    let after = open_volume(session.committed().clone(), Some(reader_key()));
    assert_eq!(fsevents(&after), expected);
    let writer = after.superblock().modified_by.first().unwrap();
    assert_eq!(
        c_string(&writer.id),
        concat!("russet (", env!("CARGO_PKG_VERSION"), ")")
    );
    assert_eq!(writer.last_xid.get(), report.xid);
    session.close_clean().unwrap();
    drop((before, after, session));
    std::fs::remove_file(image).unwrap();
    std::fs::remove_file(journal).unwrap();
}

#[test]
fn unlinking_a_preexisting_fifo_lowers_the_other_objects_count() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("fifo");
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join("plain-ci.img");
    std::fs::copy(common::fixture("plain-ci"), &image).unwrap();
    let journal = russet_write::commit::rollback_path(&image);
    let _ = std::fs::remove_file(&journal);

    let mut session = Session::open_image(&image).unwrap();
    let before = open_volume(session.committed().clone(), None);
    let special = before.lookup(ROOT, b"special").unwrap().unwrap().id;
    let fifo = before.lookup(special, b"fifo").unwrap().unwrap().id;
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    let error = ops::rmdir(&session, &mut tx, &mut staged, special, b"fifo", NOW).unwrap_err();
    assert_eq!(error.errno(), libc::ENOTDIR);
    assert_eq!(
        ops::unlink(&session, &mut tx, &mut staged, special, b"fifo", NOW)
            .unwrap()
            .inode,
        fifo
    );
    let prepared = session.prepare(tx, NOW).unwrap();
    session.commit(prepared, &staged, &[]).unwrap();
    let after = open_volume(session.committed().clone(), None);
    assert!(after.lookup(special, b"fifo").unwrap().is_none());
    assert!(after.inode(fifo).is_err());
    let (old, new) = (before.superblock(), after.superblock());
    assert_eq!(
        new.num_other_fsobjects.get() + 1,
        old.num_other_fsobjects.get()
    );
    assert_eq!(new.num_files.get(), old.num_files.get());
    // A directory's nlink is its children plus two.
    assert_eq!(after.inode(special).unwrap().nlink, 2);
    let report = check::full(session.committed(), &[]);
    assert!(report.is_clean(), "{report:?}");
    session.close_clean().unwrap();
    drop((before, after, session));
    std::fs::remove_file(image).unwrap();
    std::fs::remove_file(journal).unwrap();
}
