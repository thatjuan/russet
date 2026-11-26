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
