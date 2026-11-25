//! Many creations committed through a read-write session on an image file, checked
//! against `russet_model`: a mixed batch of 1,000 in nested directories on a
//! case-insensitive and a case-sensitive fixture, 5,000 files in one directory,
//! and regular and sparse writes with aligned and unaligned requests.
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

use russet_core::catalog::{key_header, split_key};
use russet_core::check::Created;
use russet_core::ondisk::catalog::{
    FileExtentVal, InodeVal, ROOT_DIR_INO_NUM, TYPE_FILE_EXTENT, TYPE_INODE,
};
use russet_core::{Container, FileDevice, InodeId, Volume, check};
use russet_model::content::data;
use russet_model::{Model, Op, Step};
use russet_write::commit::{Session, rollback_path};
use russet_write::ops::{self, SessionCreated};
use zerocopy::FromBytes;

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

/// Applies `ops` to the model and through a session on `image`,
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
                Op::Write {
                    offset, len, seed, ..
                } => {
                    let inode = ids[path];
                    let bytes = data(*seed, *len);
                    ops::write(
                        &mut session,
                        &mut tx,
                        &mut staged,
                        inode,
                        *offset,
                        &bytes,
                        now,
                    )
                    .map(|count| {
                        assert_eq!(count, bytes.len());
                        inode
                    })
                }
                op => panic!("unexpected operation: {op}"),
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
    let device =
        russet_core::gpt::container_device(Arc::new(FileDevice::open(image).unwrap())).unwrap();
    let container = Arc::new(Container::open(device).unwrap());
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

const MIB: u64 = 1024 * 1024;

fn file_ops(path: &str, size: u64, chunk: u64) -> Vec<Op> {
    let mut ops = vec![Op::Create {
        path: path.into(),
        mode: 0o644,
    }];
    for offset in (0..size).step_by(chunk as usize) {
        ops.push(Op::Write {
            path: path.into(),
            offset,
            len: chunk.min(size - offset),
            seed: size ^ offset,
        });
    }
    ops
}

fn extents(volume: &Volume, id: InodeId) -> Vec<FileExtentVal> {
    let mut result = Vec::new();
    volume
        .catalog()
        .scan(&key_header(id.0, TYPE_FILE_EXTENT), |key, val, _| {
            if !matches!(split_key(key), Some((oid, TYPE_FILE_EXTENT, _)) if oid == id.0) {
                return Ok(false);
            }
            result.push(FileExtentVal::read_from_bytes(val).unwrap());
            Ok(true)
        })
        .unwrap();
    result
}

#[test]
fn writes_at_block_boundaries_and_across_holes() {
    let (image, mut model) = start("file-data", "plain-ci");
    let (_, original) = reopen(&image);
    let mut ops = Vec::new();
    let mut blocks = 0;
    for chunk in [MIB, 7001] {
        for size in [0u64, 1, 4095, 4096, 4097, MIB + 1] {
            ops.extend(file_ops(&format!("size-{size}-chunk-{chunk}"), size, chunk));
            blocks += size.div_ceil(4096);
        }
    }
    ops.extend(file_ops("write-sparse", 0, MIB));
    ops.push(Op::Write {
        path: "write-sparse".into(),
        offset: 8 * MIB,
        len: 1,
        seed: 42,
    });
    run(&image, &mut model, &ops, ops.len());
    let (_, volume) = reopen(&image);
    let id = volume.lookup(ROOT, b"write-sparse").unwrap().unwrap().id;
    let inode = volume.inode(id).unwrap();
    assert_eq!(inode.size, 8 * MIB + 1);
    assert_eq!(inode.sparse_bytes, 8 * MIB);
    assert_eq!(inode.allocated - inode.sparse_bytes, 4096);
    let spans = extents(&volume, id);
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].phys_block_num.get(), 0);
    assert_eq!(spans[0].len_and_flags.get(), 8 * MIB);
    assert_ne!(spans[1].phys_block_num.get(), 0);
    assert_eq!(
        volume.superblock().total_blocks_alloced.get()
            - original.superblock().total_blocks_alloced.get(),
        blocks + 1
    );
}

