use std::io::Read;
use std::sync::Arc;

use flate2::read::GzDecoder;
use russet_core::ondisk::catalog::{InodeVal, ROOT_DIR_INO_NUM, TYPE_INODE};
use russet_core::{BlockDevice, Container, FileKind, MemDevice, Volume};

use super::*;
use crate::commit::Session;
use crate::device::DryRunDevice;

// After the fixtures were made.
const NOW: u64 = 1_795_600_000_000_000_000;
const ROOT: InodeId = InodeId(ROOT_DIR_INO_NUM);

fn image(gz: &[u8]) -> Vec<u8> {
    let mut image = Vec::new();
    GzDecoder::new(gz).read_to_end(&mut image).unwrap();
    image
}

/// A dry-run session on plain-ci (case-insensitive) or plain-cs-100 (case-sensitive).
fn session(case_sensitive: bool) -> Session<DryRunDevice<MemDevice>> {
    let gz: &[u8] = if case_sensitive {
        include_bytes!("../../../../fixtures/out/plain-cs-100.img.gz")
    } else {
        include_bytes!("../../../../fixtures/out/plain-ci.img.gz")
    };
    Session::dry_run(MemDevice::new(image(gz))).unwrap()
}

fn volume(container: &Arc<Container>) -> Volume {
    let info = container.volumes().unwrap().remove(0);
    Volume::open(container.clone(), &info, None, None).unwrap()
}

fn errno<T: std::fmt::Debug>(result: Result<T, Error>) -> i32 {
    result.unwrap_err().errno()
}

#[test]
fn names_that_exist_under_the_volume_rules_are_refused() {
    let session = session(false);
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    // `files` is in plain-ci's root; the volume is case-insensitive.
    for name in ["files", "FILES", "Files"] {
        assert_eq!(
            errno(create(
                &mut tx,
                &mut staged,
                ROOT,
                name.as_bytes(),
                0o644,
                NOW
            )),
            libc::EEXIST
        );
    }
    create(&mut tx, &mut staged, ROOT, b"readme", 0o644, NOW).unwrap();
    assert_eq!(
        errno(mkdir(&mut tx, &mut staged, ROOT, b"README", 0o755, NOW)),
        libc::EEXIST
    );
    let nfc = "Caf\u{e9}".as_bytes();
    let nfd = "Cafe\u{301}".as_bytes();
    mkdir(&mut tx, &mut staged, ROOT, nfc, 0o755, NOW).unwrap();
    assert_eq!(
        errno(create(&mut tx, &mut staged, ROOT, nfc, 0o644, NOW)),
        libc::EEXIST
    );
    assert_eq!(
        errno(symlink(&mut tx, &mut staged, ROOT, nfd, b"x", NOW)),
        libc::EEXIST
    );
    assert_eq!(
        errno(create(
            &mut tx,
            &mut staged,
            ROOT,
            "CAF\u{c9}".as_bytes(),
            0o644,
            NOW
        )),
        libc::EEXIST
    );
}

#[test]
fn a_case_sensitive_volume_keeps_case_but_not_normalisation_apart() {
    let session = session(true);
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    // plain-cs-100 holds Case.txt and case.txt.
    assert_eq!(
        errno(create(&mut tx, &mut staged, ROOT, b"Case.txt", 0o644, NOW)),
        libc::EEXIST
    );
    create(&mut tx, &mut staged, ROOT, b"CASE.TXT", 0o644, NOW).unwrap();
    create(&mut tx, &mut staged, ROOT, b"readme", 0o644, NOW).unwrap();
    create(&mut tx, &mut staged, ROOT, b"README", 0o644, NOW).unwrap();
    create(
        &mut tx,
        &mut staged,
        ROOT,
        "Caf\u{e9}".as_bytes(),
        0o644,
        NOW,
    )
    .unwrap();
    assert_eq!(
        errno(create(
            &mut tx,
            &mut staged,
            ROOT,
            "Cafe\u{301}".as_bytes(),
            0o644,
            NOW
        )),
        libc::EEXIST
    );
}

