//! Step B: writing to the one-key software-encrypted fixtures `enc-new` and
//! `enc-rolled`, unlocked with the passphrase their manifests record. The fixtures are
//! 40 MiB, below the production free-space floor, so the sessions here begin with the
//! harness's lower floor, an eighth of the container.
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

use russet_core::check::Created;
use russet_core::ondisk::catalog::ROOT_DIR_INO_NUM;
use russet_core::{Container, FileDevice, InodeId, Volume, VolumeKey, check, unlock};
use russet_model::content::data;
use russet_write::commit::{Options, Session, rollback_path};
use russet_write::ops;

const ROOT: InodeId = InodeId(ROOT_DIR_INO_NUM);
/// A string written into a new file, which must not appear in the raw image.
const MARKER: &[u8] = b"russet step B marker: this plaintext must never reach the disk";

fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_nanos() as u64
}

/// A copy of fixture `template` at `<target>/tmp/encrypted/<test>.img`.
fn start(test: &str, template: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("encrypted");
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join(format!("{test}.img"));
    std::fs::copy(common::fixture(template), &image).unwrap();
    let _ = std::fs::remove_file(rollback_path(&image));
    image
}

/// The volume key of `image`'s only volume, from the passphrase in `template`'s
/// manifest.
fn key(image: &Path, template: &str) -> VolumeKey {
    let container = Container::open(Arc::new(FileDevice::open(image).unwrap())).unwrap();
    let passphrase = common::manifest(template)["volume"]["passphrase"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, sb) = container.volume_superblocks().unwrap().remove(0);
    unlock(&container, &sb, passphrase.as_bytes(), None).unwrap()
}

/// Opens `image` read-only with its key, runs the full checker and opens the volume.
fn reopen(image: &Path, key: &VolumeKey) -> Volume {
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(image).unwrap())).unwrap());
    let info = common::first_volume(&container);
    let copy = || VolumeKey::from_bytes(*key.bytes());
    let report = check::full(&container, &[(info.index, copy())]);
    assert!(report.is_clean() && report.notes.is_empty(), "{report:?}");
    Volume::open(container, &info, Some(copy()), None).unwrap()
}

fn read_all(volume: &Volume, id: InodeId, size: usize) -> Vec<u8> {
    let mut buf = vec![0; size];
    assert_eq!(volume.read(id, 0, &mut buf).unwrap(), size);
    buf
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// One commit of a file with data, a directory and a symlink on `template`: it reads
/// back through the key, checks clean, and its plaintext appears nowhere on disk.
fn a_first_commit_on(template: &str) {
    let image = start(&format!("first-{template}"), template);
    let key = key(&image, template);
    let floor = {
        let container = Container::open(Arc::new(FileDevice::open(&image).unwrap())).unwrap();
        container.block_count() / 8
    };
    let device = Arc::new(FileDevice::open_rw(&image).unwrap());
    let mut session = Session::with_rollback_keyed(
        device,
        rollback_path(&image),
        Options::default(),
        Some(VolumeKey::from_bytes(*key.bytes())),
    )
    .unwrap();
    let now = now();
    let mut tx = session.begin_with_floor(floor).unwrap();
    let mut staged: Vec<Created> = Vec::new();
    let mut content = MARKER.repeat(200);
    content.extend(data(7, 3000));
    let file = ops::create(&mut tx, &mut staged, ROOT, b"step-b.txt", 0o644, now).unwrap();
    ops::write(&mut session, &mut tx, &mut staged, file, 0, &content, now).unwrap();
    let dir = ops::mkdir(&mut tx, &mut staged, ROOT, b"step-b-dir", 0o755, now).unwrap();
    ops::symlink(&mut tx, &mut staged, dir, b"link", b"../step-b.txt", now).unwrap();
    let prepared = session.prepare(tx, now).unwrap();
    session.commit(prepared, &staged, &[]).unwrap();
    session.close_clean().unwrap();
    drop(session);
    let _ = std::fs::remove_file(rollback_path(&image));

    let volume = reopen(&image, &key);
    let found = volume.lookup(ROOT, b"step-b.txt").unwrap().unwrap();
    assert_eq!(read_all(&volume, found.id, content.len()), content);
    assert!(volume.lookup(dir, b"link").unwrap().is_some());
    assert!(!contains(&std::fs::read(&image).unwrap(), MARKER));
}

#[test]
fn a_first_commit_on_enc_new() {
    a_first_commit_on("enc-new");
}

#[test]
fn a_first_commit_on_enc_rolled() {
    a_first_commit_on("enc-rolled");
}

/// A device that re-encrypts the first write it is given, the session's first file
/// data, with the tweak of the next block: one extent with a wrong tweak.
struct WrongTweak {
    inner: FileDevice<russet_core::device::ReadWrite>,
    key: VolumeKey,
    planted: std::sync::atomic::AtomicBool,
}

impl russet_core::BlockDevice for WrongTweak {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

impl russet_core::WritableDevice for WrongTweak {
    fn write_at(&self, offset: u64, buf: &[u8]) -> std::io::Result<()> {
        use russet_core::crypto::xts::first_unit;
        if self
            .planted
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return self.inner.write_at(offset, buf);
        }
        let mut bytes = russet_core::device::AlignedBuf::zeroed(buf.len());
        bytes.copy_from_slice(buf);
        let xts = self.key.xts();
        xts.decrypt_units(first_unit(offset / 4096, 4096), &mut bytes);
        xts.encrypt_units(first_unit(offset / 4096 + 1, 4096), &mut bytes);
        self.inner.write_at(offset, &bytes)
    }
    fn flush(&self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Neither `fsck_apfs` nor a mount notices a wrong tweak (docs/format/encrypted-extents.md),
/// so the delta check must: it reads the data back through the recorded `crypto_id`.
#[test]
fn a_wrong_tweak_on_one_extent_fails_the_commit() {
    let image = start("wrong-tweak", "enc-new");
    let key = key(&image, "enc-new");
    let device = Arc::new(WrongTweak {
        inner: FileDevice::open_rw(&image).unwrap(),
        key: VolumeKey::from_bytes(*key.bytes()),
        planted: false.into(),
    });
    let floor = Container::open(Arc::new(FileDevice::open(&image).unwrap()))
        .unwrap()
        .block_count()
        / 8;
    let mut session = Session::with_rollback_keyed(
        device,
        rollback_path(&image),
        Options::default(),
        Some(VolumeKey::from_bytes(*key.bytes())),
    )
    .unwrap();
    let now = now();
    let mut tx = session.begin_with_floor(floor).unwrap();
    let mut staged = Vec::new();
    let file = ops::create(&mut tx, &mut staged, ROOT, b"tweaked", 0o644, now).unwrap();
    ops::write(
        &mut session,
        &mut tx,
        &mut staged,
        file,
        0,
        &data(3, 9000),
        now,
    )
    .unwrap();
    let prepared = session.prepare(tx, now).unwrap();
    let err = session.commit(prepared, &staged, &[]).unwrap_err();
    assert!(
        format!("{err:?}").contains("differs on readback"),
        "{err:?}"
    );
    let _ = std::fs::remove_file(rollback_path(&image));
}
