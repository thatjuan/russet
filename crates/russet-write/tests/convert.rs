//! Rewriting the `compressed` fixture's files as ordinary ones on their first content
//! change (#86), with every codec and both storage forms.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use russet_core::ondisk::catalog::UF_COMPRESSED;
use russet_core::{Container, InodeId, Volume, check};
use russet_write::commit::{Session, rollback_path};
use russet_write::ops;

const ROOT: InodeId = InodeId(2);
const NOW: u64 = 1_795_600_000_000_000_000;

/// A copy of the fixture, removed with its rollback journal on drop.
struct Image(PathBuf);

impl Image {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("convert");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.img"));
        std::fs::copy(common::fixture("compressed"), &path).unwrap();
        let _ = std::fs::remove_file(rollback_path(&path));
        Self(path)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(rollback_path(&self.0));
        let _ = std::fs::remove_file(&self.0);
    }
}

fn volume(container: &Arc<Container>) -> Volume {
    Volume::open(
        container.clone(),
        &common::first_volume(container),
        None,
        None,
    )
    .unwrap()
}

fn resolve(volume: &Volume, path: &str) -> InodeId {
    path.split('/').fold(ROOT, |dir, name| {
        volume.lookup(dir, name.as_bytes()).unwrap().unwrap().id
    })
}

fn content(volume: &Volume, id: InodeId) -> Vec<u8> {
    let mut out = vec![0; usize::try_from(volume.inode(id).unwrap().size).unwrap()];
    assert_eq!(volume.read(id, 0, &mut out).unwrap(), out.len());
    out
}

