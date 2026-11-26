use russet_damage::Fault;
use russet_model::Op;
use russet_opfuzz::{Case, Damage, Fixture, Outcome, Suite};

#[test]
fn content_is_checked_at_commit_and_after_reopening() {
    let suite = Suite::default();
    let mut case = Case {
        fixture: Fixture::Gpt,
        seed: 0,
        damage: None,
        plant: false,
        delete: false,
        overwrite: false,
        metadata: false,
        stored_owner: false,
        ops: vec![
            Op::Create {
                path: "payload".into(),
                mode: 0o600,
            },
            Op::Write {
                path: "payload".into(),
                offset: 4095,
                len: 4099,
                seed: 1,
            },
            Op::Write {
                path: "payload".into(),
                offset: 4096,
                len: 5,
                seed: 2,
            },
            Op::Fsync {
                path: "payload".into(),
            },
            Op::Remount,
            Op::Write {
                path: "payload".into(),
                offset: 16_384,
                len: 1,
                seed: 3,
            },
        ],
    };
    assert_eq!(suite.run(&case).unwrap(), Outcome::Passed);

    case.plant = true;
    let failure = suite.run(&case).unwrap_err();
    assert_eq!(failure.check, "commit");
    suite.minimize(&mut case, &failure);
    assert!(matches!(case.ops.as_slice(), [Op::Create { .. }]));
    assert_eq!(suite.run(&case).unwrap_err().check, failure.check);
}

#[test]
fn every_known_damaged_template_refuses_write_admission() {
    let suite = Suite::default();
    let mut case = Case {
        fixture: Fixture::PlainCs,
        seed: 42,
        damage: None,
        plant: false,
        delete: false,
        overwrite: false,
        metadata: false,
        stored_owner: false,
        ops: vec![Op::Create {
            path: "new-file".into(),
            mode: 0o600,
        }],
    };
    for damage in Fault::ALL
        .into_iter()
        .map(|f| Damage::Corpus(f.name().into()))
        .chain([Damage::Random])
    {
        case.damage = Some(damage);
        assert_eq!(
            suite.run(&case).unwrap(),
            Outcome::Refused,
            "{:?}",
            case.damage
        );
    }
}

/// One create per commit fills plain-cs's main queue (limit 3) after about 110
/// commits. The mount commits and goes read-only before a commit could meet the bound,
/// losing nothing; later changes fail with `EROFS` and an fsync succeeds. A remount
/// finds no room either and mounts read-only.
#[test]
fn the_main_queue_bound_drops_the_mount_to_read_only() {
    let suite = Suite::default();
    let create = |i: usize| Op::Create {
        path: format!("q-{i:04}"),
        mode: 0o644,
    };
    let mut ops: Vec<_> = (0..120).flat_map(|i| [create(i), Op::Commit]).collect();
    ops.extend([
        create(120),
        Op::Remount,
        create(121),
        Op::Fsync {
            path: "q-0000".into(),
        },
        create(122),
    ]);
    let case = Case {
        fixture: Fixture::PlainCs,
        seed: 0,
        damage: None,
        plant: false,
        delete: false,
        overwrite: false,
        metadata: false,
        stored_owner: false,
        ops,
    };
    assert_eq!(suite.run(&case).unwrap(), Outcome::Bounded);
}

/// Most allocated blocks hold file data, which admission does not read, so the
/// writer commits on such images. It must leave every originally allocated block as
/// it was, which `run` checks.
#[test]
fn a_flipped_allocated_block_leaves_original_blocks_alone() {
    let suite = Suite::default();
    let outcomes: Vec<_> = (0..16)
        .map(|seed| {
            let case = Case {
                fixture: Fixture::PlainCs,
                seed,
                damage: Some(Damage::Block),
                plant: false,
                delete: false,
                overwrite: false,
                metadata: false,
                stored_owner: false,
                ops: vec![
                    Op::Create {
                        path: "new-file".into(),
                        mode: 0o600,
                    },
                    Op::Write {
                        path: "new-file".into(),
                        offset: 0,
                        len: 20_000,
                        seed,
                    },
                    Op::Commit,
                ],
            };
            suite.run(&case).unwrap()
        })
        .collect();
    assert!(outcomes.contains(&Outcome::Passed), "{outcomes:?}");
}

