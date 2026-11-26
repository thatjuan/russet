use std::io::Read;

use russet_core::{InodeId, MemDevice};

use crate::alloc::Allocator;
use crate::commit::Session;
use crate::device::DryRunDevice;
use crate::ops;

use super::MAX_WRITE_BYTES;

const NOW: u64 = 1_795_600_000_000_000_000;
const ROOT: InodeId = InodeId(2);

fn image(name: &str) -> Vec<u8> {
    let gz: &[u8] = match name {
        "plain-ci" => include_bytes!("../../../../../fixtures/out/plain-ci.img.gz"),
        "plain-cs" => include_bytes!("../../../../../fixtures/out/plain-cs.img.gz"),
        _ => include_bytes!("../../../../../fixtures/out/plain-cs-100.img.gz"),
    };
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(gz)
        .read_to_end(&mut out)
        .unwrap();
    out
}

type Dry = Session<DryRunDevice<MemDevice>>;

/// A small seeded generator, so a failure names the sequence.
struct Rng(u64);

impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Stages one seeded operation: a directory, a file with or without data, or a
/// symlink, in one of the directories made so far. Refusals (a name taken twice) are
/// fine; nothing else is.
fn operation(
    session: &mut Dry,
    tx: &mut crate::txn::Txn,
    staged: &mut Vec<russet_core::check::Created>,
    dirs: &mut Vec<InodeId>,
    rng: &mut Rng,
    n: u64,
) {
    let parent = dirs[rng.next(dirs.len() as u64) as usize];
    let name = format!("n{n}-{}", rng.next(1000));
    let made = match rng.next(4) {
        0 => {
            ops::mkdir(tx, staged, parent, name.as_bytes(), 0o755, NOW).inspect(|&id| dirs.push(id))
        }
        1 => ops::symlink(tx, staged, parent, name.as_bytes(), b"target", NOW),
        _ => ops::create(tx, staged, parent, name.as_bytes(), 0o644, NOW),
    };
    let Ok(id) = made else { return };
    if rng.next(3) == 0
        && staged
            .iter()
            .any(|c| c.inode.id == id && c.inode.kind == russet_core::FileKind::File)
    {
        let len = 1 + rng.next(20_000) as usize;
        let at = rng.next(3) * 9000;
        // A write may meet the floor, through the data path's own reservation.
        if let Err(err) = ops::write(session, tx, staged, id, at, &vec![7u8; len], NOW) {
            assert_eq!(err.errno(), libc::ENOSPC, "{err}");
        }
    }
}

/// Commits, and returns the main queue's committed node count afterwards.
fn commit(session: &mut Dry, tx: crate::txn::Txn, staged: &[russet_core::check::Created]) -> u64 {
    let prepared = session.prepare(tx, NOW).unwrap();
    session.commit(prepared, staged, &[]).unwrap();
    Allocator::load_with_floor(session.committed(), 0)
        .unwrap()
        .main_queue_nodes()
}

#[test]
fn the_projection_is_never_below_what_prepare_does() {
    for (name, seed) in [("plain-ci", 1), ("plain-cs-100", 2), ("plain-ci", 3)] {
        let mut session = Session::dry_run(MemDevice::new(image(name))).unwrap();
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ seed);
        let mut dirs = vec![ROOT];
        for round in 0..6 {
            let mut tx = session.begin().unwrap();
            let mut staged = Vec::new();
            let count = 1 + rng.next(150);
            for n in 0..count {
                operation(
                    &mut session,
                    &mut tx,
                    &mut staged,
                    &mut dirs,
                    &mut rng,
                    round * 1000 + n,
                );
            }
            let room = tx.headroom().unwrap();
            assert!(room.fits_now(), "{name}/{seed}: {room:?}");
            let prepared = session.prepare(tx, NOW).unwrap();
            let retired = prepared
                .retired_extents
                .iter()
                .map(|e| e.blocks)
                .sum::<u64>();
            assert!(
                retired <= room.retired,
                "{name}/{seed}/{round}: retired {retired} > {room:?}"
            );
            let allocated = prepared.objects.len() as u64;
            assert!(
                allocated <= room.allocated,
                "{name}/{seed}/{round}: allocated {allocated} > {room:?}"
            );
            session.commit(prepared, &staged, &[]).unwrap();
            let nodes = Allocator::load_with_floor(session.committed(), 0)
                .unwrap()
                .main_queue_nodes();
            assert!(
                nodes.saturating_add(1) < u64::from(room.queue_limit),
                "{name}/{seed}/{round}: {nodes} nodes after a commit that fit: {room:?}"
            );
        }
    }
}

