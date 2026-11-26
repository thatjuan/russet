//! The model against the fixture manifests, and the generator against the model.

use std::collections::BTreeMap;
use std::path::Path;

use russet_core::names::NameRule;
use russet_model::ops::{generate, generate_from, generate_sweep};
use russet_model::{Errno, Model, Op, Step};

fn manifests() -> Vec<(String, String)> {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/out");
    let mut found: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".manifest.json"))
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(&p).unwrap())
        })
        .collect();
    found.sort();
    assert!(found.len() >= 9, "{found:?}");
    found
}

/// Asserts two manifests are the same text, naming the first line that differs.
fn same(have: &str, want: &str, what: &str) {
    if let Some((h, w)) = have.lines().zip(want.lines()).find(|(h, w)| h != w) {
        panic!("{what}: first difference:\n{h}\n{w}");
    }
    assert_eq!(have.lines().count(), want.lines().count(), "{what}");
    assert!(have == want, "{what}: line endings differ");
}

#[test]
fn every_fixture_manifest_round_trips_byte_for_byte() {
    for (name, text) in manifests() {
        let model = Model::from_manifest(&text, Step::A).unwrap();
        same(&model.to_manifest(), &text, &name);
    }
}

#[test]
fn the_same_seed_gives_the_same_sequence() {
    let lines = |seed| {
        generate(seed, Step::D, 500)
            .iter()
            .map(Op::to_line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(lines(42), lines(42));
    assert_ne!(lines(42), lines(43));
    // Pinned, so a change in the generator or a platform difference shows: the Mac and
    // spider must both give this.
    let digest = russet_model::content::sha256_hex(lines(42).as_bytes());
    assert_eq!(
        digest,
        "af389ee96fed209c30b3fb103a9f4ccd3792490e6bc7f2954cc2ee07a6b25914"
    );
}

/// Applies `ops` to `model`, checking each line parses back to its op, and counts the
/// results.
fn run(model: &mut Model, ops: &[Op]) -> BTreeMap<String, usize> {
    let mut results = BTreeMap::new();
    for op in ops {
        assert_eq!(&Op::parse(&op.to_line()).unwrap(), op);
        let result = match model.apply(op) {
            Ok(()) => "ok".to_owned(),
            Err(errno) => format!("{errno:?}"),
        };
        *results.entry(result).or_default() += 1;
    }
    // The state is one a manifest can hold, and reads back to itself.
    let text = model.to_manifest();
    let again = Model::from_manifest(&text, model.step()).unwrap();
    same(&again.to_manifest(), &text, "a generated state");
    results
}

#[test]
fn generated_sequences_apply_without_panicking() {
    let mut total: BTreeMap<String, usize> = BTreeMap::new();
    for step in [Step::A, Step::B, Step::C, Step::D] {
        for seed in 0..25 {
            let mut model = Model::new(NameRule::CaseInsensitive, step);
            for (k, n) in run(&mut model, &generate(seed, step, 200)) {
                *total.entry(k).or_default() += n;
            }
        }
    }
    let (_, plain) = manifests()
        .into_iter()
        .find(|(n, _)| n == "plain-cs.manifest.json")
        .unwrap();
    for step in [Step::A, Step::C, Step::D] {
        let start = Model::from_manifest(&plain, step).unwrap();
        for seed in 0..5 {
            let mut model = start.clone();
            run(&mut model, &generate_from(&start, seed, 200));
        }
    }
    // The generator reaches success and the boundaries' errors alike.
    for result in [
        "ok",
        "EEXIST",
        "ENAMETOOLONG",
        "EPERM",
        "E2BIG",
        "ENOTEMPTY",
    ] {
        assert!(
            total.get(result).copied().unwrap_or(0) > 0,
            "no {result}: {total:?}"
        );
    }
}

/// Applies `line`s (ops as text) and returns each result.
fn apply_all(model: &mut Model, ops: &[&str]) -> Vec<Result<(), Errno>> {
    ops.iter()
        .map(|line| model.apply(&Op::parse(line).unwrap()))
        .collect()
}

#[test]
fn names_collide_by_the_volumes_rule() {
    let ops = [
        r#"{"op":"create","path":"Café","mode":420}"#,
        r#"{"op":"create","path":"café","mode":420}"#,
    ];
    let mut ci = Model::new(NameRule::CaseInsensitive, Step::A);
    assert_eq!(apply_all(&mut ci, &ops), [Ok(()), Err(Errno::EEXIST)]);
    let mut cs = Model::new(NameRule::NormalizationInsensitive, Step::A);
    assert_eq!(apply_all(&mut cs, &ops), [Ok(()), Ok(())]);
    let long = format!(
        r#"{{"op":"mkdir","path":"{}","mode":493}}"#,
        "n".repeat(256)
    );
    assert_eq!(apply_all(&mut cs, &[&long]), [Err(Errno::ENAMETOOLONG)]);
}

/// Linux refuses a target of PATH_MAX bytes before it looks up the new path, and the
/// filesystem refuses one that does not fit an embedded attribute after the lookup,
/// including when it supports streams for ordinary attributes.
#[test]
fn a_symlink_target_is_checked_in_the_order_linux_checks_it() {
    let symlink = |path: &str, len: usize| Op::Symlink {
        path: path.into(),
        target: "t".repeat(len),
    };
    for step in [Step::A, Step::D] {
        let mut m = Model::new(NameRule::CaseInsensitive, step);
        m.apply(&Op::Create {
            path: "f".into(),
            mode: 0o644,
        })
        .unwrap();
        let results: Vec<_> = [
            symlink("missing/l", 4096),
            symlink("missing/l", 4095),
            symlink("f", 4095),
            symlink("l", 4095),
            symlink("l", 3804),
            symlink("l", 3803),
            symlink("m", 1024),
        ]
        .iter()
        .map(|op| m.apply(op))
        .collect();
        assert_eq!(
            results,
            [
                Err(Errno::ENAMETOOLONG),
                Err(Errno::ENOENT),
                Err(Errno::EEXIST),
                Err(Errno::ENAMETOOLONG),
                Err(Errno::ENAMETOOLONG),
                Ok(()),
                Ok(()),
            ]
        );
    }
}

/// Descriptors number from 0 in the order they open, outlive their file's name and
/// close at a remount.
#[test]
fn descriptors_outlive_their_names_until_a_remount() {
    let mut m = Model::new(NameRule::CaseInsensitive, Step::A);
    let ops = [
        r#"{"op":"create","path":"f","mode":420}"#,
        r#"{"op":"symlink","path":"l","target":"f"}"#,
        r#"{"op":"open","path":"f"}"#,
        r#"{"op":"open","path":"l"}"#,
        r#"{"op":"unlink","path":"f"}"#,
        r#"{"op":"close","handle":0}"#,
        r#"{"op":"close","handle":0}"#,
        r#"{"op":"create","path":"g","mode":420}"#,
        r#"{"op":"open","path":"g"}"#,
        r#"{"op":"remount"}"#,
        r#"{"op":"close","handle":1}"#,
    ];
    assert_eq!(
        apply_all(&mut m, &ops),
        [
            Ok(()),
            Ok(()),
            Ok(()),
            Err(Errno::ELOOP),
            Ok(()),
            Ok(()),
            Err(Errno::EBADF),
            Ok(()),
            Ok(()),
            Ok(()),
            Err(Errno::EBADF),
        ]
    );
}

#[test]
fn step_a_changes_only_what_the_session_created() {
    let mut m = Model::new(NameRule::CaseInsensitive, Step::A);
    let setup = [
        r#"{"op":"mkdir","path":"d","mode":493}"#,
        r#"{"op":"create","path":"d/f","mode":420}"#,
        r#"{"op":"write","path":"d/f","offset":4095,"len":2,"seed":1}"#,
        r#"{"op":"remount"}"#,
    ];
    assert!(apply_all(&mut m, &setup).iter().all(Result::is_ok));
    let after = [
        r#"{"op":"write","path":"d/f","offset":0,"len":1,"seed":2}"#,
        r#"{"op":"unlink","path":"d/f"}"#,
        r#"{"op":"rename","from":"d/f","to":"g"}"#,
        r#"{"op":"create","path":"d/new","mode":420}"#,
        r#"{"op":"rename","from":"d/new","to":"d/f"}"#,
        r#"{"op":"rename","from":"d/new","to":"newer"}"#,
        r#"{"op":"setxattr","path":"newer","name":"user.a","len":3805,"seed":3}"#,
        r#"{"op":"rmdir","path":"d"}"#,
        r#"{"op":"link","from":"newer","to":"l"}"#,
    ];
    use Errno::*;
    assert_eq!(
        apply_all(&mut m, &after),
        [
            Err(EPERM),
            Err(EPERM),
            Err(EPERM),
            Ok(()),
            Err(EPERM),
            Ok(()),
            Err(E2BIG),
            Err(EPERM),
            Err(EPERM)
        ]
    );
    let f = m.resolve("d/f").unwrap();
    assert_eq!(m.node(f).unwrap().kind, {
        let mut c = russet_model::content::Content::empty();
        c.changes.push(russet_model::content::Change::Write {
            offset: 4095,
            len: 2,
            seed: 1,
        });
        russet_model::Kind::File(c)
    });
}

#[test]
fn rename_follows_posix() {
    let mut m = Model::new(NameRule::CaseInsensitive, Step::D);
    let ops = [
        r#"{"op":"mkdir","path":"a","mode":493}"#,
        r#"{"op":"mkdir","path":"a/b","mode":493}"#,
        r#"{"op":"create","path":"f","mode":420}"#,
        r#"{"op":"rename","from":"a","to":"a/b/c"}"#,
        r#"{"op":"rename","from":"f","to":"a"}"#,
        r#"{"op":"rename","from":"a/b","to":"f"}"#,
        r#"{"op":"rename","from":"a/b","to":"A/B"}"#,
        r#"{"op":"mkdir","path":"e","mode":493}"#,
        r#"{"op":"rename","from":"e","to":"a"}"#,
        r#"{"op":"rename","from":"a","to":"e"}"#,
        r#"{"op":"rmdir","path":"a"}"#,
    ];
    use Errno::*;
    assert_eq!(
        apply_all(&mut m, &ops),
        [
            Ok(()),
            Ok(()),
            Ok(()),
            Err(EINVAL),
            Err(EISDIR),
            Err(ENOTDIR),
            Ok(()),
            Ok(()),
            Err(ENOTEMPTY),
            Ok(()),
            Err(ENOENT)
        ]
    );
    let paths: Vec<_> = m.paths().into_iter().map(|(p, _)| p).collect();
    assert_eq!(paths, ["e", "e/b", "f"]);
}

#[test]
fn step_c_deletes_a_preexisting_fifo() {
    let (_, plain) = manifests()
        .into_iter()
        .find(|(n, _)| n == "plain-cs.manifest.json")
        .unwrap();
    let unlink = [r#"{"op":"unlink","path":"special/fifo"}"#];
    let mut before = Model::from_manifest(&plain, Step::B).unwrap();
    assert_eq!(apply_all(&mut before, &unlink), [Err(Errno::EPERM)]);
    let start = Model::from_manifest(&plain, Step::C).unwrap();
    let mut model = start.clone();
    assert_eq!(apply_all(&mut model, &unlink), [Ok(())]);
    assert!(model.resolve("special/fifo").is_err());

    // The generator reaches the delete in step C sequences of the opfuzz length.
    let deleted = (0..100)
        .filter(|&seed| {
            let mut model = start.clone();
            generate_from(&start, seed, 24).iter().any(|op| {
                let fifo = matches!(op, Op::Unlink { path } if path == "special/fifo");
                model.apply(op).is_ok() && fifo
            })
        })
        .count();
    assert!(deleted > 0);
}

#[test]
fn a_sweep_deletes_most_of_the_largest_directory_before_its_sequence() {
    let (_, plain) = manifests()
        .into_iter()
        .find(|(n, _)| n == "plain-cs.manifest.json")
        .unwrap();
    let start = Model::from_manifest(&plain, Step::C).unwrap();
    let bigdir = start.resolve("bigdir").unwrap();
    let Some(russet_model::Kind::Dir(entries)) = start.node(bigdir).map(|n| &n.kind) else {
        panic!("bigdir is a directory");
    };
    let files = entries.len();
    for seed in 0..4 {
        let ops = generate_sweep(&start, seed, 24, &[russet_model::ops::Operation::Create]);
        let unlinks = ops.iter().take_while(|op| !matches!(op, Op::Create { .. }));
        let deleted: Vec<_> = unlinks
            .filter(|op| matches!(op, Op::Unlink { .. }))
            .collect();
        assert!(deleted.len() >= files / 2 && deleted.len() <= files);
        // A commit after each hundred, and the sequence after the sweep.
        let commits = ops.iter().filter(|op| matches!(op, Op::Commit)).count();
        assert_eq!(commits, deleted.len().div_ceil(100));
        assert_eq!(ops.len(), deleted.len() + commits + 24);
        let mut model = start.clone();
        assert!(apply_all_ops(&mut model, &ops[..deleted.len() + commits]));
    }
}

/// Whether every op applies.
fn apply_all_ops(model: &mut Model, ops: &[Op]) -> bool {
    ops.iter().all(|op| model.apply(op).is_ok())
}

#[test]
fn step_c_truncates_a_compressed_file_to_zero_and_refuses_other_changes() {
    let (_, compressed) = manifests()
        .into_iter()
        .find(|(n, _)| n == "compressed.manifest.json")
        .unwrap();
    let mut model = Model::from_manifest(&compressed, Step::C).unwrap();
    let ops = [
        r#"{"op":"truncate","path":"aa-zlib/text-3k","size":5}"#,
        r#"{"op":"write","path":"aa-zlib/text-3k","offset":0,"len":1,"seed":1}"#,
        r#"{"op":"truncate","path":"aa-zlib/text-3k","size":0}"#,
        r#"{"op":"truncate","path":"ditto/text-3k","size":0}"#,
    ];
    use Errno::*;
    // ditto/text-3k is not compressed, so it is an ordinary pre-existing file.
    assert_eq!(
        apply_all(&mut model, &ops),
        [Err(EPERM), Err(EPERM), Ok(()), Err(EPERM)]
    );
    let id = model.resolve("aa-zlib/text-3k").unwrap();
    let node = model.node(id).unwrap();
    assert_eq!(node.flags & 0x20, 0);
    assert!(matches!(&node.kind, russet_model::Kind::File(c) if c.size() == 0));
}

/// chown as the mount does it: by default the ids stay and only Linux's set-id rule acts;
/// with stored owners the ids given go in. Before step D only what the session made.
#[test]
fn chown_follows_the_owner_mode_and_linuxs_set_id_rule() {
    let ops = [
        r#"{"op":"create","path":"f","mode":3565}"#,
        r#"{"op":"mkdir","path":"d","mode":1517}"#,
        r#"{"op":"chown","path":"f","uid":501,"gid":null}"#,
        r#"{"op":"chown","path":"d","uid":null,"gid":20}"#,
        r#"{"op":"chown","path":"missing","uid":0,"gid":0}"#,
        r#"{"op":"mkdir","path":"d/sub","mode":493}"#,
        r#"{"op":"create","path":"d/sub/file","mode":420}"#,
        r#"{"op":"symlink","path":"d/link","target":"sub/file"}"#,
        r#"{"op":"mknod","path":"d/fifo","kind":"fifo","mode":420}"#,
    ];
    let owners = |m: &Model, path: &str| {
        let node = m.node(m.resolve(path).unwrap()).unwrap();
        (node.mode, node.uid, node.gid)
    };
    for stores in [false, true] {
        let mut m = Model::new(NameRule::CaseInsensitive, Step::D);
        m.set_stores_owner(stores);
        let results = apply_all(&mut m, &ops);
        assert_eq!(results[4], Err(Errno::ENOENT));
        assert!(results[..4].iter().chain(&results[5..]).all(Result::is_ok));
        // 06755: set-user-ID always goes, set-group-ID with group execute; a directory
        // keeps both.
        let (f, d) = (owners(&m, "f"), owners(&m, "d"));
        if stores {
            assert_eq!((f, d), ((0o755, 501, 99), (0o2755, 99, 20)));
        } else {
            assert_eq!((f, d), ((0o755, 99, 99), (0o2755, 99, 99)));
        }
        let gid = if stores { 20 } else { 99 };
        assert_eq!(owners(&m, "d/sub"), (0o2755, 99, gid));
        for path in ["d/sub/file", "d/fifo"] {
            assert_eq!(owners(&m, path), (0o644, 99, gid));
        }
        assert_eq!(owners(&m, "d/link"), (0o755, 99, gid));
    }
    let mut m = Model::new(NameRule::CaseInsensitive, Step::A);
    m.set_stores_owner(true);
    apply_all(&mut m, &[r#"{"op":"create","path":"f","mode":420}"#]);
    apply_all(&mut m, &[r#"{"op":"remount"}"#]);
    let refused = apply_all(&mut m, &[r#"{"op":"chown","path":"f","uid":0,"gid":0}"#]);
    assert_eq!(refused, [Err(Errno::EPERM)]);
}

/// mknod makes FIFOs, sockets and devices on an encrypted volume as on a plain one, after
/// the checks of its name and device number.
#[test]
fn mknod_works_alike_on_plain_and_encrypted_volumes() {
    let ops = [
        r#"{"op":"mknod","path":"p","kind":"fifo","mode":420}"#,
        r#"{"op":"mknod","path":"p","kind":"socket","mode":420}"#,
        r#"{"op":"mknod","path":"c","kind":"chardev","mode":420,"major":256,"minor":0}"#,
        r#"{"op":"mknod","path":"b","kind":"blockdev","mode":420,"major":1,"minor":5}"#,
    ];
    for encrypted in [false, true] {
        let mut m = Model::new(NameRule::CaseInsensitive, Step::D);
        m.header.volume.encrypted = encrypted;
        assert_eq!(
            apply_all(&mut m, &ops),
            [Ok(()), Err(Errno::EEXIST), Err(Errno::EINVAL), Ok(())],
            "encrypted: {encrypted}"
        );
    }
}

/// Replacing renames transfer UF_TRACKED for files and directories. When both files
/// carry ids and the target has another name, both keep the flag.
#[test]
fn a_replacing_rename_moves_the_document_id_flag_as_macos_does() {
    const UF_TRACKED: u32 = 0x40;
    let mut m = Model::new(NameRule::Exact, Step::D);
    let mut setup = vec![
        r#"{"op":"mkdir","path":"d","mode":493}"#.to_owned(),
        r#"{"op":"mkdir","path":"tracked","mode":493}"#.to_owned(),
        r#"{"op":"mkdir","path":"plain","mode":493}"#.to_owned(),
        r#"{"op":"mkdir","path":"replacement","mode":493}"#.to_owned(),
    ];
    for f in ["a", "b", "c", "t", "u", "v", "w", "x"] {
        setup.push(format!(r#"{{"op":"create","path":"d/{f}","mode":420}}"#));
    }
    setup.push(r#"{"op":"link","from":"d/v","to":"d/v2"}"#.to_owned());
    setup.push(r#"{"op":"link","from":"d/x","to":"d/x2"}"#.to_owned());
    let setup: Vec<&str> = setup.iter().map(String::as_str).collect();
    assert!(apply_all(&mut m, &setup).iter().all(Result::is_ok));
    // Track some, as chflags UF_TRACKED on macOS would, through a manifest, whose inode
    // numbers keep each pair of links one node.
    let mut doc: serde_json::Value = serde_json::from_str(&m.to_manifest()).unwrap();
    let mut inodes = BTreeMap::new();
    for entry in doc["entries"].as_array_mut().unwrap() {
        let path = entry["path"].as_str().unwrap().to_owned();
        let next = 100 + inodes.len() as u64;
        let inode = *inodes
            .entry(path.strip_suffix('2').unwrap_or(&path).to_owned())
            .or_insert(next);
        entry["inode"] = inode.into();
        if ["d/t", "d/u", "d/v", "d/v2", "d/w", "d/x", "d/x2", "tracked"]
            .contains(&entry["path"].as_str().unwrap())
        {
            entry["flags"] = UF_TRACKED.into();
        }
    }
    let mut m = Model::from_manifest(&doc.to_string(), Step::D).unwrap();
    let ops = [
        r#"{"op":"rename","from":"d/a","to":"d/t"}"#,
        r#"{"op":"rename","from":"d/u","to":"d/b"}"#,
        r#"{"op":"rename","from":"d/c","to":"d/v"}"#,
        r#"{"op":"rename","from":"tracked","to":"plain"}"#,
        r#"{"op":"rename","from":"d/w","to":"d/x"}"#,
    ];
    assert_eq!(apply_all(&mut m, &ops), [Ok(()); 5]);
    let flags = |m: &Model, p: &str| m.node(m.resolve(p).unwrap()).unwrap().flags;
    assert_eq!(flags(&m, "d/t"), UF_TRACKED, "the source takes the id");
    assert_eq!(flags(&m, "d/b"), UF_TRACKED, "the source keeps its own");
    assert_eq!(
        flags(&m, "d/v"),
        UF_TRACKED,
        "the source takes a linked target's id"
    );
    assert_eq!(flags(&m, "d/v2"), 0, "which the target gives up");
    assert_eq!(flags(&m, "d/x"), UF_TRACKED);
    assert_eq!(flags(&m, "d/x2"), UF_TRACKED);
    assert_eq!(flags(&m, "plain"), UF_TRACKED);
    let replacement = m.resolve("replacement").unwrap();
    let replace = [r#"{"op":"rename","from":"replacement","to":"plain"}"#];
    assert_eq!(apply_all(&mut m, &replace), [Ok(())]);
    assert_eq!(m.resolve("plain").unwrap(), replacement);
    assert_eq!(flags(&m, "plain"), UF_TRACKED);
}