/// Runs `lines`, one operation each, on `fixture`; every errno and every commit is
/// compared with the model.
fn passes(fixture: Fixture, lines: &[&str]) {
    let ops = lines.iter().map(|line| Op::parse(line).unwrap()).collect();
    let case = Case {
        fixture,
        seed: 0,
        damage: None,
        plant: false,
        delete: false,
        overwrite: false,
        metadata: false,
        stored_owner: false,
        ops,
    };
    assert_eq!(Suite::default().run(&case).unwrap(), Outcome::Passed);
}

/// Rename over a file and remove one, each while the other side is pending and once
/// it is committed, and remove what a rename left.
#[test]
fn rename_over_and_removal_of_pending_and_committed_files() {
    passes(
        Fixture::Gpt,
        &[
            r#"{"op":"create","path":"a","mode":420}"#,
            r#"{"op":"create","path":"b","mode":420}"#,
            r#"{"op":"write","path":"a","offset":0,"len":5000,"seed":1}"#,
            r#"{"op":"rename","from":"a","to":"b"}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"create","path":"c","mode":420}"#,
            r#"{"op":"rename","from":"c","to":"b"}"#,
            r#"{"op":"mkdir","path":"d","mode":493}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"rename","from":"b","to":"d/b"}"#,
            r#"{"op":"unlink","path":"d/b"}"#,
            r#"{"op":"rmdir","path":"d"}"#,
            r#"{"op":"create","path":"e","mode":420}"#,
            r#"{"op":"unlink","path":"e"}"#,
            r#"{"op":"commit"}"#,
        ],
    );
}

/// Rewrites of committed data that start and end inside blocks, and truncation that
/// cuts inside a block and regrows through holes.
#[test]
fn unaligned_rewrites_and_truncation_through_holes() {
    passes(
        Fixture::Gpt,
        &[
            r#"{"op":"create","path":"f","mode":420}"#,
            r#"{"op":"write","path":"f","offset":0,"len":12288,"seed":1}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"write","path":"f","offset":4095,"len":2,"seed":2}"#,
            r#"{"op":"write","path":"f","offset":6000,"len":5000,"seed":3}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"write","path":"f","offset":1,"len":1,"seed":4}"#,
            r#"{"op":"truncate","path":"f","size":5000}"#,
            r#"{"op":"truncate","path":"f","size":40000}"#,
            r#"{"op":"write","path":"f","offset":30000,"len":10,"seed":5}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"truncate","path":"f","size":0}"#,
            r#"{"op":"truncate","path":"f","size":8193}"#,
            r#"{"op":"write","path":"f","offset":8192,"len":1,"seed":6}"#,
        ],
    );
}

/// Attribute values at the embedded limit and past it, removal of a missing one, and
/// attributes on a symlink and on a file the mount did not create.
#[test]
fn attribute_limits_and_refusals() {
    passes(
        Fixture::Gpt,
        &[
            r#"{"op":"create","path":"f","mode":420}"#,
            r#"{"op":"setxattr","path":"f","name":"user.a","len":3804,"seed":1}"#,
            r#"{"op":"setxattr","path":"f","name":"user.b","len":3805,"seed":2}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"setxattr","path":"f","name":"user.a","len":3804,"seed":3}"#,
            r#"{"op":"removexattr","path":"f","name":"user.c"}"#,
            r#"{"op":"removexattr","path":"f","name":"user.a"}"#,
            r#"{"op":"symlink","path":"l","target":"f"}"#,
            r#"{"op":"setxattr","path":"l","name":"user.a","len":1,"seed":4}"#,
            r#"{"op":"setxattr","path":"bigdir/f0000","name":"user.a","len":1,"seed":5}"#,
        ],
    );
}