#[test]
fn bad_names_and_targets_are_refused_with_their_errno() {
    let session = session(false);
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    let long = vec![b'a'; NAME_MAX + 1];
    let cases: [(&[u8], i32); 8] = [
        (b"", libc::EINVAL),
        (b".", libc::EINVAL),
        (b"..", libc::EINVAL),
        (b"a/b", libc::EINVAL),
        (b"a\0b", libc::EINVAL),
        (&long, libc::ENAMETOOLONG),
        ("\u{11f00}".as_bytes(), libc::EILSEQ),
        (b"\xff", libc::EILSEQ),
    ];
    for (name, want) in cases {
        assert_eq!(
            errno(create(&mut tx, &mut staged, ROOT, name, 0o644, NOW)),
            want,
            "{name:?}"
        );
    }
    create(&mut tx, &mut staged, ROOT, &long[..NAME_MAX], 0o644, NOW).unwrap();
    assert_eq!(
        errno(symlink(&mut tx, &mut staged, ROOT, b"l", b"", NOW)),
        libc::ENOENT
    );
    assert_eq!(
        errno(symlink(&mut tx, &mut staged, ROOT, b"l", b"a\0b", NOW)),
        libc::EINVAL
    );
    let target = vec![b't'; XATTR_MAX_EMBEDDED];
    assert_eq!(
        errno(symlink(&mut tx, &mut staged, ROOT, b"l", &target, NOW)),
        libc::ENAMETOOLONG
    );
    symlink(&mut tx, &mut staged, ROOT, b"l", &target[1..], NOW).unwrap();
    assert!(tx.catalog().info().longest_val.get() as usize > target.len());
}

#[test]
fn parents_must_be_directories_that_may_change() {
    let session = session(false);
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    let file = create(&mut tx, &mut staged, ROOT, b"plain", 0o644, NOW).unwrap();
    assert_eq!(
        errno(create(&mut tx, &mut staged, file, b"x", 0o644, NOW)),
        libc::ENOTDIR
    );
    assert_eq!(
        errno(mkdir(
            &mut tx,
            &mut staged,
            InodeId(1 << 40),
            b"x",
            0o755,
            NOW
        )),
        libc::ENOENT
    );
    for flag in [
        crate::eligibility::INODE_MAINTAIN_DIR_STATS,
        crate::eligibility::INODE_IS_PURGEABLE,
    ] {
        let dir = mkdir(
            &mut tx,
            &mut staged,
            ROOT,
            format!("d{flag}").as_bytes(),
            0o755,
            NOW,
        )
        .unwrap();
        let key = key_header(dir.0, TYPE_INODE);
        let mut value = tx.catalog().get(&key).unwrap().unwrap().value.unwrap();
        let (raw, _) = InodeVal::mut_from_prefix(&mut value).unwrap();
        raw.internal_flags = (raw.internal_flags.get() | flag).into();
        tx.catalog_mut().replace(&key, Some(value)).unwrap();
        assert_eq!(
            errno(create(&mut tx, &mut staged, dir, b"x", 0o644, NOW)),
            libc::EPERM
        );
    }
}

#[test]
fn the_three_creations_commit_and_read_back_as_staged() {
    let mut session = session(false);
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    let before = volume(session.committed()).inode(ROOT).unwrap();
    let dir = mkdir(&mut tx, &mut staged, ROOT, b"new", 0o750, NOW).unwrap();
    create(&mut tx, &mut staged, dir, b"file", 0o640, NOW).unwrap();
    symlink(&mut tx, &mut staged, dir, b"link", b"../file", NOW).unwrap();
    let prepared = session.prepare(tx, NOW).unwrap();
    session.commit(prepared, &staged, &[]).unwrap();
    let mut mine = SessionCreated::default();
    mine.extend(&staged);
    let created = staged;

    let v = volume(session.committed());
    for c in &created {
        assert!(mine.contains(c.inode.id));
        let entry = v.lookup(c.parent, &c.name).unwrap().unwrap();
        assert_eq!(v.inode(entry.id).unwrap(), c.inode);
    }
    assert_eq!(created[0].inode.kind, FileKind::Dir);
    assert_eq!(created[0].inode.nlink, 4);
    assert_eq!(v.read_link(created[2].inode.id).unwrap(), b"../file");
    let root = v.inode(ROOT).unwrap();
    assert_eq!(root.nlink, before.nlink + 1);
    assert_eq!(root.mtime_ns, NOW as i64);
    let sb = v.superblock();
    let old = volume(&Arc::new(
        Container::open(Arc::new(MemDevice::new(image(include_bytes!(
            "../../../../fixtures/out/plain-ci.img.gz"
        )))) as Arc<dyn BlockDevice>)
        .unwrap(),
    ));
    let was = old.superblock();
    assert_eq!(sb.num_directories.get(), was.num_directories.get() + 1);
    assert_eq!(sb.num_files.get(), was.num_files.get() + 1);
    assert_eq!(sb.num_symlinks.get(), was.num_symlinks.get() + 1);
    assert_eq!(sb.next_obj_id.get(), was.next_obj_id.get() + 3);
}

