//! The sized caches: a small budget evicts and still reads every fixture the same, and
//! listing a large directory with its attributes reads each catalog node once.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::sync::Arc;

use common::{fixture, manifest};
use russet_core::{CacheSizes, Container, FileDevice, FileKind, InodeId, Volume, unlock};
use sha2::{Digest, Sha256};

/// Opens volume 0 of fixture `name` with caches of `sizes`.
fn open(name: &str, sizes: CacheSizes) -> Volume {
    let dev = FileDevice::open(fixture(name)).unwrap();
    let container = Arc::new(Container::open(Arc::new(dev)).unwrap());
    let key = manifest(name)["volume"]["passphrase"].as_str().map(|p| {
        let sb = container.volume_superblock_at(0).unwrap();
        unlock(&container, &sb, p.as_bytes(), None).unwrap()
    });
    let volume = common::first_volume(&container);
    Volume::open_sized(container, &volume, key, None, sizes).unwrap()
}

/// One line per entry under `dir`: its path, attributes, content digest and attributes.
/// Content is read in 64 KiB pieces, so a fragmented file moves its extent window.
fn walk(v: &Volume, dir: InodeId, path: &str, out: &mut Vec<String>) {
    let mut entries = Vec::new();
    v.read_dir(dir, None, &mut |e, _| {
        entries.push(e.clone());
        true
    })
    .unwrap();
    for entry in entries {
        let path = format!("{path}/{}", String::from_utf8_lossy(&entry.name));
        let inode = v.inode(entry.id).unwrap();
        let mut digest = Sha256::new();
        if inode.kind == FileKind::File {
            let (mut offset, mut buf) = (0, vec![0; 64 << 10]);
            loop {
                let n = v.read(entry.id, offset, &mut buf).unwrap();
                if n == 0 {
                    break;
                }
                digest.update(&buf[..n]);
                offset += n as u64;
            }
        }
        for name in v.xattr_names(entry.id).unwrap() {
            digest.update(&name);
            digest.update(v.xattr(entry.id, &name).unwrap().unwrap_or_default());
        }
        out.push(format!(
            "{path} {inode:?} {:?}",
            digest.finalize().as_slice()
        ));
        if inode.kind == FileKind::Dir {
            walk(v, entry.id, &path, out);
        }
    }
}

fn walked(v: &Volume) -> Vec<String> {
    let mut out = Vec::new();
    walk(v, v.root(), "", &mut out);
    out
}

/// A 1 MiB node budget, and a file budget so small that a file of more than two
/// extents is read through a window of two.
#[test]
fn a_small_budget_evicts_and_reads_the_same() {
    let small = CacheSizes {
        node_bytes: 1 << 20,
        translations: 64,
        file_bytes: 256,
    };
    for name in ["plain-ci", "compressed", "enc-new"] {
        let expected = walked(&open(name, CacheSizes::default()));
        let v = open(name, small);
        assert_eq!(walked(&v), expected, "{name}, first walk");
        assert_eq!(walked(&v), expected, "{name}, second walk");
        let stats = v.cache_stats();
        assert!(stats.nodes.weight <= 1 << 20, "{name}: {stats}");
        assert!(stats.files.evictions > 0, "{name}: {stats}");
        // The other two catalogs fit in 1 MiB.
        if name == "plain-ci" {
            assert!(stats.nodes.evictions > 0, "{name}: {stats}");
        }
    }
}

/// readdirplus looks up each entry's inode in listing (hash) order. The shared upper
/// levels and each leaf of inode records are read from the device once.
#[test]
fn listing_a_large_directory_reads_each_node_once() {
    let v = open("plain-ci", CacheSizes::default());
    let bigdir = v.lookup(v.root(), b"bigdir").unwrap().unwrap().id;
    let mut ids = Vec::new();
    v.read_dir(bigdir, None, &mut |e, _| {
        ids.push(e.id);
        true
    })
    .unwrap();
    assert_eq!(ids.len(), 5000);
    for id in ids {
        v.inode(id).unwrap();
    }
    // About 300 nodes hold the listing and the inode records; descending from the root
    // with cold nodes would read 5,000 or more.
    let nodes = v.cache_stats().nodes;
    assert_eq!((nodes.evictions, nodes.len), (0, nodes.misses), "{nodes}");
    assert!(nodes.misses < 500, "{nodes}");
}
