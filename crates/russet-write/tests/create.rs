//! Many creations committed through a read-write session on an image file, checked
//! against `russet_model`: a mixed batch of 1,000 in nested directories on a
//! case-insensitive and a case-sensitive fixture, and 5,000 files in one directory.
//!
//! Each test leaves its image and the model's manifest, `<test>.img` and
//! `<test>.manifest.json`, in `<target>/tmp/create/`, for `harness/create-batch.sh`,
//! which runs `russet verify`, `russet check` and the macOS checks on them.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic
)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use russet_core::check::Created;
use russet_core::ondisk::catalog::ROOT_DIR_INO_NUM;
use russet_core::{Container, FileDevice, InodeId, Volume, check};
use russet_model::{Model, Op, Step};
use russet_write::commit::{Session, rollback_path};
use russet_write::ops::{self, SessionCreated};

/// The time now, in nanoseconds: `fsck_apfs -W` fails a volume modified in the future.
fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_nanos() as u64
}
const ROOT: InodeId = InodeId(ROOT_DIR_INO_NUM);

/// A copy of fixture `template` at `<target>/tmp/create/<test>.img`, with the fixture's
/// model.
fn start(test: &str, template: &str) -> (PathBuf, Model) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("create");
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join(format!("{test}.img"));
    std::fs::copy(common::fixture(template), &image).unwrap();
    let _ = std::fs::remove_file(rollback_path(&image));
    let manifest = common::workspace().join(format!("fixtures/out/{template}.manifest.json"));
    let model = Model::from_manifest(&std::fs::read_to_string(manifest).unwrap(), Step::A).unwrap();
    (image, model)
}

/// Applies `ops`, all creations, to the model and through a session on `image`,
/// committing every `per_commit` and closing cleanly. Asserts that the writer and the
/// model agree on every result, and writes the model's manifest beside the image.
fn run(image: &Path, model: &mut Model, ops: &[Op], per_commit: usize) -> SessionCreated {
    let mut session = Session::open_image(image).unwrap();
    let mut ids: BTreeMap<String, InodeId> = BTreeMap::from([(String::new(), ROOT)]);
    let mut mine = SessionCreated::default();
    for chunk in ops.chunks(per_commit) {
        let now = now();
        let mut tx = session.begin().unwrap();
        let mut staged: Vec<Created> = Vec::new();
        for op in chunk {
            let path = op.path().unwrap();
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let parent = ids[parent];
            let result = match op {
                Op::Create { mode, .. } => {
                    ops::create(&mut tx, &mut staged, parent, name.as_bytes(), *mode, now)
                }
                Op::Mkdir { mode, .. } => {
                    ops::mkdir(&mut tx, &mut staged, parent, name.as_bytes(), *mode, now)
                }
                Op::Symlink { target, .. } => ops::symlink(
                    &mut tx,
                    &mut staged,
                    parent,
                    name.as_bytes(),
                    target.as_bytes(),
                    now,
                ),
                op => panic!("not a creation: {op}"),
            };
            let modelled = model.apply(op).map_err(|e| e.code());
            assert_eq!(
                result.as_ref().map(drop).map_err(|e| e.errno()),
                modelled,
                "{op}"
            );
            if let Ok(id) = result {
                ids.insert(path.to_owned(), id);
            }
        }
        let prepared = session.prepare(tx, now).unwrap();
        session.commit(prepared, &staged, &[]).unwrap();
        mine.extend(&staged);
    }
    session.close_clean().unwrap();
    drop(session);
    let _ = std::fs::remove_file(rollback_path(image));
    std::fs::write(image.with_extension("manifest.json"), model.to_manifest()).unwrap();
    mine
}

/// Opens `image` read-only and runs the full checker.
fn reopen(image: &Path) -> (Arc<Container>, Volume) {
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(image).unwrap())).unwrap());
    let report = check::full(&container, &[]);
    assert!(report.is_clean(), "{report:?}");
    let info = container.volumes().unwrap().remove(0);
    let volume = Volume::open(container.clone(), &info, None, None).unwrap();
    (container, volume)
}

