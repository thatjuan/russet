#![allow(clippy::unwrap_used)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::sync::Arc;

use russet_core::catalog::key_header;
use russet_core::ondisk::catalog::{InodeVal, PRIV_DIR_INO_NUM, TYPE_INODE};
use russet_core::{FileDevice, InodeId, Volume, check};
use russet_write::eligibility::{
    INODE_DIR_STATS_ORIGIN, INODE_IS_PURGEABLE, INODE_WANTS_TO_BE_PURGEABLE, SF_DATALESS,
};
use russet_write::{alloc::Allocator, commit::Session, ops};
use zerocopy::FromBytes;

const ROOT: InodeId = InodeId(2);
const NOW: u64 = 1_795_600_000_000_000_000;

#[test]
fn insufficient_room_leaves_the_public_entry_and_transaction_unchanged() {
    let session =
        Session::dry_run(FileDevice::open(&common::fixture("plain-ci")).unwrap()).unwrap();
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
    let session =
        Session::dry_run(FileDevice::open(&common::fixture("plain-ci")).unwrap()).unwrap();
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
    let volume = |container: Arc<russet_core::Container>| {
        Volume::open(
            container.clone(),
            &common::first_volume(&container),
            None,
            None,
        )
        .unwrap()
    };
    let before = volume(session.committed().clone());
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
    let after = volume(session.committed().clone());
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