/// The fixture's compressed files: every codec, inline and in a resource fork.
fn compressed_files() -> Vec<String> {
    let manifest = common::manifest("compressed");
    let files: Vec<String> = manifest["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| !e["decmpfs_type"].is_null())
        .map(|e| e["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(files.len(), 24);
    files
}

/// Applies `change` to `path` in a transaction of its own and commits it.
fn commit_change<D: russet_core::WritableDevice + 'static>(
    session: &mut Session<D>,
    id: InodeId,
    change: impl FnOnce(&mut Session<D>, &mut russet_write::txn::Txn),
) {
    // The fixture is 100 MiB, near the step A floor; these tests measure no floor.
    let mut tx = session.begin_with_floor(0).unwrap();
    change(session, &mut tx);
    assert!(!tx.is_empty(), "inode {id:?}");
    let prepared = session.prepare(tx, NOW).unwrap();
    session.commit(prepared, &[], &[]).unwrap();
}

#[test]
fn appending_a_byte_rewrites_each_compressed_file_as_an_ordinary_one() {
    let image = Image::new("append");
    let mut session = Session::open_image(&image.0).unwrap();
    let before = volume(session.committed());
    let mut expected = Vec::new();
    for path in compressed_files() {
        let id = resolve(&before, &path);
        let inode = before.inode(id).unwrap();
        assert!(inode.is_compressed(), "{path}");
        let mut bytes = content(&before, id);
        bytes.push(b'!');
        commit_change(&mut session, id, |session, tx| {
            let n = ops::write(session, tx, &mut [], id, inode.size, b"!", NOW).unwrap();
            assert_eq!(n, 1);
        });
        expected.push((path, id, bytes));
    }
    let after = volume(session.committed());
    for (path, id, bytes) in &expected {
        let inode = after.inode(*id).unwrap();
        assert!(!inode.is_compressed(), "{path}");
        assert_eq!(inode.bsd_flags & UF_COMPRESSED, 0, "{path}");
        // An ordinary file lists every attribute; neither compression one is left.
        let names = after.xattr_names(*id).unwrap();
        assert!(
            !names
                .iter()
                .any(|n| n == b"com.apple.decmpfs" || n == b"com.apple.ResourceFork"),
            "{path}: {names:?}"
        );
        assert_eq!(&content(&after, *id), bytes, "{path}");
    }
    let report = check::full(session.committed(), &[]);
    assert!(report.is_clean(), "{report:?}");
    session.close_clean().unwrap();
}

#[test]
fn an_empty_write_and_a_same_size_truncate_leave_the_file_compressed() {
    let image = Image::new("keep");
    let mut session = Session::open_image(&image.0).unwrap();
    let before = volume(session.committed());
    for path in ["aa-lzvn/text-3k", "aa-zlib/text-200k"] {
        let id = resolve(&before, path);
        let size = before.inode(id).unwrap().size;
        let mut tx = session.begin_with_floor(0).unwrap();
        assert_eq!(
            ops::write(&mut session, &mut tx, &mut [], id, size, b"", NOW).unwrap(),
            0
        );
        ops::truncate(&mut session, &mut tx, &mut [], id, size, NOW).unwrap();
        assert!(tx.is_empty(), "{path}");
        assert_eq!(ops::compressed_size(&tx, id).unwrap(), Some(size));
    }
}

#[test]
fn a_size_changing_truncate_rewrites_the_file_with_the_cut_or_grown_content() {
    let image = Image::new("truncate");
    let mut session = Session::open_image(&image.0).unwrap();
    let before = volume(session.committed());
    let cases = [
        ("aa-lzvn/text-200k", 1000u64),
        ("aa-zlib/text-3k", 5000),
        ("aa-lzfse/text-5m", 4097),
        ("aa-lzbitmap/text-3k", 0),
    ];
    let mut expected = Vec::new();
    for (path, size) in cases {
        let id = resolve(&before, path);
        let mut bytes = content(&before, id);
        bytes.resize(usize::try_from(size).unwrap(), 0);
        commit_change(&mut session, id, |session, tx| {
            ops::truncate(session, tx, &mut [], id, size, NOW).unwrap();
        });
        expected.push((path, id, bytes));
    }
    let after = volume(session.committed());
    for (path, id, bytes) in &expected {
        assert!(!after.inode(*id).unwrap().is_compressed(), "{path}");
        assert_eq!(&content(&after, *id), bytes, "{path}");
    }
    let report = check::full(session.committed(), &[]);
    assert!(report.is_clean(), "{report:?}");
}

#[test]
fn a_truncate_to_zero_leaves_an_empty_stream_without_decoding_and_takes_new_data() {
    let image = Image::new("zero");
    let mut session = Session::open_image(&image.0).unwrap();
    let before = volume(session.committed());
    let paths = ["aa-lzvn/text-3k", "aa-zlib/text-200k", "aa-lzfse/text-5m"];
    let ids: Vec<_> = paths.iter().map(|p| resolve(&before, p)).collect();
    for &id in &ids {
        commit_change(&mut session, id, |session, tx| {
            ops::truncate(session, tx, &mut [], id, 0, NOW).unwrap();
        });
    }
    let emptied = volume(session.committed());
    for (path, &id) in paths.iter().zip(&ids) {
        let inode = emptied.inode(id).unwrap();
        assert!(!inode.is_compressed(), "{path}");
        assert_eq!((inode.size, inode.allocated), (0, 0), "{path}");
        // As macOS leaves it: a stream of size 0 with no extents.
        let stream = inode.stream();
        assert_eq!((stream.id, stream.size), (id.0, 0), "{path}");
        assert!(emptied.map(stream, 0, 4096).unwrap().is_empty(), "{path}");
    }
    let report = check::full(session.committed(), &[]);
    assert!(report.is_clean(), "{report:?}");
    // Ordinary data written back to the emptied inodes, as macOS does after #160.
    for &id in &ids {
        commit_change(&mut session, id, |session, tx| {
            ops::write(session, tx, &mut [], id, 0, b"ordinary again", NOW).unwrap();
        });
    }
    let after = volume(session.committed());
    for &id in &ids {
        assert_eq!(content(&after, id), b"ordinary again");
    }
    let report = check::full(session.committed(), &[]);
    assert!(report.is_clean(), "{report:?}");
}
