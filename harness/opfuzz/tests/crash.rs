use russet_model::Op;
use russet_opfuzz::{Fixture, Suite};
use russet_write::device::Op as DeviceOp;

/// The workload the gate's controls use: a file with data, synced, then another.
fn workload() -> Vec<Op> {
    vec![
        Op::Create {
            path: "a".into(),
            mode: 0o644,
        },
        Op::Write {
            path: "a".into(),
            offset: 0,
            len: 20_000,
            seed: 1,
        },
        Op::Fsync { path: "a".into() },
        Op::Mkdir {
            path: "empty/b".into(),
            mode: 0o755,
        },
    ]
}

#[test]
fn every_state_of_a_synced_workload_is_before_or_after_a_commit() {
    let (recorded, reports) = Suite::default().crash(Fixture::Gpt, &workload()).unwrap();
    // The fsync's commit, then the final one and the unmount.
    assert_eq!(recorded.pieces.len(), 2);
    for report in &reports {
        assert_eq!(report.failed, 0, "{:?}", report.first_failure);
        assert!(report.before > 0 && report.after > 0);
    }
}

/// A control: the fsync's return moved before its commit's flushes promises what a
/// crash can still lose, and the judge must find states that lose it.
#[test]
fn an_fsync_returned_before_its_commit_is_caught() {
    let suite = Suite::default();
    let (mut recorded, _) = suite.crash(Fixture::Gpt, &workload()).unwrap();
    let ops = &mut recorded.log.ops;
    let mark = ops
        .iter()
        .position(|op| matches!(op, DeviceOp::Synced { .. }))
        .unwrap();
    let synced = ops.remove(mark);
    ops.insert(0, synced);
    let reports = suite.crash_replay(Fixture::Gpt, &recorded).unwrap();
    assert!(reports[0].lost_sync > 0, "{reports:?}");
}
