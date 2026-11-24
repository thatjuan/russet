//! Catalog reader tests against the fixture images. The encrypted ones are unlocked
//! with the passphrase from their manifest.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use common::{fixture, manifest};
use russet_core::catalog::{DrecKey, compare_keys, split_key};
use russet_core::ondisk::catalog::{DREC_HASH_SHIFT, TYPE_DIR_REC, TYPE_INODE};
use russet_core::{
    BlockDevice, Container, DirCursor, Error, FileDevice, FileKind, InodeId, MemDevice, Volume,
    VolumeKey, checksum, names, unlock,
};

const PLAIN: [&str; 4] = ["plain-ci", "plain-cs", "gpt", "compressed"];
const ENCRYPTED: [&str; 2] = ["enc-new", "enc-rolled"];

fn open_dev(dev: Arc<dyn BlockDevice>) -> Volume {
    let container = Arc::new(Container::open(dev).unwrap());
    let volume = common::first_volume(&container);
    Volume::open(container, &volume, None, None).unwrap()
}

fn container(name: &str) -> Arc<Container> {
    let dev = FileDevice::open(fixture(name)).unwrap();
    Arc::new(Container::open(Arc::new(dev)).unwrap())
}

/// Opens volume 0 of fixture `name`, unlocking it with its manifest's passphrase when
/// the volume is encrypted.
fn open(name: &str) -> Volume {
    let container = container(name);
    let key = manifest(name)["volume"]["passphrase"].as_str().map(|p| {
        let sb = container.volume_superblock_at(0).unwrap();
        unlock(&container, &sb, p.as_bytes(), None).unwrap()
    });
    let volume = common::first_volume(&container);
    Volume::open(container, &volume, key, None).unwrap()
}

/// Follows `path` from the root.
fn resolve(v: &Volume, path: &str) -> Option<InodeId> {
    let mut id = v.root();
    for part in path.split('/') {
        id = v.lookup(id, part.as_bytes()).unwrap()?.id;
    }
    Some(id)
}

/// Every record, in tree order.
fn records(v: &Volume) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut cursor = v.catalog().seek(&[]).unwrap();
    let mut out = Vec::new();
    while let Some((k, val)) = cursor.next().unwrap() {
        out.push((k.to_vec(), val.to_vec()));
    }
    out
}

#[test]
fn the_comparator_agrees_with_the_order_in_fixture_leaves() {
    for name in PLAIN.into_iter().chain(ENCRYPTED) {
        let v = open(name);
        let cmp = compare_keys(v.name_rule());
        let records = records(&v);
        assert!(records.len() > 100, "{name}");
        for pair in records.windows(2) {
            assert_eq!(cmp(&pair[0].0, &pair[1].0), Ordering::Less, "{name}");
        }
    }
}

/// The hash in each directory-entry key is the hash of its stored name, so the hashing
/// in `names` matches every name in the fixtures.
#[test]
fn stored_name_hashes_match_ours() {
    for name in PLAIN {
        let v = open(name);
        let rule = v.name_rule();
        let mut count = 0;
        for (k, _) in records(&v) {
            let Some(key) = DrecKey::parse(&k, rule, 0).unwrap() else {
                continue;
            };
            let canonical = rule.canonical(key.name).unwrap();
            let hash = key.field >> DREC_HASH_SHIFT;
            let shown = String::from_utf8_lossy(key.name);
            assert_eq!(names::hash(&canonical), hash, "{name}: {shown}");
            count += 1;
        }
        assert!(count > 20, "{name}");
    }
}

#[test]
fn cafe_is_found_by_both_spellings() {
    let (nfc, nfd) = ("caf\u{e9}", "cafe\u{301}");
    let names = PLAIN.into_iter().chain(ENCRYPTED);
    for name in names.filter(|&n| n != "compressed") {
        let v = open(name);
        for dir in ["unicode/nfc", "unicode/nfd"] {
            let dir = resolve(&v, dir).unwrap();
            let a = v.lookup(dir, nfc.as_bytes()).unwrap().expect(name);
            let b = v.lookup(dir, nfd.as_bytes()).unwrap().expect(name);
            assert_eq!(a, b, "{name}");
        }
    }
}

#[test]
fn an_encrypted_volume_needs_its_key() {
    let enc = container("enc-new");
    let volume = common::first_volume(&enc);
    let err = Volume::open(Arc::clone(&enc), &volume, None, None).err();
    assert!(matches!(err, Some(Error::Locked)), "{err:?}");
    // A wrong key decrypts the catalog root to bytes that fail the checksum.
    let wrong = Some(VolumeKey::from_bytes([7; 32]));
    let err = Volume::open(enc, &volume, wrong, None).err();
    assert!(matches!(err, Some(Error::Corrupt { .. })), "{err:?}");
}

