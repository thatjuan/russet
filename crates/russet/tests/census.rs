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

/// A copy of fixture `name` in which `edit` has changed the inode of `path`, with its
/// node's checksum repaired; and that inode's number.
fn patched(name: &str, path: &str, tag: &str, edit: impl Fn(&mut InodeVal)) -> (PathBuf, u64) {
    let image = common::fixture(name);
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(&image).unwrap())).unwrap());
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

    let mut bytes = std::fs::read(&image).unwrap();
    let bs = container.block_size() as usize;
    let node = &mut bytes[leaf as usize * bs..][..bs];
    let at = node
        .windows(value.len())
        .position(|w| w == value)
        .expect("the inode value in its leaf");
    edit(InodeVal::mut_from_prefix(&mut node[at..]).unwrap().0);
    let sum = checksum::fletcher64(&node[8..]);
    node[..8].copy_from_slice(&sum.to_le_bytes());

    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("census-{name}-{tag}.img"));
    std::fs::write(&out, bytes).unwrap();
    (out, id.0)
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
    let before = common::fixture("plain-cs");
    let (after, ino) = patched("plain-cs", "files/size-1", "mode", |v| {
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
    let before = common::fixture("plain-cs");
    let (mode, ino) = patched("plain-cs", "files/size-1", "mode", |v| {
        v.mode = 0o100600.into()
    });
    let json = Path::new(env!("CARGO_TARGET_TMPDIR")).join("census-mode.json");
    let out = Command::new(env!("CARGO_BIN_EXE_russet"))
        .args(["census", "--json"])
        .args([&before, &mode])
        .output()
        .unwrap();
    std::fs::write(&json, &out.stdout).unwrap();

    // The same change, made at another time: no difference.
    let (timed, _) = patched("plain-cs", "files/size-1", "mode-timed", |v| {
        v.mode = 0o100600.into();
        v.change_time = (v.change_time.get() + 1).into();
    });
    let compare = |after: &Path| {
        Command::new(env!("CARGO_BIN_EXE_russet"))
            .args(["census", "--compare"])
            .args([&json, &before, &after.to_path_buf()])
            .output()
            .unwrap()
    };
    let out = compare(&timed);
    assert!(out.status.success(), "{}", stdout(&out));
    assert_eq!(stdout(&out), "0 differences\n");

    // Another mode: both sides are reported, and the exit code says so.
    let (other, _) = patched("plain-cs", "files/size-1", "mode-other", |v| {
        v.mode = 0o100640.into()
    });
    let out = compare(&other);
    assert_eq!(out.status.code(), Some(1));
    let want = format!(
        "only here:  catalog changed inode {ino:#x} mode=33184\nonly there: catalog changed inode {ino:#x} mode=33152\n2 differences\n"
    );
    assert_eq!(stdout(&out), want);
}
