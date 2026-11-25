//! `russet census` on pairs of fixture states: an image against itself, and against
//! copies with one inode field changed in place.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use russet_core::catalog::key_header;
use russet_core::ondisk::catalog::{InodeVal, TYPE_INODE};
use russet_core::{Container, FileDevice, Volume, checksum};
use zerocopy::FromBytes;

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("census-{test}-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn census(args: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_russet"))
        .arg("census")
        .args(args)
        .output()
        .unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Copy the fixture, edit the inode at `path`, repair its node's checksum and return
/// the inode number.
fn patched(image: &Path, out: &Path, path: &str, edit: impl Fn(&mut InodeVal)) -> u64 {
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(image).unwrap())).unwrap());
    let info = container.volumes().unwrap().remove(0);
    let volume = Volume::open(Arc::clone(&container), &info, None, None).unwrap();
    let mut id = volume.root();
    for part in path.split('/') {
        id = volume.lookup(id, part.as_bytes()).unwrap().unwrap().id;
    }
    let cursor = volume
        .catalog()
        .seek(&key_header(id.0, TYPE_INODE))
        .unwrap();
    let (leaf, value) = (cursor.addr(), cursor.entry().unwrap().1.to_vec());

    let mut bytes = std::fs::read(image).unwrap();
    let bs = container.block_size() as usize;
    let node = &mut bytes[leaf as usize * bs..][..bs];
    let at = node
        .windows(value.len())
        .position(|w| w == value)
        .expect("the inode value in its leaf");
    edit(InodeVal::mut_from_prefix(&mut node[at..]).unwrap().0);
    let sum = checksum::fletcher64(&node[8..]);
    node[..8].copy_from_slice(&sum.to_le_bytes());

    std::fs::write(out, bytes).unwrap();
    id.0
}

#[test]
fn identical_images_report_nothing() {
    for name in ["plain-cs", "compressed"] {
        let image = common::fixture(name);
        let out = census(&[&image, &image]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(stdout(&out), "0 records differ\n", "{name}");
    }
}

#[test]
fn a_changed_field_is_the_only_difference() {
    let scratch = ScratchDir::new("field-change");
    let before = common::fixture("plain-cs");
    let after = scratch.0.join("mode.img");
    let ino = patched(&before, &after, "files/size-1", |v| {
        v.mode = 0o100600.into()
    });
    let out = census(&[&before, &after]);
    assert!(out.status.success(), "{out:?}");
    let want = format!(
        "catalog        changed  inode {ino:#x}\n    mode: 33188 -> 33152\n1 records differ\n"
    );
    assert_eq!(stdout(&out), want);
}

#[test]
fn comparison_ignores_times_and_reports_other_fields() {
    let scratch = ScratchDir::new("comparison");
    let before = common::fixture("plain-cs");
    let mode = scratch.0.join("mode.img");
    let ino = patched(&before, &mode, "files/size-1", |v| v.mode = 0o100600.into());
    let json = scratch.0.join("mode.json");
    let out = Command::new(env!("CARGO_BIN_EXE_russet"))
        .args(["census", "--json"])
        .args([&before, &mode])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    std::fs::write(&json, &out.stdout).unwrap();

    // The same change, made at another time: no difference.
    let timed = scratch.0.join("mode-timed.img");
    patched(&before, &timed, "files/size-1", |v| {
        v.mode = 0o100600.into();
        v.change_time = (v.change_time.get() + 1).into();
    });
    let compare = |after: &Path| {
        Command::new(env!("CARGO_BIN_EXE_russet"))
            .args(["census", "--compare"])
            .args([json.as_path(), before.as_path(), after])
            .output()
            .unwrap()
    };
    let out = compare(&timed);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), "0 differences\n");

    // Another mode: both sides are reported, and the exit code says so.
    let other = scratch.0.join("mode-other.img");
    patched(&before, &other, "files/size-1", |v| {
        v.mode = 0o100640.into()
    });
    let out = compare(&other);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let want = format!(
        "only here:  catalog changed inode {ino:#x} mode=33184\nonly there: catalog changed inode {ino:#x} mode=33152\n2 differences\n"
    );
    assert_eq!(stdout(&out), want);
}
