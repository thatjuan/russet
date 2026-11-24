//! Container reader tests against the fixture images in `fixtures/out/`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::path::Path;
use std::sync::Arc;

use russet_core::cache::node_cache;
use russet_core::catalog::compare_keys;
use russet_core::container::uuid_string;
use russet_core::names::NameRule;
use russet_core::omap::Omap;
use russet_core::ondisk::object::TYPE_NX_SUPERBLOCK;
use russet_core::ondisk::omap::VAL_ENCRYPTED;
use russet_core::{BlockDevice, Container, Error, FileDevice, MemDevice, btree::BTree, checksum};

const FIXTURES: [&str; 6] = [
    "plain-ci",
    "plain-cs",
    "gpt",
    "enc-new",
    "enc-rolled",
    "compressed",
];

mod common;
use common::{fixture, manifest};

fn open(path: &Path) -> Container {
    Container::open(Arc::new(FileDevice::open(path).unwrap())).unwrap()
}

#[test]
fn fletcher64_matches_block_zero() {
    let path = fixture("plain-ci");
    let mut block = std::fs::read(path).unwrap();
    block.truncate(4096);
    assert!(checksum::verify(&block));
    block[1000] ^= 0x10;
    assert!(!checksum::verify(&block));
}

#[test]
fn volumes_match_their_manifests() {
    for name in FIXTURES {
        let path = fixture(name);
        let volumes = open(&path).volumes().unwrap();
        let want = &manifest(name)["volume"];
        assert_eq!(volumes.len(), 1, "{name}");
        let v = &volumes[0];
        assert_eq!(v.name, want["name"].as_str().unwrap(), "{name}");
        assert_eq!(
            uuid_string(&v.uuid),
            want["uuid"].as_str().unwrap(),
            "{name}"
        );
        assert_eq!(
            !v.case_insensitive,
            want["case_sensitive"].as_bool().unwrap(),
            "{name}"
        );
        assert_eq!(v.encrypted, want["encrypted"].as_bool().unwrap(), "{name}");
    }
}

#[test]
fn a_damaged_newest_checkpoint_falls_back_to_the_previous_one() {
    let path = fixture("plain-ci");
    let mut image = std::fs::read(&path).unwrap();
    let container = open(&path);
    let sb = container.superblock();
    let (base, len) = (sb.xp_desc_base.get(), u64::from(sb.xp_desc_blocks.get()));

    // Find every checkpoint superblock in the descriptor area by its header.
    let mut checkpoints: Vec<(u64, u64)> = (base..base + len)
        .filter_map(|addr| {
            let block = &image[addr as usize * 4096..][..4096];
            let kind = u32::from_le_bytes(block[24..28].try_into().unwrap()) & 0xffff;
            let xid = u64::from_le_bytes(block[16..24].try_into().unwrap());
            (kind == TYPE_NX_SUPERBLOCK && checksum::verify(block)).then_some((xid, addr))
        })
        .collect();
    checkpoints.sort();
    let (newest_xid, newest_addr) = checkpoints.pop().unwrap();
    let (previous_xid, _) = *checkpoints.last().unwrap();
    assert_eq!(container.xid(), newest_xid);

    image[newest_addr as usize * 4096 + 200] ^= 1;
    let reopened = Container::open(Arc::new(MemDevice::new(image))).unwrap();
    assert_eq!(reopened.xid(), previous_xid);
    // The older checkpoint may predate the last unmount, so compare identity only.
    let (old, new) = (
        &reopened.volumes().unwrap()[0],
        &container.volumes().unwrap()[0],
    );
    assert_eq!((&old.name, old.uuid), (&new.name, new.uuid));
}

/// Every catalog root resolves through the volume's object map to a block whose checksum
/// verifies, and a cursor walks every record of the catalog. Encrypted catalog nodes are
/// left to `tests/unlock.rs`, which decrypts their roots.
#[test]
fn catalog_roots_resolve_and_walk() {
    let (mut encrypted, mut deepest) = (Vec::new(), 0);
    for name in FIXTURES {
        let path = fixture(name);
        let container = open(&path);
        let blocks = container.blocks().clone();
        for (_, sb) in container.volume_superblocks().unwrap() {
            let omap =
                Omap::open(blocks.clone(), sb.omap_oid.get(), node_cache(1 << 20), 1024).unwrap();
            let xid = container.xid();
            let root = omap.lookup(sb.root_tree_oid.get(), xid).unwrap().unwrap();
            if root.flags & VAL_ENCRYPTED != 0 {
                encrypted.push(name);
                continue;
            }
            let block = blocks.read(root.paddr, 4096, "catalog root").unwrap();
            assert!(checksum::verify(&block), "{name}");

            let resolve = move |oid| {
                let entry = omap.lookup(oid, xid)?;
                entry.map(|e| e.paddr).ok_or(Error::NotFound)
            };
            // The empty key sorts before every record, so the cursor starts before the
            // first one. Every fixture has hashed directory keys.
            let tree = BTree::open(
                blocks.clone(),
                node_cache(1 << 20),
                sb.root_tree_oid.get(),
                compare_keys(NameRule::CaseInsensitive),
                resolve,
            )
            .unwrap();
            let mut cursor = tree.seek(&[]).unwrap();
            let mut count = 0u64;
            while cursor.next().unwrap().is_some() {
                count += 1;
            }
            let info = tree.root().info().unwrap();
            assert_eq!(count, info.key_count.get(), "{name}");
            deepest = deepest.max(tree.root().level());
        }
    }
    assert_eq!(encrypted, ["enc-new", "enc-rolled"]);
    assert!(
        deepest >= 1,
        "no fixture has a catalog deeper than one node"
    );
}

#[test]
fn a_file_without_a_container_is_refused() {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice::new(vec![0u8; 65536]));
    let err = Container::open(dev).err().unwrap();
    assert!(matches!(err, Error::Unsupported(_)), "{err}");
}

/// Free blocks come from the space manager. The expected values are what macOS 27's
/// `diskutil apfs list` reports for the attached images: "Capacity Not Allocated" for
/// the container and "Capacity Consumed" for each volume, divided by the block size.
#[test]
fn statfs_matches_what_macos_reports() {
    for (name, free, used) in [
        ("plain-cs", 9968, &[114][..]),
        ("multi", 312_729, &[112, 114, 252]),
    ] {
        let container = Arc::new(open(&fixture(name)));
        assert_eq!(container.free_blocks().unwrap(), free, "{name}");
        for (info, &used) in container.volumes().unwrap().iter().zip(used) {
            let key = info.encrypted.then(|| {
                let sb = container.volume_superblock_at(info.index).unwrap();
                russet_core::unlock(&container, &sb, b"test-passphrase-3", None).unwrap()
            });
            let volume = russet_core::Volume::open(Arc::clone(&container), info, key, None);
            let volume = volume.unwrap();
            let fs = volume.statfs().unwrap();
            assert_eq!((fs.blocks, fs.free_blocks), (container.block_count(), free));
            assert_eq!(fs.used_blocks, used, "{name} {}", info.name);
            let sb = volume.superblock();
            let others = [
                &sb.num_directories,
                &sb.num_symlinks,
                &sb.num_other_fsobjects,
            ];
            let others: u64 = others.iter().map(|n| n.get()).sum();
            assert_eq!(fs.files, info.file_count + others);
            assert_eq!(volume.notice(), None);
        }
    }
}
