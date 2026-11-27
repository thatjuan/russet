use russet_model::Op;
use russet_opfuzz::crash::Mode;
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
    let (recorded, reports) = Suite::default()
        .crash(Fixture::Gpt, &workload(), false)
        .unwrap();
    // The fsync's commit, then the final one and the unmount.
    assert_eq!(recorded.pieces.len(), 2);
    for report in &reports {
        assert_eq!(report.failed, 0, "{:?}", report.first_failure);
        assert!(report.before > 0 && report.after > 0);
    }
}

#[test]
fn open_writer_crash_workload_checks_each_checkpoint() {
    let create = |path: &str| Op::Create {
        path: path.into(),
        mode: 0o644,
    };
    let open = |path: &str| Op::Open { path: path.into() };
    let write = |path: &str, offset, len, seed| Op::Write {
        path: path.into(),
        offset,
        len,
        seed,
    };
    let ops = [
        create("held"),
        open("held"),
        write("held", 0, 4097, 1),
        create("closed"),
        open("closed"),
        write("closed", 0, 100, 2),
        Op::Close { handle: 1 },
        Op::Commit,
        // Rewrite part of a now-committed block through the same open handle,
        // then let an fsync on another file publish that patch.
        write("held", 0, 2, 3),
        write("closed", 0, 100, 4),
        Op::Fsync {
            path: "closed".into(),
        },
        // A crash before the last commit can leave the shorter file intact.
        write("held", 4097, 32, 5),
        Op::Close { handle: 0 },
    ];
    let suite = Suite::default();
    for fixture in [Fixture::Gpt, Fixture::EncNew] {
        let (recorded, reports) = suite.crash_with(fixture, &ops, Mode::Delete).unwrap();
        let starts: Vec<_> = recorded.pieces.iter().map(|&(_, op)| op).collect();
        assert_eq!(starts, [0, 8, 11]);
        for report in &reports {
            assert_eq!(report.failed, 0, "{fixture:?}: {:?}", report.first_failure);
            assert!(report.before > 0 && report.after > 0);
        }
        let order = suite.crash_release(fixture, &recorded).unwrap();
        assert!(
            order.breaches.is_empty(),
            "{fixture:?}: {:?}",
            order.breaches
        );
    }
}

/// A control: the fsync's return moved before its commit's flushes promises what a
/// crash can still lose, and the judge must find states that lose it.
#[test]
fn an_fsync_returned_before_its_commit_is_caught() {
    let suite = Suite::default();
    let (mut recorded, _) = suite.crash(Fixture::Gpt, &workload(), false).unwrap();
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

/// A tear of block 0 at unmount that leaves the old tail must still read as the new
/// block: macOS 27 and 26 do not recognise a container whose block 0 fails its
/// checksum. So the block may differ from the old one only in its first sector.
#[test]
fn block_zero_changes_only_its_first_sector_at_unmount() {
    use std::io::Read;
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/out");
    let manifest: serde_json::Value = serde_json::from_reader(
        std::fs::File::open(format!("{fixtures}/gpt.manifest.json")).unwrap(),
    )
    .unwrap();
    let offset = manifest["container_offset"].as_u64().unwrap();
    let mut image = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(format!("{fixtures}/gpt.img.gz")).unwrap())
        .read_to_end(&mut image)
        .unwrap();
    let old = &image[offset as usize..offset as usize + 4096];
    let (recorded, _) = Suite::default()
        .crash(Fixture::Gpt, &workload(), false)
        .unwrap();
    let new = recorded
        .log
        .ops
        .iter()
        .rev()
        .find_map(|op| match op {
            DeviceOp::Write { offset: at, data } if *at == offset => Some(data),
            _ => None,
        })
        .unwrap();
    assert_ne!(new[..512], old[..512]);
    let differs = (512..4096).find(|&i| new[i] != old[i]);
    assert_eq!(differs, None, "block 0 changes past its first sector");
}

/// A control for the encrypted fixtures: a write of one of the workload's markers in
/// plaintext, planted before the first commit's flush, must show in the states that
/// hold it.
#[test]
fn plaintext_planted_on_an_encrypted_volume_is_caught() {
    let suite = Suite::default();
    let (mut recorded, reports) = suite.crash(Fixture::EncNew, &workload(), false).unwrap();
    assert!(reports.iter().all(|r| r.failed == 0), "{reports:?}");
    let marker = russet_opfuzz::crash::markers(&workload()).remove(0);
    let ops = &mut recorded.log.ops;
    let flush = ops
        .iter()
        .position(|op| matches!(op, DeviceOp::Flush))
        .unwrap();
    // The last block of the 40 MiB image is free in enc-new.
    let mut data = vec![0u8; 4096];
    data[100..100 + marker.len()].copy_from_slice(&marker);
    ops.insert(
        flush,
        DeviceOp::Write {
            offset: 40 * 1024 * 1024 - 4096,
            data,
        },
    );
    // The pieces after the first start one operation later in the log.
    for piece in recorded.pieces.iter_mut().skip(1) {
        piece.0 += 1;
    }
    let reports = suite.crash_replay(Fixture::EncNew, &recorded).unwrap();
    assert!(reports[0].plaintext > 0, "{reports:?}");
}

