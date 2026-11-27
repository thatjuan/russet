use std::collections::BTreeSet;
use std::io::Read;

use russet_core::InodeId;

use crate::alloc::Extent;
use crate::ops;

use super::tests::Temp;
use super::*;

const NOW: u64 = 1_795_600_000_000_000_000;
const ROOT: InodeId = InodeId(2);
const NAME: &[u8] = b"recycled";
const OPTIONS: Options = Options {
    release_session_blocks: true,
};

fn open(path: &Path) -> Session<FileDevice<ReadWrite>> {
    assert!(path.metadata().unwrap().is_file());
    let disk = Arc::new(FileDevice::open_rw(path).unwrap());
    Session::with_rollback_options(disk, rollback_path(path), OPTIONS).unwrap()
}

#[test]
fn releases_at_f_plus_two_through_2000_commits_and_rolls_back_exactly() {
    let mut original = Vec::new();
    flate2::read::GzDecoder::new(
        &include_bytes!("../../../../fixtures/out/plain-cs-100.img.gz")[..],
    )
    .read_to_end(&mut original)
    .unwrap();
    let temp = Temp::new();
    let image = temp.image();
    std::fs::write(&image, &original).unwrap();
    let mut session = open(&image);
    let starting_xid = session.committed().xid();
    let initial = Allocator::load(session.committed()).unwrap();
    let before = initial.committed_bitmap();
    let mut released_mount_blocks = false;
    let mut data: Option<Extent> = None;
    let mut pending = Vec::new();
    for i in 0..2000 {
        let mut tx = session.begin().unwrap();
        let mut created = Vec::new();
        if i % 2 == 0 {
            let file = ops::create(&mut tx, &mut created, ROOT, NAME, 0o644, NOW).unwrap();
            ops::write(
                &mut session,
                &mut tx,
                &mut created,
                file,
                0,
                &[7; 4096],
                NOW,
            )
            .unwrap();
        } else {
            ops::unlink(&session, &mut tx, &mut created, ROOT, NAME, NOW).unwrap();
            pending.push((tx.xid(), data.take().unwrap()));
        }
        let prepared = session.prepare(tx, NOW).unwrap();
        if !released_mount_blocks {
            released_mount_blocks = (0..before.len()).any(|block| {
                initial.queued_at_mount(block) && !prepared.allocation.bitmap.get(block)
            });
        }
        if i % 2 == 0 {
            data = Some(prepared.data_extents[0]);
        }
        for &(freed, extent) in &pending {
            let released = prepared.xid - freed == 2;
            assert!(prepared.committed_bitmap.get(extent.start));
            assert_eq!(prepared.allocation.bitmap.get(extent.start), !released);
        }
        pending.retain(|(freed, _)| prepared.xid - *freed < 2);
        if i == 3 {
            let old = session.committed().clone();
            let commit = session.commit(prepared, &created, &[]).unwrap();
            let checkpoint = old
                .blocks()
                .read(
                    commit.superblock,
                    old.block_size() as usize,
                    "released checkpoint",
                )
                .unwrap();
            let candidate = Candidate::open(&checkpoint, &old).unwrap();
            let proof = Expectation {
                written_blocks: &commit.pre_publication_writes,
                created: &created,
                written_ranges: &[],
                keys: &[],
            };
            // Treat blocks that the writer released as pre-mount allocations.
            // The same candidate must now be rejected.
            let report = check::delta_for_session_with_release(
                &candidate,
                &old,
                &proof,
                session.created.ids(),
                MainQueueRelease::Session {
                    start_xid: starting_xid,
                    initially_free: &|_| false,
                },
            );
            for invariant in [check::Invariant::Allocation, check::Invariant::Queues] {
                assert!(report.findings.iter().any(|f| f.invariant == invariant));
            }
        } else {
            session.commit(prepared, &created, &[]).unwrap();
        }

        let after = Allocator::load(session.committed()).unwrap();
        let (limit, nodes) = after.main_queue_shape();
        assert!(nodes + 1 < u64::from(limit), "commit {i}: {nodes}/{limit}");
        let report = check::full(session.committed(), &[]);
        assert!(report.is_clean(), "commit {i}: {report:?}");
    }
    let after = Allocator::load(session.committed())
        .unwrap()
        .committed_bitmap()
        .clone();
    for block in 0..before.len() {
        if before.get(block) && !initial.queued_at_mount(block) {
            assert!(after.get(block), "initial block {block}");
        }
    }
    assert!(released_mount_blocks);
    drop(initial);
    session.close_clean().unwrap();
    drop(session);
    assert_eq!(rollback_image(&image).unwrap(), starting_xid);
    assert!(std::fs::read(&image).unwrap() == original);
}

