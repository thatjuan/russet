//! Snapshots. No fixture has a snapshot yet (macOS 27 refuses to make one, see
//! `fixtures/README.md`), so most tests forge a snapshot metadata tree into `plain-cs`
//! whose records name the live volume superblock. The tests against the `snapshots` and
//! `enc-snap` fixtures are ignored until those images exist.
#![allow(clippy::unwrap_used)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use common::forge::{block, snap_key, snap_meta, var_leaf};
use russet_core::ondisk::object::OBJ_PHYSICAL;
use russet_core::{Container, Error, MemDevice, SnapshotSelector, Unsupported, Volume, VolumeInfo};

const TYPE_SNAP_METADATA: u8 = 1;
const TYPE_SNAP_NAME: u8 = 11;
const DATALESS: u32 = 1;

/// `plain-cs` with three snapshots, all naming the live volume superblock: `early` at
/// xid 1, before the catalog existed; `gone`, flagged dataless, at xid 2; and `now` at
/// the container's xid. Returns the image and that xid.
fn forged() -> (Vec<u8>, u64) {
    let mut image = std::fs::read(common::fixture("plain-cs")).unwrap();
    let container = Container::open(Arc::new(MemDevice::new(image.clone()))).unwrap();
    let xid = container.xid();
    let live = container
        .omap()
        .lookup(container.superblock().fs_oid[0].get(), xid)
        .unwrap()
        .unwrap()
        .paddr;
    let sb = container.volume_superblock_at(0).unwrap();
    assert_eq!(sb.snap_meta_tree_type.get() & 0xc000_0000, OBJ_PHYSICAL);
    let tree = sb.snap_meta_tree_oid.get();

    let snaps = [(1, "early", 0), (2, "gone", DATALESS), (xid, "now", 0)];
    let mut entries: Vec<(Vec<u8>, Vec<u8>)> = snaps
        .iter()
        .map(|&(x, name, flags)| {
            let created = 1_795_000_000_000_000_000 + x;
            (
                snap_key(x, TYPE_SNAP_METADATA, None),
                snap_meta(live, created, flags, name),
            )
        })
        .collect();
    let mut names: Vec<_> = snaps.iter().map(|&(x, name, _)| (name, x)).collect();
    names.sort();
    for (name, x) in names {
        let key = snap_key(u64::MAX, TYPE_SNAP_NAME, Some(name));
        entries.push((key, x.to_le_bytes().to_vec()));
    }
    let node = var_leaf(block(&mut image, tree), &entries);
    block(&mut image, tree).copy_from_slice(&node);
    (image, xid)
}

/// Writes `image` to a file named `name` for the command line.
fn file(name: &str, image: &[u8]) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.img"));
    std::fs::write(&path, image).unwrap();
    path
}

fn russet(args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_russet"))
        .args(args)
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&out.stdout));
    println!("{}", String::from_utf8_lossy(&out.stderr));
    out
}

fn open(image: Vec<u8>) -> (Arc<Container>, VolumeInfo) {
    let container = Arc::new(Container::open(Arc::new(MemDevice::new(image))).unwrap());
    let volume = common::first_volume(&container);
    (container, volume)
}

#[test]
fn snapshots_are_listed_oldest_first_from_their_name_records() {
    let (image, xid) = forged();
    let (container, volume) = open(image);
    let listed = container.snapshots(&volume).unwrap();
    let summary: Vec<_> = listed
        .iter()
        .map(|s| (s.name.as_str(), s.xid, s.dataless))
        .collect();
    assert_eq!(
        summary,
        [("early", 1, false), ("gone", 2, true), ("now", xid, false)]
    );
    assert_eq!(listed[2].created_ns, 1_795_000_000_000_000_000 + xid);

    let volume = Volume::open(container, &volume, None, None).unwrap();
    assert_eq!(volume.snapshots().unwrap(), listed);
}

#[test]
fn verify_reads_a_snapshot_chosen_by_name_or_by_xid() {
    let (image, xid) = forged();
    let path = file("snapshots-forged", &image);
    let manifest = common::workspace().join("fixtures/out/plain-cs.manifest.json");
    for snapshot in ["now", &xid.to_string()] {
        let out = russet(&[
            "verify",
            path.to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
            "--snapshot",
            snapshot,
        ]);
        assert!(out.status.success(), "{snapshot}");
    }
    let info = russet(&["info", path.to_str().unwrap()]);
    let info = String::from_utf8_lossy(&info.stdout);
    assert!(info.contains("snapshot \"gone\"  xid 2  created"), "{info}");
    assert!(info.contains("dataless"), "{info}");
}