#[test]
fn every_state_of_a_preexisting_delete_is_before_or_after_its_commit() {
    // A clone original and a hard link's primary name go, the first synced through a
    // file the workload makes; the first commit also releases old main-queue entries.
    let ops = vec![
        Op::Unlink {
            path: "clones/original".into(),
        },
        Op::Create {
            path: "a".into(),
            mode: 0o644,
        },
        Op::Fsync { path: "a".into() },
        Op::Unlink {
            path: "links/a/file".into(),
        },
    ];
    let (recorded, reports) = Suite::default().crash(Fixture::Gpt, &ops, true).unwrap();
    assert!(recorded.delete);
    assert_eq!(recorded.pieces.len(), 2);
    for report in &reports {
        assert_eq!(report.failed, 0, "{:?}", report.first_failure);
        assert!(report.before > 0 && report.after > 0);
    }
}

/// A deleted file's blocks leave the main queue from F+2 and may be reused then, the
/// starting checkpoint's metadata stays pinned, and every block a commit writes was free
/// in the durable checkpoint before it: proved over the session's whole log.
#[test]
fn a_deleted_files_blocks_are_released_from_f_plus_two_and_reused_in_order() {
    let write = |path: &str, len| Op::Write {
        path: path.into(),
        offset: 0,
        len,
        seed: 7,
    };
    let create = |path: &str| Op::Create {
        path: path.into(),
        mode: 0o644,
    };
    let fsync = |path: &str| Op::Fsync { path: path.into() };
    // Commit F frees the sparse file's data; F+1 and F+2 make and fill new files.
    let ops = vec![
        Op::Unlink {
            path: "sparse/8m-hole".into(),
        },
        create("a"),
        fsync("a"),
        create("b"),
        write("b", 4096),
        fsync("b"),
        create("c"),
        write("c", 1 << 20),
        fsync("c"),
    ];
    let suite = Suite::default();
    let (recorded, reports) = suite.crash(Fixture::Gpt, &ops, true).unwrap();
    for report in &reports {
        assert_eq!(report.failed, 0, "{:?}", report.first_failure);
    }
    let order = suite.crash_release(Fixture::Gpt, &recorded).unwrap();
    assert!(order.breaches.is_empty(), "{:?}", order.breaches);
    assert!(order.commits >= 3 && order.released > 0, "{order:?}");
}

#[test]
fn every_state_of_a_compressed_rewrite_holds_the_original_or_the_ordinary_file() {
    // A fork-form file gets a byte appended and is synced; an inline-form file is cut.
    // Every crash state must read as the compressed original or the complete result.
    let ops = vec![
        Op::Write {
            path: "aa-zlib/text-200k".into(),
            offset: 204_800,
            len: 1,
            seed: 1,
        },
        Op::Fsync {
            path: "aa-zlib/text-200k".into(),
        },
        Op::Truncate {
            path: "aa-lzvn/text-3k".into(),
            size: 100,
        },
    ];
    let (recorded, reports) = Suite::default()
        .crash_overwrite(Fixture::Compressed, &ops)
        .unwrap();
    assert_eq!(recorded.pieces.len(), 2);
    for report in &reports {
        assert_eq!(report.failed, 0, "{:?}", report.first_failure);
        assert!(report.before > 0 && report.after > 0);
    }
}

#[test]
fn every_state_of_step_d_renames_links_and_attributes_is_before_or_after_a_commit() {
    // #85's changes to pre-existing objects: a link, then a rename over another file and
    // a large attribute replacing a small one, with a sync between.
    let ops = vec![
        Op::Link {
            from: "files/size-4097".into(),
            to: "links/c".into(),
        },
        Op::Fsync {
            path: "links/c".into(),
        },
        Op::Rename {
            from: "files/size-1".into(),
            to: "files/size-0".into(),
        },
        Op::Setxattr {
            path: "xattrs/small".into(),
            name: "user.small".into(),
            len: 5000,
            seed: 31,
        },
    ];
    let (recorded, reports) = Suite::default()
        .crash_with(Fixture::Gpt, &ops, russet_opfuzz::crash::Mode::Metadata)
        .unwrap();
    assert!(recorded.metadata);
    assert_eq!(recorded.pieces.len(), 2);
    for report in &reports {
        assert_eq!(report.failed, 0, "{:?}", report.first_failure);
        assert!(report.before > 0 && report.after > 0);
    }
}

#[test]
fn an_fsync_with_nothing_to_commit_binds_no_later_change() {
    // plain-cs's file already has these owners, so the chown changes nothing and the
    // fsync commits nothing; the write after it must still be free to land.
    let ops = vec![
        Op::Chown {
            path: "files/size-4097".into(),
            uid: Some(501),
            gid: Some(20),
        },
        Op::Fsync {
            path: "files/size-4097".into(),
        },
        Op::Write {
            path: "files/size-4097".into(),
            offset: 4095,
            len: 2,
            seed: 11,
        },
    ];
    let (recorded, reports) = Suite::default()
        .crash_with(Fixture::PlainCs, &ops, russet_opfuzz::crash::Mode::Metadata)
        .unwrap();
    assert_eq!(recorded.pieces.len(), 2);
    for report in &reports {
        assert_eq!(report.failed, 0, "{:?}", report.first_failure);
    }
}