#[test]
#[ignore = "requires a disposable APFS image with 1.5 GiB free in RUSSET_RELEASE_IMAGE"]
fn writes_a_gibibyte_twice_with_a_delete_in_between() {
    const MIB: usize = 1 << 20;
    const GIB: u64 = 1 << 30;
    let image = PathBuf::from(std::env::var_os("RUSSET_RELEASE_IMAGE").unwrap());
    let mut session = open(&image);
    let free_bytes = |session: &Session<_>| {
        let container = session.committed();
        Allocator::load(container).unwrap().free_blocks() * u64::from(container.block_size())
    };
    let initial_free = free_bytes(&session);
    println!("{initial_free} clear bytes at the start");
    assert!((GIB + (490 * MIB) as u64..=GIB + GIB / 2).contains(&initial_free));
    let data = vec![0x5a; MIB];
    let write = |session: &mut Session<_>,
                 tx: &mut Txn,
                 staged: &mut Vec<Created>,
                 file: InodeId,
                 range: Range<u64>| {
        for i in range {
            ops::write(session, tx, staged, file, i * MIB as u64, &data, NOW).unwrap();
        }
    };
    let commit = |session: &mut Session<_>, tx, staged: &[Created]| {
        let prepared = session.prepare(tx, NOW).unwrap();
        session.commit(prepared, staged, &[]).unwrap();
    };

    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    let file = ops::create(&mut tx, &mut staged, ROOT, NAME, 0o644, NOW).unwrap();
    write(&mut session, &mut tx, &mut staged, file, 0..1024);
    commit(&mut session, tx, &staged);
    let mut tx = session.begin().unwrap();
    staged.clear();
    ops::unlink(&session, &mut tx, &mut staged, ROOT, NAME, NOW).unwrap();
    commit(&mut session, tx, &staged);
    assert!(free_bytes(&session) < GIB / 2);

    let mut tx = session.begin().unwrap();
    let file = ops::create(&mut tx, &mut staged, ROOT, NAME, 0o644, NOW).unwrap();
    write(&mut session, &mut tx, &mut staged, file, 0..1);
    commit(&mut session, tx, &staged);
    assert!(free_bytes(&session) < GIB / 2);
    staged.clear();
    let mut tx = session.begin().unwrap();
    write(&mut session, &mut tx, &mut staged, file, 1..2);
    commit(&mut session, tx, &staged);
    assert!(free_bytes(&session) > GIB);

    let mut tx = session.begin().unwrap();
    write(&mut session, &mut tx, &mut staged, file, 2..1024);
    commit(&mut session, tx, &staged);
    let report = check::full(session.committed(), &[]);
    assert!(report.is_clean(), "{report:?}");
    session.close_clean().unwrap();
}

