//! The invariant checker on every fixture macOS wrote: it must find nothing.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use std::sync::Arc;

mod common;
use common::{fixture, manifest};
use russet_core::check::{self, Report};
use russet_core::{Container, FileDevice, unlock};

/// A full check of fixture `name`, with every encrypted volume unlocked by the
/// passphrase its manifests record.
pub fn check_fixture(name: &str, manifests: &[&str]) -> Report {
    let container = Container::open(Arc::new(FileDevice::open(fixture(name)).unwrap())).unwrap();
    let mut keys = Vec::new();
    for (index, sb) in container.volume_superblocks().unwrap() {
        let passphrase = manifests.iter().find_map(|m| {
            let m = manifest(m);
            let volume = &m["volume"];
            (volume["name"].as_str() == Some(&russet_core::ondisk::c_string(&sb.volname)))
                .then(|| volume["passphrase"].as_str().map(str::to_owned))
                .flatten()
        });
        if let Some(p) = passphrase {
            keys.push((index, unlock(&container, &sb, p.as_bytes(), None).unwrap()));
        }
    }
    check::full(&container, &keys)
}

#[test]
fn every_fixture_checks_clean() {
    let fixtures: [(&str, &[&str]); 7] = [
        ("plain-ci", &["plain-ci"]),
        ("plain-cs", &["plain-cs"]),
        ("gpt", &["gpt"]),
        ("compressed", &["compressed"]),
        ("enc-new", &["enc-new"]),
        ("enc-rolled", &["enc-rolled"]),
        ("multi", &["multi.ci", "multi.cs", "multi.enc"]),
    ];
    let mut dirty = Vec::new();
    for (name, manifests) in fixtures {
        let report = check_fixture(name, manifests);
        for note in &report.notes {
            eprintln!("{name}: note: {note}");
        }
        for finding in &report.findings {
            eprintln!("{name}: {finding}");
        }
        if !report.is_clean() {
            dirty.push(name);
        }
    }
    assert!(dirty.is_empty(), "findings on {dirty:?}");
}

/// Checkpoints macOS wrote partway through deleting a fragmented file of about 6,300 extents
/// (docs/format/large-delete.md): its inode sits under the private directory with its size
/// intact, and with its first 4,376 extents left (`large-delete-26`) or none
/// (`large-delete-27`). The checker must accept them.
#[test]
fn large_delete_in_progress_checks_clean() {
    use russet_core::ondisk::catalog::PRIV_DIR_INO_NUM;
    use russet_core::{InodeId, Volume};
    for name in ["large-delete-26", "large-delete-27"] {
        let device = Arc::new(FileDevice::open(fixture(name)).unwrap());
        let container = Arc::new(Container::open(device).unwrap());
        let info = common::first_volume(&container);
        let volume = Volume::open(container.clone(), &info, None, None).unwrap();
        let mut orphans = Vec::new();
        volume
            .read_dir(InodeId(PRIV_DIR_INO_NUM), None, &mut |e, _| {
                orphans.push(e.id);
                true
            })
            .unwrap();
        let [orphan] = orphans[..] else {
            panic!("{name}: private directory holds {orphans:?}");
        };
        let inode = volume.inode(orphan).unwrap();
        assert_eq!(inode.nlink, 0, "{name}");
        assert!(
            inode.allocated < inode.size,
            "{name}: not mid-delete: allocated {} of {}",
            inode.allocated,
            inode.size
        );
        let report = check::full(&container, &[]);
        assert!(report.findings.is_empty(), "{name}: {:?}", report.findings);
    }
}

/// Checkpoints macOS 27 and 26 wrote while deleting a fragmented file on a 128 MiB volume,
/// whose main free queue has more nodes than its `sfq_tree_node_limit` of 8: 14 and 11
/// (docs/format/free-queues.md, "What bounds the queues"). `fsck_apfs` accepts them, so the
/// checker reports the queue as a note and finds nothing.
#[test]
fn a_main_queue_past_its_node_limit_is_a_note() {
    for (name, nodes) in [("queue-past-limit-27", 14), ("queue-past-limit-26", 11)] {
        let report = check_fixture(name, &[]);
        assert!(report.findings.is_empty(), "{name}: {:?}", report.findings);
        assert_eq!(
            report.notes,
            [format!(
                "main free queue has {nodes} nodes, more than its limit of 8"
            )],
            "{name}"
        );
    }
}
