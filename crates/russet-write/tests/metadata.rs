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
    commit_created(session, tx, &[]);
}

fn commit_created(session: &mut Writable, tx: Txn, created: &[russet_core::check::Created]) {
    let prepared = session.prepare(tx, NOW).unwrap();
    session.commit(prepared, created, &[]).unwrap();
}

fn rename(session: &Writable, tx: &mut Txn, from: (InodeId, &[u8]), to: (InodeId, &[u8])) {
    ops::rename(session, tx, &mut Vec::new(), from, to, false, NOW).unwrap();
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

/// The sibling id of the entry `name` in `dir`, as the transaction's catalog holds it.
fn sibling(tx: &Txn, dir: InodeId, name: &[u8]) -> Option<u64> {
    use russet_core::catalog::{DrecKey, key_header, split_key};
    use russet_core::ondisk::catalog::{
        DREC_EXT_TYPE_SIBLING_ID, DrecVal, TYPE_DIR_REC, XField, XfBlob,
    };
    use zerocopy::FromBytes;

    let mut value = None;
    tx.catalog()
        .scan(&key_header(dir.0, TYPE_DIR_REC), |r| {
            if !matches!(split_key(&r.key), Some((d, TYPE_DIR_REC, _)) if d == dir.0) {
                return false;
            }
            let key = DrecKey::parse(&r.key, tx.name_rule(), 0).unwrap().unwrap();
            if key.name == name {
                value = r.value.clone();
            }
            value.is_none()
        })
        .unwrap();
    let value = value.unwrap();
    let (_, fields) = DrecVal::ref_from_prefix(&value).unwrap();
    let (blob, rest) = XfBlob::ref_from_prefix(fields).ok()?;
    let (headers, data) =
        <[XField]>::ref_from_prefix_with_elems(rest, usize::from(blob.num_exts.get())).unwrap();
    let at = headers
        .iter()
        .position(|h| h.x_type == DREC_EXT_TYPE_SIBLING_ID)?;
    let bytes = data.get(at * 8..at * 8 + 8).unwrap();
    Some(u64::from_le_bytes(bytes.try_into().unwrap()))
}

/// The census sequence on a fixture file: the first link gives both entries an id, the
/// original's first; renames keep them and move the inode's name only with the primary
/// entry; a rename over one link leaves the other its records; a later link takes one id.
#[test]
fn links_and_renames_keep_the_sibling_records_macos_writes() {
    for template in ["plain-ci", "enc-new"] {
        let image = Image::new("links", template);
        let mut session = image.session();
        let mut tx = image.begin(&session);
        let file = find(&tx, "files/size-1");
        let (files, links) = (find(&tx, "files"), find(&tx, "links"));
        let first = tx.volume_counters_mut().next_obj_id;
        let inode = ops::link(
            &session,
            &mut tx,
            &mut Vec::new(),
            file,
            links,
            b"twin",
            NOW,
        )
        .unwrap();
        assert_eq!(inode.nlink, 2);
        assert_eq!(sibling(&tx, files, b"size-1"), Some(first));
        assert_eq!(sibling(&tx, links, b"twin"), Some(first + 1));
        commit(&mut session, tx);
        let v = image.volume();
        assert_eq!(v.inode(file).unwrap().nlink, 2);
        assert_eq!(v.lookup(links, b"twin").unwrap().unwrap().id, file);

        // The primary entry moves the inode's name; the other does not.
        let mut tx = image.begin(&session);

        rename(&session, &mut tx, (files, b"size-1"), (links, b"moved"));
        rename(&session, &mut tx, (links, b"twin"), (files, b"twin"));
        assert_eq!(sibling(&tx, links, b"moved"), Some(first));
        assert_eq!(sibling(&tx, files, b"twin"), Some(first + 1));
        commit(&mut session, tx);
        let v = image.volume();
        let moved = v.inode(file).unwrap();
        assert_eq!(
            (moved.parent, moved.name.as_deref()),
            (links, Some(&b"moved"[..]))
        );

        // A new file over one link leaves the inode its other name and records.
        let mut tx = image.begin(&session);
        let mut staged = Vec::new();
        let new = ops::create(&mut tx, &mut staged, links, b"new", 0o644, NOW).unwrap();
        ops::rename(
            &session,
            &mut tx,
            &mut staged,
            (links, b"new"),
            (files, b"twin"),
            false,
            NOW,
        )
        .unwrap();
        commit_created(&mut session, tx, &staged);
        let v = image.volume();
        assert_eq!(v.inode(file).unwrap().nlink, 1);
        assert_eq!(v.lookup(files, b"twin").unwrap().unwrap().id, new);

        // The surviving entry keeps its id; a new link takes one more.
        let mut tx = image.begin(&session);
        let next = tx.volume_counters_mut().next_obj_id;
        ops::link(
            &session,
            &mut tx,
            &mut Vec::new(),
            file,
            files,
            b"again",
            NOW,
        )
        .unwrap();
        assert_eq!(sibling(&tx, links, b"moved"), Some(first));
        assert_eq!(sibling(&tx, files, b"again"), Some(next));
        assert_eq!(tx.volume_counters_mut().next_obj_id, next + 1);
        commit(&mut session, tx);
        let v = image.volume();
        assert_eq!(v.inode(file).unwrap().nlink, 2);
        session.close_clean().unwrap();
    }
}

#[test]
fn replacing_renames_preserve_a_directory_document_id() {
    for template in ["docid-100", "enc-docid-100"] {
        let image = Image::new("tracked-directory", template);
        let mut session = image.session();
        let mut tx = image.begin(&session);
        let tracked = find(&tx, "empty");
        let doc = image.volume().inode(tracked).unwrap().document_id.unwrap();
        let mut staged = Vec::new();
        ops::mkdir(&mut tx, &mut staged, ROOT, b"plain", 0o755, NOW).unwrap();
        for (from, to) in [(b"empty", b"moved"), (b"moved", b"plain")] {
            ops::rename(
                &session,
                &mut tx,
                &mut staged,
                (ROOT, from),
                (ROOT, to),
                false,
                NOW,
            )
            .unwrap();
        }
        commit_created(&mut session, tx, &staged);
        assert_eq!(
            image.volume().inode(tracked).unwrap().document_id,
            Some(doc)
        );

        let mut tx = image.begin(&session);
        let replacement = ops::mkdir(&mut tx, &mut staged, ROOT, b"new", 0o755, NOW).unwrap();
        ops::rename(
            &session,
            &mut tx,
            &mut staged,
            (ROOT, b"new"),
            (ROOT, b"plain"),
            false,
            NOW,
        )
        .unwrap();
        commit_created(&mut session, tx, &staged);
        assert_eq!(
            image.volume().inode(replacement).unwrap().document_id,
            Some(doc)
        );
        session.close_clean().unwrap();
    }
}

#[test]
fn a_document_id_stays_with_a_surviving_link_and_goes_at_last_unlink() {
    use russet_core::ondisk::catalog::UF_TRACKED;

    for template in ["docid-100", "enc-docid-100"] {
        let image = Image::new("tracked-link", template);
        let mut session = image.session();
        let mut tx = image.begin(&session);
        let (files, a, b) = (
            find(&tx, "files"),
            find(&tx, "links/a"),
            find(&tx, "links/b"),
        );
        let (source, target) = (find(&tx, "files/size-0"), find(&tx, "links/a/file"));
        let before = image.volume();
        let (source_doc, target_doc) = (
            before.inode(source).unwrap().document_id.unwrap(),
            before.inode(target).unwrap().document_id.unwrap(),
        );
        rename(&session, &mut tx, (files, b"size-0"), (a, b"file"));
        commit(&mut session, tx);
        let replaced = image.volume();
        assert_eq!(
            replaced.inode(source).unwrap().document_id,
            Some(source_doc)
        );
        assert_eq!(
            replaced.inode(target).unwrap().document_id,
            Some(target_doc)
        );

        let mut tx = image.begin(&session);
        let mut staged = Vec::new();
        ops::link(&session, &mut tx, &mut staged, target, b, b"twin", NOW).unwrap();
        ops::unlink(&session, &mut tx, &mut staged, b, b"file", NOW).unwrap();
        commit(&mut session, tx);
        assert_eq!(
            image.volume().inode(target).unwrap().document_id,
            Some(target_doc)
        );

        let mut tx = image.begin(&session);
        let open = ops::unlink_open(&session, &mut tx, &mut staged, b, b"twin", NOW).unwrap();
        assert!(open.retained);
        commit(&mut session, tx);
        let orphan = image.volume().inode(target).unwrap();
        assert_eq!(
            (
                orphan.nlink,
                orphan.document_id,
                orphan.bsd_flags & UF_TRACKED
            ),
            (0, None, 0)
        );

        let mut tx = image.begin(&session);
        ops::reap_unlinked(&session, &mut tx, &mut staged, target, NOW).unwrap();
        commit(&mut session, tx);
        session.close_clean().unwrap();
    }
}

/// Mode, times and, when the mount stores them, owner and group change on an inode from
/// before the mount, leaving its write generation alone.
#[test]
fn setattr_changes_ownership_mode_and_times_of_existing_inodes() {
    let image = Image::new("setattr", "plain-ci");
    let mut session = image.session();
    let mut tx = image.begin(&session);
    let file = find(&tx, "files/size-4097");
    let change = ops::AttrChange {
        mode: Some(0o640),
        uid: Some(1234),
        gid: Some(56),
        atime: Some(NOW - 1),
        mtime: Some(946_782_245_000_000_000),
    };
    ops::setattr(&mut tx, &mut Vec::new(), file, change, NOW).unwrap();
    commit(&mut session, tx);
    let inode = image.volume().inode(file).unwrap();
    assert_eq!(
        (inode.uid, inode.gid, inode.mode & 0o7777),
        (1234, 56, 0o640)
    );
    assert_eq!(inode.mtime_ns, 946_782_245_000_000_000);
    assert_eq!(inode.crtime_ns, 946_782_245_000_000_000);
    session.close_clean().unwrap();
}