/// After a remount everything is pre-existing: changes to what the last mount
/// created are refused, and descriptors it held are gone.
#[test]
fn a_remount_refuses_what_the_last_mount_created() {
    passes(
        Fixture::Gpt,
        &[
            r#"{"op":"create","path":"f","mode":420}"#,
            r#"{"op":"mkdir","path":"d","mode":493}"#,
            r#"{"op":"open","path":"f"}"#,
            r#"{"op":"remount"}"#,
            r#"{"op":"write","path":"f","offset":0,"len":1,"seed":1}"#,
            r#"{"op":"truncate","path":"f","size":0}"#,
            r#"{"op":"chmod","path":"f","mode":384}"#,
            r#"{"op":"rename","from":"f","to":"g"}"#,
            r#"{"op":"unlink","path":"f"}"#,
            r#"{"op":"rmdir","path":"d"}"#,
            r#"{"op":"close","handle":0}"#,
            r#"{"op":"create","path":"d/g","mode":420}"#,
        ],
    );
}

/// A file unlinked or renamed over while open stays in the private directory until
/// its last close, or the unmount, reclaims it.
#[test]
fn open_files_outlive_unlink_and_rename_over() {
    passes(
        Fixture::Gpt,
        &[
            r#"{"op":"create","path":"a","mode":420}"#,
            r#"{"op":"write","path":"a","offset":0,"len":9000,"seed":1}"#,
            r#"{"op":"open","path":"a"}"#,
            r#"{"op":"open","path":"a"}"#,
            r#"{"op":"unlink","path":"a"}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"close","handle":0}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"close","handle":1}"#,
            r#"{"op":"commit"}"#,
            r#"{"op":"create","path":"b","mode":420}"#,
            r#"{"op":"create","path":"c","mode":420}"#,
            r#"{"op":"open","path":"b"}"#,
            r#"{"op":"rename","from":"c","to":"b"}"#,
            r#"{"op":"create","path":"d","mode":420}"#,
            r#"{"op":"open","path":"d"}"#,
            r#"{"op":"unlink","path":"d"}"#,
            r#"{"op":"remount"}"#,
            r#"{"op":"close","handle":2}"#,
        ],
    );
}

/// Step D cases draw chown and set-group-ID chmod. Verify stored ownership and
/// inheritance in the images the writer produces.
#[test]
fn step_d_cases_chown_in_both_owner_modes() {
    let suite = Suite::default();
    let cases: Vec<_> = (0..64)
        .map(|seed| {
            suite
                .generate_metadata(seed, Fixture::PlainCs, 24, false)
                .unwrap()
        })
        .collect();
    let chowns = |case: &Case| {
        case.ops
            .iter()
            .filter(|op| matches!(op, Op::Chown { .. }))
            .count()
    };
    for stored in [false, true] {
        assert!(
            cases
                .iter()
                .any(|c| c.stored_owner == stored && chowns(c) > 0),
            "no chown with stored_owner {stored}"
        );
    }
    assert!(cases.iter().any(|case| {
        case.ops
            .iter()
            .any(|op| matches!(op, Op::Chmod { mode: 0o2755, .. }))
    }));
    let mut case = cases.into_iter().find(|c| c.stored_owner).unwrap();
    case.ops = vec![
        Op::Chown {
            path: "files/size-1".into(),
            uid: Some(501),
            gid: None,
        },
        Op::Chown {
            path: "empty".into(),
            uid: None,
            gid: Some(12345),
        },
        Op::Chmod {
            path: "empty".into(),
            mode: 0o2755,
        },
        Op::Mkdir {
            path: "empty/sub".into(),
            mode: 0o755,
        },
        Op::Create {
            path: "empty/sub/file".into(),
            mode: 0o644,
        },
        Op::Commit,
        Op::Remount,
    ];
    for stored in [false, true] {
        case.stored_owner = stored;
        assert_eq!(suite.run(&case).unwrap(), Outcome::Passed);
    }
}
