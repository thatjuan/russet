//! Applies russet's own create, mkdir and symlink, its unlink of each special file and
//! its append to and truncate to zero of compressed files,
//! to the baselines `harness/census.sh` leaves, so that `harness/census-russet.sh` can compare russet's census of each with
//! macOS's. Ignored unless `RUSSET_CENSUS` names the census results
//! (`target/harness/census`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use russet_core::{Container, FileDevice, Volume};
use russet_write::commit::{Session, rollback_path};
use russet_write::ops;

/// Writes `<vm>/<op>/russet.img`: `before.img` with the op as russet performs it, in
/// directory `a` as `harness/guest/census-op.sh` does.
fn apply(dir: &Path, op: &str) {
    let image = dir.join("russet.img");
    std::fs::copy(dir.join("before.img"), &image).unwrap();
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(&image).unwrap())).unwrap());
    let info = container.volumes().unwrap().remove(0);
    let volume = Volume::open(container, &info, None, None).unwrap();
    let a = volume.lookup(volume.root(), b"a").unwrap().unwrap().id;
    // The compressed ops' files and their sizes.
    let compressed: Vec<_> = [&b"inline"[..], b"fork"]
        .into_iter()
        .filter_map(|name| volume.lookup(a, name).unwrap())
        .map(|entry| (entry.id, volume.inode(entry.id).unwrap().size))
        .collect();
    drop(volume);

    let mut session = Session::open_image(&image).unwrap();
    // The census baselines are 40 MiB, below the step A floor.
    let mut tx = session.begin_with_floor(0).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let mut staged = Vec::new();
    match op {
        "create" => ops::create(&mut tx, &mut staged, a, b"new", 0o644, now).map(drop),
        "mkdir" => ops::mkdir(&mut tx, &mut staged, a, b"newdir", 0o755, now).map(drop),
        "symlink" => ops::symlink(&mut tx, &mut staged, a, b"newlink", b"file", now).map(drop),
        "compressed-append-lzvn" | "compressed-append-zlib" => {
            compressed.iter().try_for_each(|&(id, size)| {
                ops::write(&mut session, &mut tx, &mut staged, id, size, b"!", now).map(drop)
            })
        }
        "compressed-truncate-zero-lzvn" | "compressed-truncate-zero-zlib" => compressed
            .iter()
            .try_for_each(|&(id, _)| ops::truncate(&mut session, &mut tx, &mut staged, id, 0, now)),
        op => match op.strip_prefix("unlink-") {
            Some(name) => {
                ops::unlink(&session, &mut tx, &mut staged, a, name.as_bytes(), now).map(drop)
            }
            None => panic!("no such op {op}"),
        },
    }
    .unwrap();
    let prepared = session.prepare(tx, now).unwrap();
    session.commit(prepared, &staged, &[]).unwrap();
    session.close_clean().unwrap();
    drop(session);
    std::fs::remove_file(rollback_path(&image)).unwrap();
}

/// The census operations russet performs, as `harness/guest/census-op.sh` names them.
const OPS: [&str; 11] = [
    "create",
    "mkdir",
    "symlink",
    "unlink-fifo",
    "unlink-socket",
    "unlink-chardev",
    "unlink-blockdev",
    "compressed-append-lzvn",
    "compressed-append-zlib",
    "compressed-truncate-zero-lzvn",
    "compressed-truncate-zero-zlib",
];

#[test]
#[ignore = "needs RUSSET_CENSUS, the results of harness/census.sh"]
fn russet_performs_each_census_operation() {
    let root = std::env::var_os("RUSSET_CENSUS").expect("RUSSET_CENSUS");
    for vm in std::fs::read_dir(&root).unwrap() {
        let vm = vm.unwrap().path();
        for op in OPS {
            let dir = vm.join(op);
            if dir.join("before.img").exists() {
                apply(&dir, op);
            }
        }
    }
}
