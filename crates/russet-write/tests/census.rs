//! Applies russet's writer operations to the baselines `harness/census.sh` leaves,
//! so `harness/census-russet.sh` can compare the changes with macOS's. An `enc-*` op
//! uses an encrypted baseline. Ignored unless `RUSSET_CENSUS` names the census
//! results (`target/harness/census`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use russet_core::{Container, FileDevice, Volume, VolumeKey, check, unlock};
use russet_write::commit::{Session, rollback_path};
use russet_write::ops::{self, AttrChange, RenameOptions, SpecialNode, XattrChange};

/// The passphrase of an `enc-*` op's volume, as `harness/guest/census-op.sh` makes it.
const PASSPHRASE: &[u8] = b"census-passphrase";

/// Writes `<vm>/<op>/russet.img`: `before.img` with the op as russet performs it, as
/// `harness/guest/census-op.sh` does. An `enc-<op>` is `<op>` on an encrypted volume.
fn apply(dir: &Path, name: &str) {
    let op = name.strip_prefix("enc-").unwrap_or(name);
    let image = dir.join("russet.img");
    std::fs::copy(dir.join("before.img"), &image).unwrap();
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(&image).unwrap())).unwrap());
    let key = (op != name).then(|| {
        let (_, sb) = container.volume_superblocks().unwrap().remove(0);
        unlock(&container, &sb, PASSPHRASE, None).unwrap()
    });
    let copy = |k: &VolumeKey| VolumeKey::from_bytes(*k.bytes());
    let info = container.volumes().unwrap().remove(0);
    let check_full = |container: &Container, key: Option<VolumeKey>| {
        let keys: Vec<_> = key.into_iter().map(|key| (info.index, key)).collect();
        let report = check::full(container, &keys);
        assert!(report.is_clean(), "{name}: {report:?}");
    };
    check_full(&container, key.as_ref().map(copy));
    for checkpoint in ["after.img", "open.img"] {
        let path = dir.join(checkpoint);
        if path.exists() {
            let reference = Container::open(Arc::new(FileDevice::open(path).unwrap())).unwrap();
            check_full(&reference, key.as_ref().map(copy));
        }
    }
    let volume = Volume::open(container, &info, key.as_ref().map(copy), None).unwrap();
    let find = |path: &str| {
        path.split('/').fold(volume.root(), |dir, name| {
            volume.lookup(dir, name.as_bytes()).unwrap().unwrap().id
        })
    };
    let (a, b) = (find("a"), find("b"));
    let file = if op == "write-last-clone" {
        find("a/clone")
    } else {
        find("a/file")
    };
    let empty = find("a/empty");
    let dir_inode = find("a/dir");
    let clone = volume.lookup(a, b"clone").unwrap().map(|entry| entry.id);
    let special = op
        .strip_prefix("link-")
        .map(|kind| volume.lookup(a, kind.as_bytes()).unwrap().unwrap().id);
    // The compressed ops' files and their sizes.
    let compressed: Vec<_> = [&b"inline"[..], b"fork"]
        .into_iter()
        .filter_map(|name| volume.lookup(a, name).unwrap())
        .map(|entry| (entry.id, volume.inode(entry.id).unwrap().size))
        .collect();
    drop(volume);

    let mut session = Session::open_image_keyed(&image, key).unwrap();
    // The census baselines are 40 MiB, below the step A floor.
    let mut tx = session.begin_with_floor(0).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let mut staged = Vec::new();
    let rename = |session: &Session<_>, tx: &mut _, staged: &mut _, from, to| {
        ops::rename(session, tx, staged, from, to, false, now).map(drop)
    };
    let set = |session: &mut Session<_>, tx: &mut _, name: &[u8], value: &[u8]| {
        let change = XattrChange::Set(value);
        ops::change_xattr(session, tx, &mut Vec::new(), file, name, change, now)
    };
    // Each value as random as macOS's, so that nothing about it compresses.
    let large = |len| russet_model::content::data(now, len);
    let times = |mtime| AttrChange {
        atime: Some(mtime),
        mtime: Some(mtime),
        ..AttrChange::default()
    };
    let result = {
        let tx = &mut tx;
        match op {
            "create" => ops::create(tx, &mut staged, a, b"new", 0o644, now).map(drop),
            "mkdir" => ops::mkdir(tx, &mut staged, a, b"newdir", 0o755, now).map(drop),
            "symlink" => ops::symlink(tx, &mut staged, a, b"newlink", b"file", now).map(drop),
            "write-1" | "write-4k" | "write-1m" => {
                let len = match op {
                    "write-1" => 1,
                    "write-4k" => 4096,
                    _ => 1024 * 1024,
                };
                ops::write(&mut session, tx, &mut staged, empty, 0, &large(len), now).map(drop)
            }
            "truncate" => ops::truncate(&mut session, tx, &mut staged, file, 2, now),
            "write-cloned" => {
                ops::write(&mut session, tx, &mut staged, clone.unwrap(), 0, b"Q", now).map(drop)
            }
            "write-clone-source" | "write-last-sharer" | "write-last-clone" => {
                ops::write(&mut session, tx, &mut staged, file, 4097, b"Q", now).map(drop)
            }
            "truncate-clone" | "truncate-clone-zero" | "truncate-clone-grow" => {
                let len = match op {
                    "truncate-clone" => 8193,
                    "truncate-clone-zero" => 0,
                    _ => 16401,
                };
                ops::truncate(&mut session, tx, &mut staged, clone.unwrap(), len, now)
            }
            "unlink" => ops::unlink(&session, tx, &mut staged, a, b"file", now).map(drop),
            "rmdir" => ops::rmdir(&session, tx, &mut staged, a, b"dir", now).map(|removed| {
                assert_eq!(removed, dir_inode);
            }),
            // As census-op.sh makes them: modes from macOS's umask of 022, devices 3, 2
            // and 1, 5 in macOS's encoding, major << 24 | minor.
            "mkfifo" => ops::mknod(
                tx,
                &mut staged,
                a,
                b"newfifo",
                SpecialNode::Fifo,
                0o644,
                now,
            )
            .map(drop),
            "mknod-chardev" => {
                let node = SpecialNode::CharDev(0x0300_0002);
                ops::mknod(tx, &mut staged, a, b"newchar", node, 0o644, now).map(drop)
            }
            "mknod-blockdev" => {
                let node = SpecialNode::BlockDev(0x0100_0005);
                ops::mknod(tx, &mut staged, a, b"newblock", node, 0o644, now).map(drop)
            }
            "socket" => ops::mknod(
                tx,
                &mut staged,
                a,
                b"newsocket",
                SpecialNode::Socket,
                0o755,
                now,
            )
            .map(drop),
            "compressed-append-lzvn" | "compressed-append-zlib" => {
                compressed.iter().try_for_each(|&(id, size)| {
                    ops::write(&mut session, tx, &mut staged, id, size, b"!", now).map(drop)
                })
            }
            "compressed-truncate-zero-lzvn" | "compressed-truncate-zero-zlib" => compressed
                .iter()
                .try_for_each(|&(id, _)| ops::truncate(&mut session, tx, &mut staged, id, 0, now)),
            "link" => ops::link(&session, tx, &mut staged, file, b, b"hardlink", now).map(drop),
            "relink" => ops::link(&session, tx, &mut staged, file, b, b"again", now).map(drop),
            "rename-within" => rename(&session, tx, &mut staged, (a, b"file"), (a, b"renamed")),
            "rename-across" => rename(&session, tx, &mut staged, (a, b"file"), (b, b"file")),
            "rename-over" => rename(&session, tx, &mut staged, (a, b"file"), (a, b"empty")),
            "docid-rename-over" | "docid-rename-linked" => {
                rename(&session, tx, &mut staged, (a, b"new"), (a, b"file"))
            }
            "docid-rename-source" | "docid-rename-both" => {
                rename(&session, tx, &mut staged, (a, b"file"), (a, b"empty"))
            }
            "docid-rename-both-linked" => {
                rename(&session, tx, &mut staged, (a, b"empty"), (a, b"file"))
            }
            "docid-rename-dir" | "docid-rename-dir-both" => {
                rename(&session, tx, &mut staged, (a, b"dir"), (a, b"newdir"))
            }
            "docid-rename-dir-over" => {
                rename(&session, tx, &mut staged, (a, b"newdir"), (a, b"dir"))
            }
            "docid-rename-dir-within" => {
                rename(&session, tx, &mut staged, (a, b"dir"), (a, b"renamed"))
            }
            "docid-unlink" | "docid-unlink-linked" => {
                ops::unlink(&session, tx, &mut staged, a, b"file", now).map(drop)
            }
            "docid-unlink-open" => {
                let unlinked =
                    ops::unlink_open(&session, tx, &mut staged, a, b"file", now).unwrap();
                assert_eq!(unlinked.inode, file);
                assert!(unlinked.retained);
                Ok(())
            }
            "docid-rename-open" => {
                let renamed = ops::rename(
                    &session,
                    tx,
                    &mut staged,
                    (a, b"new"),
                    (a, b"file"),
                    RenameOptions {
                        keep_target: true,
                        ..RenameOptions::default()
                    },
                    now,
                )
                .unwrap()
                .unwrap();
                assert_eq!(renamed.replaced, Some(file));
                assert!(renamed.retained);
                Ok(())
            }
            "rename-link-primary" => rename(&session, tx, &mut staged, (a, b"file"), (a, b"moved")),
            "rename-link-other" => rename(&session, tx, &mut staged, (b, b"twin"), (b, b"moved")),
            "rename-over-linked" => rename(&session, tx, &mut staged, (a, b"empty"), (b, b"twin")),
            "unlink-linked" => ops::unlink(&session, tx, &mut staged, a, b"file", now).map(drop),
            "setxattr-small" => set(&mut session, tx, b"user.small", b"s"),
            "setxattr-large" => set(&mut session, tx, b"user.large", &large(8192)),
            "setxattr-replace-large" => set(&mut session, tx, b"user.large", &large(12288)),
            "setxattr-embedded-large" => set(&mut session, tx, b"user.x", &large(8192)),
            "removexattr" | "removexattr-large" => {
                let name: &[u8] = if op == "removexattr" {
                    b"user.x"
                } else {
                    b"user.large"
                };
                let change = XattrChange::Remove;
                ops::change_xattr(&mut session, tx, &mut Vec::new(), file, name, change, now)
            }
            "chmod" => {
                let change = AttrChange {
                    mode: Some(0o600),
                    ..AttrChange::default()
                };
                ops::setattr(tx, &mut staged, file, change, now).map(drop)
            }
            // touch -t 200001020304.05, in UTC.
            "utimens" => {
                ops::setattr(tx, &mut staged, file, times(946_782_245_000_000_000), now).map(drop)
            }
            op => {
                let (action, kind) = op.rsplit_once('-').unwrap();
                match action {
                    "link" => ops::link(
                        &session,
                        tx,
                        &mut staged,
                        special.unwrap(),
                        b,
                        b"hardlink",
                        now,
                    )
                    .map(drop),
                    "rename-link" => rename(
                        &session,
                        tx,
                        &mut staged,
                        (a, kind.as_bytes()),
                        (a, b"moved"),
                    ),
                    "unlink" | "unlink-linked" => {
                        ops::unlink(&session, tx, &mut staged, a, kind.as_bytes(), now).map(drop)
                    }
                    "unlink-last" => {
                        ops::unlink(&session, tx, &mut staged, b, b"hardlink", now).map(drop)
                    }
                    _ => panic!("no such op {op}"),
                }
            }
        }
    };
    result.unwrap();
    let prepared = session.prepare(tx, now).unwrap();
    session.commit(prepared, &staged, &[]).unwrap();
    if matches!(op, "docid-unlink-open" | "docid-rename-open") {
        check_full(session.committed(), session.reader_key());
        let volume = Volume::open(
            session.committed().clone(),
            &info,
            session.reader_key(),
            None,
        )
        .unwrap();
        let mut bytes = [0; 6];
        assert_eq!(volume.read(file, 0, &mut bytes).unwrap(), bytes.len());
        assert_eq!(&bytes, b"hello\n");
        if op == "docid-unlink-open" {
            std::fs::copy(&image, dir.join("russet-open.img")).unwrap();
        }

        let mut tx = session.begin_with_floor(0).unwrap();
        ops::reap_unlinked(&session, &mut tx, &mut staged, file, now).unwrap();
        let prepared = session.prepare(tx, now).unwrap();
        session.commit(prepared, &staged, &[]).unwrap();
    }
    check_full(session.committed(), session.reader_key());
    session.close_clean().unwrap();
    drop(session);
    std::fs::remove_file(rollback_path(&image)).unwrap();
}