/// 1,000 creations: 100 directories two levels deep, 700 files and 200 symlinks spread
/// over them, with names in both cases, in NFC and NFD, and of every length class.
fn batch() -> Vec<Op> {
    let mut ops = vec![Op::Mkdir {
        path: "batch".into(),
        mode: 0o755,
    }];
    let mut dirs = Vec::new();
    for i in 0..9 {
        let top = format!("batch/D{i}");
        dirs.push(top.clone());
        ops.push(Op::Mkdir {
            path: top.clone(),
            mode: 0o755,
        });
        for j in 0..10 {
            let sub = format!("{top}/sub-{j}");
            dirs.push(sub.clone());
            ops.push(Op::Mkdir {
                path: sub,
                mode: 0o700,
            });
        }
    }
    let names = |n: usize| match n % 7 {
        0 => format!("File-{n}.TXT"),
        1 => format!("caf\u{e9}-{n}"),
        2 => format!("cafe\u{301}-{n}"),
        3 => format!("\u{c4}rger-{n}"),
        4 => format!("{n}-{}", "x".repeat(200)),
        5 => format!("Stra\u{df}e-{n}"),
        _ => format!("plain-{n}"),
    };
    for n in 0..700 {
        ops.push(Op::Create {
            path: format!("{}/{}", dirs[n % dirs.len()], names(n)),
            mode: [0o644, 0o600, 0o755][n % 3],
        });
    }
    for n in 0..200 {
        ops.push(Op::Symlink {
            path: format!("{}/link-{n}", dirs[(n * 7) % dirs.len()]),
            target: format!("../{}", names(n)),
        });
    }
    assert_eq!(ops.len(), 1000);
    ops
}

fn a_mixed_batch_on(test: &str, template: &str) {
    let (image, mut model) = start(test, template);
    let ops = batch();
    let mine = run(&image, &mut model, &ops, 100);
    let (_, volume) = reopen(&image);
    let expected = model.entries();
    let created = expected
        .iter()
        .filter(|e| e.path.starts_with("batch"))
        .count();
    assert_eq!(created, 1000);
    for entry in &expected {
        let mut dir = ROOT;
        let mut found = None;
        for part in entry.path.split('/') {
            let e = volume.lookup(dir, part.as_bytes()).unwrap().unwrap();
            dir = e.id;
            found = Some(e);
        }
        if entry.path.starts_with("batch") {
            assert!(mine.contains(found.unwrap().id), "{}", entry.path);
        }
    }
}

#[test]
fn a_mixed_batch_of_1000_on_plain_ci() {
    a_mixed_batch_on("batch-plain-ci", "plain-ci");
}

#[test]
fn a_mixed_batch_of_1000_on_plain_cs_100() {
    a_mixed_batch_on("batch-plain-cs-100", "plain-cs-100");
}

#[test]
fn five_thousand_files_in_one_directory_split_the_catalog() {
    let (image, mut model) = start("bigdir", "plain-ci");
    let before = {
        let (_, volume) = reopen(&image);
        volume.catalog().root().info().unwrap().node_count.get()
    };
    let mut ops = vec![Op::Mkdir {
        path: "many".into(),
        mode: 0o755,
    }];
    ops.extend((0..5000).map(|n| Op::Create {
        path: format!("many/file-{n:05}"),
        mode: 0o644,
    }));
    run(&image, &mut model, &ops, 1000);
    let (_, volume) = reopen(&image);
    let after = volume.catalog().root().info().unwrap().node_count.get();
    assert!(
        after >= before + 20,
        "the catalog grew from {before} to {after} nodes"
    );
    let many = volume.lookup(ROOT, b"many").unwrap().unwrap().id;
    assert_eq!(volume.inode(many).unwrap().nlink, 5002);
    assert!(volume.lookup(many, b"file-04999").unwrap().is_some());
}