#[test]
fn another_write_and_its_reservation_agree_at_the_floor() {
    let session = Session::dry_run(MemDevice::new(image("plain-ci"))).unwrap();
    let initial = session.begin_with_floor(0).unwrap();
    let room = initial.headroom().unwrap();
    let floor = room.above_floor - room.allocated_after_another;
    // A maximum-sized unaligned write, allocated in four pieces.
    let blocks = u64::from(MAX_WRITE_BYTES) / initial.block_size();
    let needs = [blocks / 4, blocks / 4, blocks / 4, blocks / 4 + 1];
    for (floor, fits) in [(floor, true), (floor + 1, false)] {
        let mut tx = session.begin_with_floor(floor).unwrap();
        assert_eq!(tx.headroom().unwrap().fits_another(), fits);
        let result = tx.reserve_write(&needs, None);
        if fits {
            assert_eq!(result.unwrap().iter().flatten().count(), needs.len());
        } else {
            assert!(matches!(
                result,
                Err(crate::alloc::Error::FreeSpaceFloor { .. })
            ));
        }
    }
}

#[test]
fn committing_when_another_operation_would_not_fit_never_meets_a_refused_commit() {
    // plain-cs is 40 MiB: a main-queue limit of 3, and a floor of 0 to test the queue.
    let mount = || {
        Session::dry_run_with_options(
            MemDevice::new(image("plain-cs")),
            crate::commit::Options {
                release_session_blocks: false,
            },
        )
        .unwrap()
    };
    let mut session = mount();
    let mut rng = Rng(0x5eed);
    let mut dirs = vec![ROOT];
    let (mut commits, mut n) = (0, 0);
    let limit = 'mount: loop {
        let mut tx = session.begin_with_floor(0).unwrap();
        if !tx.headroom().unwrap().fits_another() {
            // The bound: the mount goes read-only here, having lost nothing.
            break 'mount tx.headroom().unwrap().queue_limit;
        }
        let mut staged = Vec::new();
        // The live mount also commits periodically, even with room left. Cap the
        // number of operations so this test builds up the queue across commits.
        for _ in 0..1000 {
            operation(&mut session, &mut tx, &mut staged, &mut dirs, &mut rng, n);
            n += 1;
            if !tx.headroom().unwrap().fits_another() {
                break;
            }
        }
        let nodes = commit(&mut session, tx, &staged);
        commits += 1;
        assert!(nodes + 1 < 3, "commit {commits} left {nodes} queue nodes");
    };
    assert_eq!(limit, 3);
    assert!(
        commits >= 2 && n > 100,
        "only {commits} commits of {n} operations"
    );

    // Without the probe, the same operations in transactions of the same size meet a
    // refused commit, and not much later than the probe stopped.
    let mut session = mount();
    let mut rng = Rng(0x5eed);
    let mut dirs = vec![ROOT];
    let refused = (0..200).find(|&round| {
        let mut tx = session.begin_with_floor(0).unwrap();
        let mut staged = Vec::new();
        for i in 0..(n / commits.max(1)) {
            operation(
                &mut session,
                &mut tx,
                &mut staged,
                &mut dirs,
                &mut rng,
                round * 10_000 + i,
            );
        }
        match session.prepare(tx, NOW) {
            Ok(prepared) => {
                session.commit(prepared, &staged, &[]).unwrap();
                false
            }
            Err(err) => {
                assert!(err.to_string().contains("main free queue"), "{err}");
                true
            }
        }
    });
    let refused = refused.expect("the image never reached its bound");
    assert!(
        commits + 1 >= refused,
        "{commits} commits with the probe, {refused} without"
    );
}

#[test]
fn the_queue_room_is_exact_near_the_limit_and_safe_far_from_it() {
    // plain-cs: a limit of 3, so the room comes from rehearsals; one more entry than
    // the room no longer fits.
    let session = Session::dry_run(MemDevice::new(image("plain-cs"))).unwrap();
    let tx = session.begin_with_floor(0).unwrap();
    let room = tx.headroom().unwrap().queue_room.unwrap();
    let (nodes, limit) = tx.allocator.project_main_queue(room).unwrap();
    assert!(nodes + 1 < u64::from(limit));
    let (nodes, limit) = tx.allocator.project_main_queue(room + 1).unwrap();
    assert!(
        nodes + 1 >= u64::from(limit),
        "room {room} is not the largest"
    );
}
