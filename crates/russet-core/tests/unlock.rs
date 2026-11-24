//! Unlock tests against the two encrypted fixtures, made by macOS 27.2.1.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use std::sync::Arc;

mod common;
use common::{fixture, manifest};
use russet_core::btree::Node;
use russet_core::cache::node_cache;
use russet_core::crypto::xts::first_unit;
use russet_core::ondisk::ApfsSuperblock;
use russet_core::{
    Container, EncryptionState, Error, FileDevice, RecordKind, checksum, omap::Omap, unlock,
};

fn open(name: &str) -> (Container, Box<ApfsSuperblock>) {
    let dev = FileDevice::open(fixture(name)).unwrap();
    let container = Container::open(Arc::new(dev)).unwrap();
    let mut volumes = container.volume_superblocks().unwrap();
    let (_, sb) = volumes.pop().unwrap();
    (container, sb)
}

#[test]
fn encrypted_fixtures_have_one_disk_user_record() {
    for name in ["enc-new", "enc-rolled"] {
        let (container, sb) = open(name);
        let info = &container.volumes().unwrap()[0];
        let EncryptionState::Software { records } = &info.encryption else {
            panic!("{name}: {:?}", info.encryption);
        };
        assert_eq!(records.len(), 1, "{name}");
        assert_eq!(records[0].uuid, sb.uuid, "{name}");
        assert_eq!(records[0].kind, RecordKind::DiskUser, "{name}");
        assert_eq!(records[0].iterations, 100_000, "{name}");
    }
    for name in ["plain-ci", "gpt", "compressed"] {
        let (container, _) = open(name);
        let info = &container.volumes().unwrap()[0];
        assert_eq!(info.encryption, EncryptionState::Unencrypted, "{name}");
    }
}

/// The passphrase from the manifest unlocks the volume, and the key decrypts the
/// catalog root to a node that verifies and decodes.
#[test]
fn fixtures_unlock_with_their_passphrases() {
    for (name, passphrase) in [
        ("enc-new", "test-passphrase-1"),
        ("enc-rolled", "test-passphrase-2"),
    ] {
        assert_eq!(manifest(name)["volume"]["passphrase"], passphrase);
        let (container, sb) = open(name);
        let key = unlock(&container, &sb, passphrase.as_bytes(), None).unwrap();

        let blocks = container.blocks();
        let omap = Omap::open(blocks.clone(), sb.omap_oid.get(), node_cache(1 << 20), 16).unwrap();
        let root = omap
            .lookup(sb.root_tree_oid.get(), container.xid())
            .unwrap()
            .unwrap();
        let mut node = blocks.read(root.paddr, 4096, "catalog root").unwrap();
        assert!(!checksum::verify(&node), "{name}: stored in plaintext");
        key.xts()
            .decrypt_units(first_unit(root.paddr, 4096), &mut node);
        let node = Node::decode(root.paddr, node, None).unwrap();
        assert!(node.is_root() && !node.is_empty(), "{name}");
    }
}

#[test]
fn a_wrong_passphrase_is_refused() {
    let (container, sb) = open("enc-new");
    let err = unlock(&container, &sb, b"test-passphrase-2", None).err();
    assert!(
        matches!(err, Some(Error::WrongSecret { records_tried: 1 })),
        "{err:?}"
    );
    let other_user = Some([0x42; 16]);
    let err = unlock(&container, &sb, b"test-passphrase-1", other_user).err();
    assert!(
        matches!(err, Some(Error::WrongSecret { records_tried: 0 })),
        "{err:?}"
    );
}

#[test]
fn unlocking_a_plain_volume_finds_no_keys() {
    let (container, sb) = open("plain-cs");
    let err = unlock(&container, &sb, b"anything", None).err();
    assert!(matches!(err, Some(Error::NotFound)), "{err:?}");
}
