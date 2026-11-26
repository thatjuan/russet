//! A delete too large for one commit, carried across commits as macOS does
//! (docs/format/large-delete.md): the name goes to the private directory first, then the
//! file's extents in batches from the end, then the inode. The first and final
//! images can be kept with `RUSSET_LARGE_DELETE_OUT` for the macOS harness.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic
)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use russet_core::data::Mapping;
use russet_core::{Container, FileDevice, InodeId, check};
use russet_write::alloc::Allocator;
use russet_write::commit::{Session, rollback_path};
use russet_write::ops;

const ROOT: InodeId = InodeId(2);
const NOW: u64 = 1_795_600_000_000_000_000;
/// Single-block extents of the file to delete, each between two of another file's, so
/// that the runs its delete frees never coalesce on the main queue.
const EXTENTS: u64 = 1200;

#[test]
fn a_fragmented_delete_goes_in_batches_with_every_commit_checked() {
    let output = std::env::var_os("RUSSET_LARGE_DELETE_OUT").map(PathBuf::from);
    let dir = output.clone().unwrap_or_else(|| {
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("large-delete-{}", std::process::id()))
    });
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join("work.img");
    std::fs::copy(common::fixture("plain-cs-100"), &image).unwrap();
    let _ = std::fs::remove_file(rollback_path(&image));
    let mut session = Session::open_image(&image).unwrap();
    // The fixture is below the production floor.
    let begin = |session: &Session<_>| session.begin_with_floor(0).unwrap();
    // Every commit passes the delta check; the full checker reads the states that matter.
    let commit = |session: &mut Session<_>, tx, created: &[_]| {
        let prepared = session.prepare(tx, NOW).unwrap();
        session.commit(prepared, created, &[]).unwrap();
    };
    let full = |session: &Session<_>| {
        let report = check::full(session.committed(), &[]);
        assert!(report.is_clean(), "{report:?}");
    };

    // Written from the end, block by block: no block has an earlier run to follow, so
    // each takes the lowest free block, and the two files alternate.
    let mut tx = begin(&session);
    let mut created = Vec::new();
    let doomed = ops::create(&mut tx, &mut created, ROOT, b"doomed", 0o644, NOW).unwrap();
    let kept = ops::create(&mut tx, &mut created, ROOT, b"kept", 0o644, NOW).unwrap();
    for i in (0..EXTENTS).rev() {
        for file in [doomed, kept] {
            ops::write(
                &mut session,
                &mut tx,
                &mut created,
                file,
                i * 4096,
                &[i as u8; 4096],
                NOW,
            )
            .unwrap();
        }
    }
    commit(&mut session, tx, &created);
    session.close_clean().unwrap();
    drop(session);
    // The file and all its data must predate the deleting session.
    std::fs::remove_file(rollback_path(&image)).unwrap();
    if output.is_some() {
        std::fs::copy(&image, dir.join("original.img")).unwrap();
    }
    let mut session = Session::open_image(&image).unwrap();
    let kept_bytes = read(&image, kept, EXTENTS * 4096);
    let container = session.committed().clone();
    let info = container.volumes().unwrap().remove(0);
    let volume = russet_core::Volume::open(container, &info, None, None).unwrap();
    let inode = volume.inode(doomed).unwrap();
    let mut awaiting_release = Vec::new();
    for mapping in volume.map(inode.stream(), 0, inode.size).unwrap() {
        if let Mapping::Data {
            device_offset, len, ..
        } = mapping
        {
            awaiting_release.extend(device_offset / 4096..(device_offset + len) / 4096);
        }
    }
    assert_eq!(awaiting_release.len() as u64, EXTENTS);
    let observe_release = |session: &Session<_>, remaining: &mut Vec<u64>| {
        let allocator = Allocator::load(session.committed()).unwrap();
        remaining.retain(|&block| allocator.committed_bitmap().get(block));
    };

    // The first commit moves the name and trims the tail without shrinking the size.
    let mut tx = begin(&session);
    let unlinked = ops::unlink(&session, &mut tx, &mut Vec::new(), ROOT, b"doomed", NOW).unwrap();
    assert!(unlinked.deferred && unlinked.retained, "{unlinked:?}");
    commit(&mut session, tx, &[]);
    full(&session);
    if output.is_some() {
        std::fs::copy(&image, dir.join("intermediate.img")).unwrap();
    }
    let container = session.committed().clone();
    let info = container.volumes().unwrap().remove(0);
    let volume = russet_core::Volume::open(container, &info, None, None).unwrap();
    let orphan = russet_core::catalog::unlinked_name(doomed);
    assert!(volume.lookup(ROOT, b"doomed").unwrap().is_none());
    assert_eq!(
        volume
            .lookup(InodeId(3), orphan.as_bytes())
            .unwrap()
            .unwrap()
            .id,
        doomed
    );
    let inode = volume.inode(doomed).unwrap();
    assert_eq!(inode.size, EXTENTS * 4096);
    assert!(matches!(
        volume
            .map(inode.stream(), (EXTENTS - 1) * 4096, 4096)
            .unwrap()
            .as_slice(),
        [Mapping::Hole { .. }]
    ));
    drop(volume);

    let mut batches = 1;
    let mut staged = Vec::new();
    loop {
        let mut tx = begin(&session);
        let done = ops::reap_unlinked(&session, &mut tx, &mut staged, doomed, NOW).unwrap();
        commit(&mut session, tx, &staged);
        observe_release(&session, &mut awaiting_release);
        if done {
            break;
        }
        batches += 1;
    }
    assert!(batches > 1, "{batches} batches");
    // Two more commits release the last batches' blocks too (#168).
    for i in 0..2 {
        let mut tx = begin(&session);
        let mut created = Vec::new();
        let name = format!("tick{i}");
        ops::create(&mut tx, &mut created, ROOT, name.as_bytes(), 0o644, NOW).unwrap();
        commit(&mut session, tx, &created);
        observe_release(&session, &mut awaiting_release);
    }
    assert!(
        awaiting_release.is_empty(),
        "{} retired data blocks never became free",
        awaiting_release.len()
    );
    full(&session);
    session.close_clean().unwrap();
    drop(session);
    let _ = std::fs::remove_file(rollback_path(&image));
    assert!(read(&image, kept, EXTENTS * 4096) == kept_bytes);
    if output.is_some() {
        std::fs::rename(&image, dir.join("final.img")).unwrap();
    } else {
        std::fs::remove_dir_all(dir).unwrap();
    }
    println!("{batches} batches");
}

/// The contents of inode `id` on `image`.
fn read(image: &Path, id: InodeId, len: u64) -> Vec<u8> {
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(image).unwrap())).unwrap());
    let info = container.volumes().unwrap().remove(0);
    let volume = russet_core::Volume::open(container, &info, None, None).unwrap();
    let mut bytes = vec![0; len as usize];
    assert_eq!(volume.read(id, 0, &mut bytes).unwrap(), bytes.len());
    bytes
}