/// #168: the data of a file from before the mount, once its delete is two transactions
/// old, leaves the queue and is written again, and rollback still restores the image
/// byte for byte. The deleted file's metadata stays pinned.
#[test]
fn releases_a_deleted_files_data_reuses_it_and_rolls_back_exactly() {
    use russet_core::data::Mapping;
    use russet_core::{Container, Volume};

    let mut original = Vec::new();
    flate2::read::GzDecoder::new(
        &include_bytes!("../../../../fixtures/out/plain-cs-100.img.gz")[..],
    )
    .read_to_end(&mut original)
    .unwrap();
    let temp = Temp::new();
    let image = temp.image();
    std::fs::write(&image, &original).unwrap();
    let mut session = open(&image);
    let starting_xid = session.committed().xid();
    let initial = Allocator::load(session.committed()).unwrap();

    // The file's data blocks, as the committed volume maps them.
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(&image).unwrap())).unwrap());
    let info = container.volumes().unwrap().remove(0);
    let volume = Volume::open(Arc::clone(&container), &info, None, None).unwrap();
    let sparse = volume.lookup(ROOT, b"sparse").unwrap().unwrap().id;
    let file = volume
        .inode(volume.lookup(sparse, b"8m-hole").unwrap().unwrap().id)
        .unwrap();
    let bs = u64::from(container.block_size());
    let mut deleted = BTreeSet::new();
    for mapping in volume.map(file.stream(), 0, file.size).unwrap() {
        if let Mapping::Data {
            device_offset, len, ..
        } = mapping
        {
            deleted.extend(device_offset / bs..(device_offset + len).div_ceil(bs));
        }
    }
    assert!(!deleted.is_empty());
    drop((volume, container));

    let commit = |session: &mut Session<FileDevice<ReadWrite>>, tx, created: &[Created]| {
        let prepared = session.prepare(tx, NOW).unwrap();
        let bitmap = prepared.allocation.bitmap.clone().build();
        session.commit(prepared, created, &[]).unwrap();
        bitmap
    };
    // The fixture is below the production floor.
    let begin = |session: &Session<FileDevice<ReadWrite>>| session.begin_with_floor(0).unwrap();
    let mut tx = begin(&session);
    ops::unlink(&session, &mut tx, &mut Vec::new(), sparse, b"8m-hole", NOW).unwrap();
    let bitmap = commit(&mut session, tx, &[]);
    assert!(
        deleted.iter().all(|&b| bitmap.get(b)),
        "queued, not yet released"
    );
    // Two commits later the data leaves the queue.
    let mut released = false;
    let mut bitmap = bitmap;
    for i in 0..2 {
        let mut tx = begin(&session);
        let mut created = Vec::new();
        let name = format!("tick{i}");
        ops::create(&mut tx, &mut created, ROOT, name.as_bytes(), 0o644, NOW).unwrap();
        bitmap = commit(&mut session, tx, &created);
        released = deleted.iter().all(|&b| !bitmap.get(b));
    }
    assert!(released, "the deleted file's data was not released at F+2");
    // Everything else the starting checkpoint held, its metadata included, stays.
    let before = initial.committed_bitmap();
    for block in 0..before.len() {
        if before.get(block) && !initial.queued_at_mount(block) && !deleted.contains(&block) {
            assert!(bitmap.get(block), "initial block {block} was released");
        }
    }
    drop(initial);

    // Write until the allocator, first fit from the start, hands some of those blocks
    // out again: a MiB at a time, then a block at a time once larger runs are gone,
    // committing every 16 writes.
    let mut reused = false;
    let mut at = 0u64;
    for round in 0.. {
        let mut tx = begin(&session);
        let mut created = Vec::new();
        let new = if round == 0 {
            ops::create(&mut tx, &mut created, ROOT, b"reuse", 0o644, NOW).unwrap()
        } else {
            ops::lookup_entry(&tx, ROOT, b"reuse").unwrap().unwrap().id
        };
        let free = Allocator::load(session.committed()).unwrap().free_blocks();
        let chunk = vec![0xa5; if free > 8192 { 1 << 20 } else { 4096 }];
        for _ in 0..16 {
            ops::write(&mut session, &mut tx, &mut created, new, at, &chunk, NOW).unwrap();
            at += chunk.len() as u64;
        }
        reused = tx.data_extents().iter().any(|e| {
            e.range()
                .is_some_and(|r| r.into_iter().any(|b| deleted.contains(&b)))
        });
        commit(&mut session, tx, &created);
        if reused || free < 64 {
            break;
        }
    }
    assert!(reused, "no released block was written again");
    let report = check::full(session.committed(), &[]);
    assert!(report.is_clean(), "{report:?}");

    session.close_clean().unwrap();
    drop(session);
    assert_eq!(rollback_image(&image).unwrap(), starting_xid);
    assert!(std::fs::read(&image).unwrap() == original);
}
