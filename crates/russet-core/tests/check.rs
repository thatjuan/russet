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