#[test]
#[ignore = "writes disposable images for harness/experiments/long-symlinks"]
fn long_symlink_census_images() {
    let output = std::path::PathBuf::from(std::env::var_os("RUSSET_LONG_SYMLINKS").unwrap());
    std::fs::create_dir_all(&output).unwrap();
    let baseline = image(include_bytes!(
        "../../../../fixtures/out/plain-cs-100.img.gz"
    ));
    let endpoint = b"files/size-0";
    for (layout, length, stream_flags) in [
        ("embedded", 1023, None),
        ("embedded", 1024, None),
        ("embedded", 2000, None),
        ("embedded", 3803, None),
        ("streamed", 4095, Some(0x15)),
        ("streamed-system", 4095, Some(0x05)),
    ] {
        let pad = length - endpoint.len();
        let mut target = b"./".repeat(pad / 2);
        target.extend_from_slice(&b"/"[..pad % 2]);
        target.extend_from_slice(endpoint);
        let path = output.join(format!("{layout}-{length}.img"));
        std::fs::write(&path, &baseline).unwrap();
        let mut session = Session::open_image(&path).unwrap();
        let mut tx = session.begin().unwrap();
        let mut staged = Vec::new();
        // With its NUL, the placeholder is the size of an XattrDstream.
        let stub = [b'X'; std::mem::size_of::<russet_core::ondisk::catalog::XattrDstream>() - 1];
        let id = symlink(
            &mut tx,
            &mut staged,
            ROOT,
            b"long-link",
            if stream_flags.is_some() {
                &stub
            } else {
                &target
            },
            NOW,
        )
        .unwrap();
        let swap = stream_flags.map(|flags| {
            let mut data = target.clone();
            data.push(0);
            let name = b"user.census";
            change_xattr(
                &mut session,
                &mut tx,
                &mut staged,
                id,
                name,
                XattrChange::Set(&data),
                NOW,
            )
            .unwrap();
            let key = xattr::key(id, name).unwrap();
            let stream = tx.catalog().get(&key).unwrap().unwrap().value.unwrap();
            let mut symlink_stream = stream.clone();
            let (head, _) = XattrVal::mut_from_prefix(&mut symlink_stream).unwrap();
            head.flags = flags.into();
            let mut value = stub.to_vec();
            value.push(0);
            [
                (
                    xattr::embedded(&value, XATTR_FILE_SYSTEM_OWNED).unwrap(),
                    symlink_stream,
                ),
                (stream, xattr::embedded(&value, 0).unwrap()),
            ]
        });
        let prepared = session.prepare(tx, NOW).unwrap();
        // Save only the leaf blocks containing the two equal-length records. Swap
        // their layout offline after the checked commit, in these test images only.
        let mut edits = Vec::new();
        if let Some(swap) = swap {
            let mut changed = 0;
            for object in &prepared.objects {
                let mut bytes = object.bytes.clone();
                for (before, after) in &swap {
                    assert_eq!(before.len(), after.len());
                    if let Some(at) = object.bytes.windows(before.len()).position(|w| w == before) {
                        bytes[at..at + after.len()].copy_from_slice(after);
                        changed += 1;
                    }
                }
                if bytes[..] != object.bytes[..] {
                    let sum = russet_core::checksum::fletcher64(&bytes[8..]);
                    bytes[..8].copy_from_slice(&sum.to_le_bytes());
                    edits.push((object.block * bytes.len() as u64, bytes));
                }
            }
            assert_eq!(changed, 2);
        }
        session.commit(prepared, &staged, &[]).unwrap();
        session.close_clean().unwrap();
        drop(session);
        let disk = russet_core::FileDevice::open_image_rw(&path).unwrap();
        for (offset, bytes) in edits {
            disk.write_at(offset, &bytes).unwrap();
        }
        let container = Arc::new(Container::open(Arc::new(disk)).unwrap());
        assert_eq!(volume(&container).read_link(id).unwrap(), target);
    }
}

#[test]
fn the_checker_refuses_a_symlink_whose_target_differs_from_the_staged_one() {
    let mut session = session(false);
    let mut tx = session.begin().unwrap();
    let mut staged = Vec::new();
    symlink(&mut tx, &mut staged, ROOT, b"link", b"there", NOW).unwrap();
    staged[0].symlink = Some(b"elsewhere".to_vec());
    let prepared = session.prepare(tx, NOW).unwrap();
    let err = session.commit(prepared, &staged, &[]).unwrap_err();
    assert!(
        format!("{err}").contains("symlink target attribute differs"),
        "{err}"
    );
}