/// The census operations russet performs, as `harness/guest/census-op.sh` names them.
const OPS: &[&str] = &[
    "create",
    "mkdir",
    "symlink",
    "write-1",
    "write-4k",
    "write-1m",
    "truncate",
    "write-cloned",
    "write-clone-source",
    "write-last-sharer",
    "write-last-clone",
    "truncate-clone",
    "truncate-clone-zero",
    "truncate-clone-grow",
    "unlink",
    "rmdir",
    "mkfifo",
    "mknod-chardev",
    "mknod-blockdev",
    "socket",
    "unlink-fifo",
    "unlink-socket",
    "unlink-chardev",
    "unlink-blockdev",
    "compressed-append-lzvn",
    "compressed-append-zlib",
    "compressed-truncate-zero-lzvn",
    "compressed-truncate-zero-zlib",
    "link",
    "relink",
    "rename-within",
    "rename-across",
    "rename-over",
    "docid-rename-over",
    "docid-rename-linked",
    "docid-rename-source",
    "docid-rename-both",
    "docid-rename-both-linked",
    "docid-rename-dir",
    "docid-rename-dir-over",
    "docid-rename-dir-within",
    "docid-rename-dir-both",
    "docid-unlink",
    "docid-unlink-linked",
    "docid-unlink-open",
    "docid-rename-open",
    "rename-link-primary",
    "rename-link-other",
    "rename-over-linked",
    "unlink-linked",
    "setxattr-small",
    "setxattr-large",
    "setxattr-replace-large",
    "setxattr-embedded-large",
    "removexattr",
    "removexattr-large",
    "chmod",
    "utimens",
    "enc-create",
    "enc-mkfifo",
    "enc-mknod-chardev",
    "enc-mknod-blockdev",
    "enc-socket",
    "enc-unlink-fifo",
    "enc-docid-rename-over",
    "enc-docid-rename-linked",
    "enc-docid-rename-both-linked",
    "enc-docid-rename-dir",
    "enc-docid-rename-dir-over",
    "enc-docid-rename-dir-within",
    "enc-docid-rename-dir-both",
    "enc-docid-unlink",
    "enc-docid-unlink-linked",
    "enc-docid-unlink-open",
];

#[test]
#[ignore = "needs RUSSET_CENSUS, the results of harness/census.sh"]
fn russet_performs_each_census_operation() {
    let root = std::env::var_os("RUSSET_CENSUS").expect("RUSSET_CENSUS");
    let mut ops: Vec<_> = OPS.iter().map(|&op| op.to_owned()).collect();
    for prefix in ["", "enc-"] {
        for kind in ["fifo", "socket", "chardev", "blockdev"] {
            for action in ["link", "unlink-linked", "unlink-last", "rename-link"] {
                ops.push(format!("{prefix}{action}-{kind}"));
            }
        }
    }
    for vm in std::fs::read_dir(&root).unwrap() {
        let vm = vm.unwrap().path();
        for op in &ops {
            let dir = vm.join(op);
            if dir.join("before.img").exists() {
                apply(&dir, op);
            }
        }
    }
}
