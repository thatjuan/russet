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
/// commits. The mount then drops to read-only and later operations fail with
/// `EROFS`. A remount is writable until its first commit meets the bound again.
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