/// Every lookup is made at the snapshot's xid: at xid 1 the catalog root has no
/// mapping yet.
#[test]
fn a_snapshot_sees_only_objects_written_before_it() {
    let (container, volume) = open(forged().0);
    let early = SnapshotSelector::Name("early".into());
    let err = Volume::open(container, &volume, None, Some(&early)).err();
    assert!(
        matches!(
            err,
            Some(Error::Corrupt {
                what: "catalog node mapping",
                ..
            })
        ),
        "{err:?}"
    );
}

#[test]
fn a_dataless_snapshot_is_refused() {
    let (image, _) = forged();
    let (container, volume) = open(image.clone());
    let gone = SnapshotSelector::Xid(2);
    let err = Volume::open(Arc::clone(&container), &volume, None, Some(&gone)).err();
    assert!(
        matches!(err, Some(Error::Unsupported(Unsupported::DatalessSnapshot))),
        "{err:?}"
    );
    let missing = SnapshotSelector::Name("missing".into());
    let err = Volume::open(container, &volume, None, Some(&missing)).err();
    assert!(matches!(err, Some(Error::NotFound)), "{err:?}");

    let path = file("snapshots-dataless", &image);
    let manifest = common::workspace().join("fixtures/out/plain-cs.manifest.json");
    let verify = |snapshot: &str| {
        let (path, manifest) = (path.to_str().unwrap(), manifest.to_str().unwrap());
        russet(&[
            "verify",
            path,
            "--manifest",
            manifest,
            "--snapshot",
            snapshot,
        ])
    };
    let out = verify("gone");
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("dataless"));
    let out = verify("missing");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("\"now\" (xid"));
}

/// Runs `verify` on `image` with its live manifest and with each snapshot manifest,
/// unlocking with the manifest's passphrase.
fn verify_fixture(image: &str, snapshots: &[&str]) {
    let path = common::fixture(image);
    let passphrase = common::manifest(image)["volume"]["passphrase"].clone();
    let file = passphrase.as_str().map(|p| {
        let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{image}.pass"));
        std::fs::write(&file, p).unwrap();
        file
    });
    let names = [&[None][..], &snapshots.iter().map(Some).collect::<Vec<_>>()].concat();
    for snapshot in names {
        let manifest = match snapshot {
            None => format!("fixtures/out/{image}.manifest.json"),
            Some(s) => format!("fixtures/out/{image}.{s}.manifest.json"),
        };
        let manifest = common::workspace().join(manifest);
        let mut args = vec!["verify", path.to_str().unwrap(), "--manifest"];
        args.push(manifest.to_str().unwrap());
        if let Some(s) = snapshot {
            args.extend(["--snapshot", s]);
        }
        if let Some(file) = &file {
            args.extend(["--passphrase-file", file.to_str().unwrap()]);
        }
        assert!(russet(&args).status.success(), "{image} {snapshot:?}");
    }
}

#[test]
#[ignore = "needs the snapshots fixture, which macOS 27 cannot make yet (#10)"]
fn verify_passes_on_each_snapshot_of_the_snapshots_fixture() {
    verify_fixture("snapshots", &["snap-a", "snap-b"]);
}

#[test]
#[ignore = "needs the enc-snap fixture, which macOS 27 cannot make yet (#10)"]
fn verify_passes_on_each_snapshot_of_the_enc_snap_fixture() {
    verify_fixture("enc-snap", &["snap-1"]);
}

/// Edit step 1 deletes `a/files/size-0` between `snap-a` and `snap-b`.
#[test]
#[ignore = "needs the snapshots fixture, which macOS 27 cannot make yet (#10)"]
fn a_file_deleted_between_snapshots_is_only_in_the_older_one() {
    let dev = russet_core::FileDevice::open(common::fixture("snapshots")).unwrap();
    let container = Arc::new(Container::open(Arc::new(dev)).unwrap());
    let info = common::first_volume(&container);
    let lookup = |snapshot: &str| {
        let at = SnapshotSelector::Name(snapshot.into());
        let volume = Volume::open(Arc::clone(&container), &info, None, Some(&at)).unwrap();
        let mut dir = volume.root();
        for name in ["a", "files"] {
            dir = volume.lookup(dir, name.as_bytes()).unwrap().unwrap().id;
        }
        volume.lookup(dir, b"size-0").unwrap()
    };
    assert!(lookup("snap-a").is_some());
    assert!(lookup("snap-b").is_none());
}
