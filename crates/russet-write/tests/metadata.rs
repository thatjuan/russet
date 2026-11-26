//! Step D's metadata operations on objects from before the mount (#85): rename over
//! existing names, hard links and their sibling records, and user attributes, including
//! large values in streams, each committed through the delta check and read back.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic
)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use russet_core::device::ReadWrite;
use russet_core::{Container, FileDevice, InodeId, Volume, VolumeKey, check, unlock};
use russet_model::content::data;
use russet_write::commit::{Session, rollback_path};
use russet_write::ops::{self, XattrChange};
use russet_write::txn::Txn;

const ROOT: InodeId = InodeId(2);
const NOW: u64 = 1_795_600_000_000_000_000;

type Writable = Session<FileDevice<ReadWrite>>;

/// A copy of fixture `template` at `<target>/tmp/metadata/<test>.img` and its volume key
/// when it is encrypted.
struct Image {
    path: PathBuf,
    key: Option<VolumeKey>,
}

impl Image {
    fn new(test: &str, template: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("metadata");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{test}-{template}.img"));
        std::fs::copy(common::fixture(template), &path).unwrap();
        let _ = std::fs::remove_file(rollback_path(&path));
        let key = common::manifest(template)["volume"]["passphrase"]
            .as_str()
            .map(|pass| {
                let container =
                    Container::open(Arc::new(FileDevice::open(&path).unwrap())).unwrap();
                let (_, sb) = container.volume_superblocks().unwrap().remove(0);
                unlock(&container, &sb, pass.as_bytes(), None).unwrap()
            });
        Self { path, key }
    }

    fn key(&self) -> Option<VolumeKey> {
        self.key.as_ref().map(|k| VolumeKey::from_bytes(*k.bytes()))
    }

    fn session(&self) -> Writable {
        Session::open_image_keyed(&self.path, self.key()).unwrap()
    }

    /// A transaction with the floor the operation harness uses below 100 MiB: an
    /// eighth of the container.
    fn begin(&self, session: &Writable) -> Txn {
        let blocks = session.committed().block_count();
        if blocks < 25_600 {
            session.begin_with_floor(blocks / 8).unwrap()
        } else {
            session.begin().unwrap()
        }
    }

    /// The image as committed, after the full checker finds nothing.
    fn volume(&self) -> Volume {
        let container =
            Arc::new(Container::open(Arc::new(FileDevice::open(&self.path).unwrap())).unwrap());
        let info = container.volumes().unwrap().remove(0);
        let keys: Vec<_> = self.key().map(|k| (info.index, k)).into_iter().collect();
        let report = check::full(&container, &keys);
        assert!(report.is_clean(), "{report:?}");
        Volume::open(container, &info, self.key(), None).unwrap()
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(rollback_path(&self.path));
    }
}

fn commit(session: &mut Writable, tx: Txn) {
    let prepared = session.prepare(tx, NOW).unwrap();
    session.commit(prepared, &[], &[]).unwrap();
}

fn find(tx: &Txn, path: &str) -> InodeId {
    path.split('/').fold(ROOT, |dir, name| {
        ops::lookup_entry(tx, dir, name.as_bytes())
            .unwrap()
            .unwrap_or_else(|| panic!("{path}: no {name}"))
            .id
    })
}

#[test]
fn large_attributes_go_to_streams_and_replace_and_remove_them() {
    for template in ["plain-cs", "enc-new"] {
        let image = Image::new("large-attributes", template);
        let mut session = image.session();
        let mut tx = image.begin(&session);
        let file = find(&tx, "files/size-4097");
        let big = find(&tx, "xattrs/big");
        let large = data(1, 8192);
        let larger = data(2, 12289);
        let small = data(3, 100);
        let staged = &mut Vec::new();
        let set = |session: &mut Writable, tx: &mut Txn, id, name: &[u8], v: &[u8]| {
            ops::change_xattr(
                session,
                tx,
                &mut Vec::new(),
                id,
                name,
                XattrChange::Set(v),
                NOW,
            )
            .unwrap();
        };
        set(&mut session, &mut tx, file, b"user.large", &large);
        assert_eq!(
            ops::xattr(&session, &tx, file, b"user.large").unwrap(),
            Some(large.clone())
        );
        // The fixture's own streamed attribute, replaced by a larger one, and an
        // embedded value replaced by a stream.
        set(&mut session, &mut tx, big, b"user.big", &larger);
        set(&mut session, &mut tx, file, b"user.small", &small);
        commit(&mut session, tx);
        let v = image.volume();
        assert_eq!(v.xattr(file, b"user.large").unwrap(), Some(large.clone()));
        assert_eq!(v.xattr(big, b"user.big").unwrap(), Some(larger.clone()));

        let mut tx = image.begin(&session);
        set(&mut session, &mut tx, file, b"user.small", &large);
        set(&mut session, &mut tx, file, b"user.large", &small);
        ops::change_xattr(
            &mut session,
            &mut tx,
            staged,
            big,
            b"user.big",
            XattrChange::Remove,
            NOW,
        )
        .unwrap();
        commit(&mut session, tx);
        let v = image.volume();
        assert_eq!(v.xattr(file, b"user.small").unwrap(), Some(large));
        assert_eq!(v.xattr(file, b"user.large").unwrap(), Some(small));
        assert_eq!(v.xattr(big, b"user.big").unwrap(), None);
        session.close_clean().unwrap();
    }
}