#[test]
fn rewrites_are_visible_and_enospc_keeps_the_fitting_writes() {
    let (image, _) = start("file-data-enospc", "plain-cs-100");
    let mut session = Session::open_image(&image).unwrap();
    let now = now();
    // Abandon a transaction after write-through, then use the same session to commit.
    let mut abandoned = session.begin().unwrap();
    let mut created = Vec::new();
    let id = ops::create(&mut abandoned, &mut created, ROOT, b"abandoned", 0o644, now).unwrap();
    ops::write(
        &mut session,
        &mut abandoned,
        &mut created,
        id,
        0,
        b"unreachable",
        now,
    )
    .unwrap();
    abandoned.abandon();

    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    let id = ops::create(&mut tx, &mut staged, ROOT, b"fills", 0o644, now).unwrap();
    assert_eq!(
        ops::write(&mut session, &mut tx, &mut staged, id, 4094, b"abcdef", now).unwrap(),
        6
    );
    assert_eq!(
        ops::write(&mut session, &mut tx, &mut staged, id, 4095, b"XY", now).unwrap(),
        2
    );
    assert_eq!(
        ops::write(&mut session, &mut tx, &mut staged, id, 77, b"", now).unwrap(),
        0
    );
    let mut read = [0xff; 8];
    assert_eq!(
        ops::read_staged(&session, &tx, id, 4092, &mut read).unwrap(),
        Some(8)
    );
    assert_eq!(&read, b"\0\0aXYdef");
    let bytes = data(42, MIB);
    let mut end = 4100;
    loop {
        match ops::write(&mut session, &mut tx, &mut staged, id, end, &bytes, now) {
            Ok(count) => {
                assert_eq!(count as u64, MIB);
                end += MIB;
            }
            Err(e) => {
                assert_eq!(e.errno(), libc::ENOSPC, "{e}");
                break;
            }
        }
    }
    assert!(end >= 4100 + MIB);
    assert_eq!(ops::staged_data(&tx, id).unwrap().size, end);
    let prepared = session.prepare(tx, now).unwrap();
    session.commit(prepared, &staged, &[]).unwrap();
    let mut tx = session.begin().unwrap();
    let patch = b"new block";
    assert_eq!(
        ops::write(&mut session, &mut tx, &mut [], id, 4096, patch, now).unwrap(),
        patch.len()
    );
    let prepared = session.prepare(tx, now).unwrap();
    session.commit(prepared, &[], &[]).unwrap();
    session.close_clean().unwrap();
    let (_, volume) = reopen(&image);
    assert!(volume.lookup(ROOT, b"abandoned").unwrap().is_none());
    assert_eq!(volume.inode(id).unwrap().size, end);
    let mut rewritten = [0xff; 18];
    assert_eq!(
        volume.read(id, 4092, &mut rewritten).unwrap(),
        rewritten.len()
    );
    assert_eq!(&rewritten[..13], b"\0\0aXnew block");
    assert_eq!(&rewritten[13..], &bytes[5..10]);
    let inode = volume
        .catalog()
        .get(&key_header(id.0, TYPE_INODE))
        .unwrap()
        .unwrap();
    let (inode, _) = InodeVal::ref_from_prefix(&inode).unwrap();
    assert_eq!(
        u64::from(inode.write_generation_counter.get()),
        1 + 3 + (end - 4100) / MIB
    );
}

#[test]
#[ignore = "needs the 400 MiB empty image made by harness/create-batch.sh"]
fn writes_200_mib_in_a_handful_of_extents() {
    let template = std::env::var_os("RUSSET_WRITE_LARGE_FIXTURE").unwrap();
    let device = Arc::new(FileDevice::open(Path::new(&template)).unwrap());
    let partition = russet_core::gpt::apfs_partition_range(device.as_ref()).unwrap();
    let container = Container::open(russet_core::gpt::container_device(device).unwrap()).unwrap();
    let info = container.volumes().unwrap().remove(0);
    let rule = if info.case_insensitive {
        russet_core::names::NameRule::CaseInsensitive
    } else {
        russet_core::names::NameRule::NormalizationInsensitive
    };
    for chunk in [MIB, 7001] {
        let test = format!("file-data-200m-{chunk}");
        let image = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("create")
            .join(format!("{test}.img"));
        std::fs::create_dir_all(image.parent().unwrap()).unwrap();
        std::fs::copy(&template, &image).unwrap();
        let _ = std::fs::remove_file(rollback_path(&image));
        let mut model = Model::new(rule, Step::A);
        model.header.image = test;
        model.header.container_offset = partition.as_ref().map_or(0, |part| part.start);
        model.header.volume.name.clone_from(&info.name);
        model.header.volume.uuid = russet_core::container::uuid_string(&info.uuid);
        model.header.volume.case_sensitive = !info.case_insensitive;
        let ops = file_ops("payload", 200 * MIB, chunk);
        run(&image, &mut model, &ops, ops.len());
        let (_, volume) = reopen(&image);
        let id = volume.lookup(ROOT, b"payload").unwrap().unwrap().id;
        let spans = extents(&volume, id);
        assert!(
            spans.len() <= 5,
            "{} extents for {chunk}-byte calls",
            spans.len()
        );
        eprintln!("{chunk}-byte calls: {} extents", spans.len());
    }
}