#[test]
fn case_rules_follow_the_volume() {
    // plain-ci holds no `case.txt`; any name in another case shows the same rule.
    let ci = open("plain-ci");
    let upper = resolve(&ci, "FILES/Size-1").unwrap();
    assert_eq!(Some(upper), resolve(&ci, "files/size-1"));

    let cs = open("plain-cs");
    let upper = cs.lookup(cs.root(), b"Case.txt").unwrap().unwrap();
    let lower = cs.lookup(cs.root(), b"case.txt").unwrap().unwrap();
    assert_ne!(upper.id, lower.id);
    assert_eq!(upper.name, b"Case.txt");
    assert!(cs.lookup(cs.root(), b"CASE.TXT").unwrap().is_none());
    assert!(cs.lookup(cs.root(), b"case.txt\xff").unwrap().is_none());
}

#[test]
fn bigdir_lists_in_pages_with_the_cursor() {
    let v = open("plain-ci");
    let dir = resolve(&v, "bigdir").unwrap();
    let mut seen = HashSet::new();
    let mut after: Option<DirCursor> = None;
    let mut pages = 0;
    loop {
        let mut page = Vec::new();
        v.read_dir(dir, after, &mut |entry, cursor| {
            page.push((entry.name.clone(), cursor));
            page.len() < 100
        })
        .unwrap();
        if page.is_empty() {
            break;
        }
        pages += 1;
        after = page.last().map(|(_, c)| *c);
        for (name, _) in page {
            assert!(seen.insert(name), "listed twice");
        }
    }
    assert_eq!(seen.len(), 5000);
    assert_eq!(pages, 50);
    assert!(seen.contains(&b"f0000"[..]) && seen.contains(&b"f4999"[..]));
}

#[test]
fn hard_links_share_one_inode() {
    let v = open("plain-ci");
    let a = resolve(&v, "links/a/file").unwrap();
    let b = resolve(&v, "links/b/file").unwrap();
    assert_eq!(a, b);
    let inode = v.inode(a).unwrap();
    assert_eq!((inode.kind, inode.nlink), (FileKind::File, 2));
}

#[test]
fn symlinks_and_fifos() {
    let v = open("plain-ci");
    let link = resolve(&v, "symlinks/relative").unwrap();
    assert_eq!(v.inode(link).unwrap().kind, FileKind::Symlink);
    assert_eq!(v.read_link(link).unwrap(), b"../files/size-1");
    let long = resolve(&v, "symlinks/long").unwrap();
    assert_eq!(v.read_link(long).unwrap().len(), 1000);
    let fifo = resolve(&v, "special/fifo").unwrap();
    assert_eq!(v.inode(fifo).unwrap().kind, FileKind::Fifo);
    assert!(matches!(v.read_link(fifo), Err(Error::NotFound)));
}

/// Shortens the value of inode `id`'s record in every leaf that holds it, so the record
/// is cut short of its fixed part, and repairs the checksums.
#[test]
fn a_truncated_inode_record_is_corrupt() {
    let path = fixture("plain-cs");
    let v = open("plain-cs");
    let id = resolve(&v, "files/size-1").unwrap();
    let mut image = std::fs::read(&path).unwrap();
    let key = russet_core::catalog::key_header(id.0, TYPE_INODE);
    let mut patched = 0;
    for block in image.as_chunks_mut::<4096>().0 {
        let flags = u16::from_le_bytes([block[32], block[33]]);
        let kind = u32::from_le_bytes(block[24..28].try_into().unwrap()) & 0xffff;
        if !(kind == 2 || kind == 3) || flags & 2 == 0 || !checksum::verify(block) {
            continue;
        }
        // Header fields: table of contents offset and length, then 8-byte entries.
        let toc = 56 + usize::from(u16::from_le_bytes([block[40], block[41]]));
        let key_start = toc + usize::from(u16::from_le_bytes([block[42], block[43]]));
        let nkeys = u32::from_le_bytes(block[36..40].try_into().unwrap()) as usize;
        for i in 0..nkeys {
            let e = 56 + 8 * i;
            let k_off = usize::from(u16::from_le_bytes([block[e], block[e + 1]]));
            if block[key_start + k_off..][..8] == key {
                block[e + 6..e + 8].copy_from_slice(&40u16.to_le_bytes());
                let sum = checksum::fletcher64(&block[8..]);
                block[..8].copy_from_slice(&sum.to_le_bytes());
                patched += 1;
            }
        }
    }
    assert!(patched > 0);
    let v = open_dev(Arc::new(MemDevice::new(image)));
    let err = v.inode(id).unwrap_err();
    assert!(matches!(err, Error::Corrupt { .. }), "{err}");
}

#[test]
fn every_directory_entry_names_an_inode_of_its_kind() {
    let v = open("plain-cs");
    let rule = v.name_rule();
    for (k, _) in records(&v) {
        let Some(key) = DrecKey::parse(&k, rule, 0).unwrap() else {
            continue;
        };
        assert_eq!(split_key(&k).unwrap().1, TYPE_DIR_REC);
        let entry = v.lookup(InodeId(key.dir), key.name).unwrap().unwrap();
        assert_eq!(v.inode(entry.id).unwrap().kind, entry.kind);
    }
}

#[test]
fn volume_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Volume>();
}
