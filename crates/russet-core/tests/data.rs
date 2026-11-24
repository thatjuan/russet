//! File data and extended attributes read from the fixture images, checked against
//! their manifests and the recipes in `fixtures/content.py`.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic
)]

mod common;

use std::sync::Arc;

use common::{fixture, manifest};
use russet_core::{Container, Error, FileDevice, InodeId, Mapping, Unsupported, Volume, unlock};
use sha2::{Digest, Sha256};

const KIB: usize = 1024;
const MIB: u64 = 1 << 20;
/// Every fixture has 4096-byte blocks.
const BS: u64 = 4096;

/// Opens volume 0 of fixture `name`, unlocking it with its manifest's passphrase.
fn open(name: &str) -> Volume {
    let dev = FileDevice::open(fixture(name)).unwrap();
    let container = Arc::new(Container::open(Arc::new(dev)).unwrap());
    let key = manifest(name)["volume"]["passphrase"].as_str().map(|p| {
        let sb = container.volume_superblock_at(0).unwrap();
        unlock(&container, &sb, p.as_bytes(), None).unwrap()
    });
    Volume::open(container, 0, key).unwrap()
}

fn resolve(v: &Volume, path: &str) -> InodeId {
    let mut id = v.root();
    for part in path.split('/') {
        id = v.lookup(id, part.as_bytes()).unwrap().unwrap().id;
    }
    id
}

fn read_all(v: &Volume, id: InodeId) -> Vec<u8> {
    let mut buf = vec![0; v.inode(id).unwrap().size as usize];
    assert_eq!(v.read(id, 0, &mut buf).unwrap(), buf.len());
    buf
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The manifest entry for `path`.
fn entry(name: &str, path: &str) -> serde_json::Value {
    let m = manifest(name);
    let entries = m["entries"].as_array().unwrap();
    entries.iter().find(|e| e["path"] == path).unwrap().clone()
}

#[test]
fn the_sparse_file_is_a_hole_and_one_extent() {
    for name in ["plain-ci", "enc-new"] {
        let v = open(name);
        let inode = v.inode(resolve(&v, "sparse/8m-hole")).unwrap();
        let maps = v.map(inode.stream(), 0, u64::MAX).unwrap();
        let [
            Mapping::Hole { len: hole },
            Mapping::Data { len, tweak, .. },
        ] = maps[..]
        else {
            panic!("{name}: {maps:?}");
        };
        // macOS wrote the last byte into a 16 KiB extent, not a single block.
        assert_eq!(hole + len, 8 * MIB, "{name}");
        assert!(len <= 16 * KIB as u64, "{name}: {len}");
        assert_eq!(tweak.is_some(), name == "enc-new");

        // Three unaligned reads across the boundary; the last byte is 0x01.
        let end = 8 * MIB;
        for (offset, len) in [(end - BS - 3, 10), (end - BS - 1000, 1001), (end - 5, 100)] {
            let mut buf = vec![0xee; len];
            let n = v.read(inode.id, offset, &mut buf).unwrap();
            let mut expected = vec![0; (end - offset).min(len as u64) as usize];
            if offset + n as u64 == end {
                *expected.last_mut().unwrap() = 1;
            }
            assert_eq!(&buf[..n], expected, "{name} at {offset}");
        }
    }
}

#[test]
fn clones_share_blocks_until_they_diverge() {
    let v = open("plain-ci");
    let [original, clone, diverged] =
        ["original", "clone", "diverged"].map(|f| resolve(&v, &format!("clones/{f}")));
    let map = |id| v.map(v.inode(id).unwrap().stream(), 0, u64::MAX).unwrap();
    assert_eq!(map(original), map(clone));
    assert_ne!(map(original), map(diverged));

    let (a, b) = (read_all(&v, original), read_all(&v, diverged));
    assert_eq!(read_all(&v, clone), a);
    let middle = 64 * KIB..128 * KIB;
    assert_eq!(a[..middle.start], b[..middle.start]);
    assert_eq!(a[middle.end..], b[middle.end..]);
    for (x, y) in a[middle.clone()].chunks(4096).zip(b[middle].chunks(4096)) {
        assert_ne!(x, y);
    }
}

#[test]
fn attributes_read_whole_and_in_halves() {
    for name in ["plain-ci", "enc-rolled"] {
        let v = open(name);
        for (path, attr, size) in [
            ("xattrs/big", "user.big", 8 * KIB),
            ("rsrc/file", "com.apple.ResourceFork", 5000),
        ] {
            let id = resolve(&v, path);
            let want = &entry(name, path)["xattrs"][attr];
            let whole = v.xattr(id, attr.as_bytes()).unwrap().unwrap();
            assert_eq!(
                (whole.len(), want["size"].as_u64()),
                (size, Some(size as u64))
            );
            assert_eq!(
                sha256(&whole),
                want["sha256"].as_str().unwrap(),
                "{name} {path}"
            );

            let mut halves = vec![0; size + 7];
            let (first, second) = halves.split_at_mut(size / 2);
            assert_eq!(
                v.xattr_read(id, attr.as_bytes(), 0, first).unwrap(),
                size / 2
            );
            let rest = v
                .xattr_read(id, attr.as_bytes(), (size / 2) as u64, second)
                .unwrap();
            assert_eq!(rest, size - size / 2);
            assert_eq!(&halves[..size], whole);
            assert!(
                v.xattr_names(id)
                    .unwrap()
                    .contains(&attr.as_bytes().to_vec())
            );
        }
        let link = resolve(&v, "symlinks/relative");
        assert!(
            v.xattr_names(link)
                .unwrap()
                .iter()
                .all(|n| n != b"com.apple.fs.symlink")
        );
        assert!(v.xattr(link, b"user.missing").unwrap().is_none());
        assert!(matches!(
            v.xattr_read(link, b"user.missing", 0, &mut [0; 4]),
            Err(Error::NotFound)
        ));
    }
}

#[test]
fn unaligned_reads_of_the_megabyte_file() {
    let v = open("plain-ci");
    let path = "files/size-1048577";
    let id = resolve(&v, path);
    let whole = read_all(&v, id);
    assert_eq!(
        sha256(&whole),
        entry("plain-ci", path)["sha256"].as_str().unwrap()
    );
    let size = whole.len();
    let cases = [
        (0, 1),
        (1, 4095),
        (4095, 2),
        (524_289, 10_000),
        (size - 4097, 4096),
        (size - 577, 4096),
        (size - 1, 1),
        (size, 10),
    ];
    for (offset, len) in cases {
        // One byte in, so the buffer is not 4096-aligned either.
        let mut buf = vec![0; len + 1];
        let n = v.read(id, offset as u64, &mut buf[1..]).unwrap();
        let end = (offset + len).min(size);
        assert_eq!(n, end - offset);
        assert_eq!(&buf[1..=n], &whole[offset..end], "{offset} {len}");
    }
}

#[test]
fn compressed_files_wait_for_their_codecs() {
    let v = open("compressed");
    let id = resolve(&v, "aa-zlib/text-3k");
    assert!(matches!(
        v.read(id, 0, &mut [0; 16]),
        Err(Error::Unsupported(Unsupported::Compressed))
    ));
}
