//! One test per refusal that can be forged: a fixture is copied into memory, one flag or
//! feature bit is set and its block's checksum recomputed, and both the library's
//! `Unsupported` variant and the exit code of `russet verify` are checked.
#![allow(clippy::unwrap_used)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::mem::offset_of;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use common::forge::{BLOCK, block, patch_u32, patch_u64, restamp};
use russet_core::crypto::Xts;
use russet_core::crypto::xts::first_unit;
use russet_core::ondisk::{ApfsSuperblock, NxSuperblock, OmapPhys};
use russet_core::{
    BlockDevice, Container, Error, FileDevice, MemDevice, Unsupported, Volume, VolumeSelector,
    checksum,
};

const NX_INCOMPAT_FUSION: u64 = 0x100;
const XP_NONCONTIGUOUS: u32 = 0x8000_0000;
const APFS_INCOMPAT_INCOMPLETE_RESTORE: u64 = 0x10;
const FS_ONEKEY: u64 = 0x8;
const OMAP_ENCRYPTING: u32 = 0x2;
const HARDWARE_BOUND: &str = "this volume's keys are held by the Secure Enclave of the Mac \
                              that created it and cannot be unlocked on another machine";

fn image(name: &str) -> Vec<u8> {
    std::fs::read(common::fixture(name)).unwrap()
}

fn container(image: &[u8]) -> Container {
    Container::open(Arc::new(MemDevice::new(image.to_vec()))).unwrap()
}

/// Block 0 and every checkpoint superblock in the descriptor area.
fn container_superblocks(image: &[u8]) -> Vec<u64> {
    let c = container(image);
    let sb = c.superblock();
    let base = sb.xp_desc_base.get();
    let area = base..base + u64::from(sb.xp_desc_blocks.get());
    let is_nxsb = |at: u64| {
        let b = &image[at as usize * BLOCK..][..BLOCK];
        b[24] == 1 && b[32..36] == *b"NXSB" && checksum::verify(b)
    };
    std::iter::once(0)
        .chain(area.filter(|&at| is_nxsb(at)))
        .collect()
}

/// The physical address of volume `index`'s superblock.
fn volume_superblock(image: &[u8], index: usize) -> u64 {
    let c = container(image);
    let oid = c.superblock().fs_oid[index].get();
    c.omap().lookup(oid, c.xid()).unwrap().unwrap().paddr
}

/// Opens the first volume as `russet verify` does, without a key.
fn open(image: Vec<u8>) -> Error {
    let container = Container::open(Arc::new(MemDevice::new(image)));
    let container = Arc::new(match container {
        Ok(container) => container,
        Err(err) => return err,
    });
    let volume = common::first_volume(&container);
    Volume::open(container, &volume, None, None).err().unwrap()
}

/// `russet <command> <image file> [--manifest <manifest of fixture>]`.
fn russet(command: &str, name: &str, image: &[u8], fixture: &str) -> Output {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("refused-{name}.img"));
    std::fs::write(&path, image).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_russet"));
    cmd.arg(command).arg(&path);
    if command == "verify" {
        let manifest = format!("fixtures/out/{fixture}.manifest.json");
        cmd.arg("--manifest")
            .arg(common::workspace().join(manifest));
    }
    let out = cmd.output().unwrap();
    println!("{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_file(path).unwrap();
    out
}

/// Asserts that opening `image`, forged from `fixture`, is refused with `want`, and that
/// `russet verify` exits with `code` and a one-line message.
fn assert_refused(fixture: &str, image: Vec<u8>, want: Unsupported, code: i32) {
    let name = format!("{want:?}");
    let out = russet("verify", &name, &image, fixture);
    match open(image) {
        Error::Unsupported(got) => assert_eq!(got, want),
        err => panic!("{name}: {err}"),
    }
    assert_eq!(out.status.code(), Some(code), "{name}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr, format!("russet: {want}\n"), "{name}");
}

#[test]
fn a_device_without_a_container_is_not_apfs() {
    assert_refused("plain-cs", vec![0; 1 << 20], Unsupported::NotApfs, 3);
}

#[test]
fn container_features_are_refused() {
    for (bits, want) in [
        (NX_INCOMPAT_FUSION, Unsupported::Fusion),
        (0x400, Unsupported::UnknownContainerFeature(0x400)),
    ] {
        let mut image = image("plain-cs");
        for at in container_superblocks(&image) {
            let offset = offset_of!(NxSuperblock, incompatible_features);
            patch_u64(&mut image, at, offset, |f| f | bits);
        }
        assert_refused("plain-cs", image, want, 3);
    }
}

#[test]
fn a_non_contiguous_checkpoint_data_area_is_refused() {
    let mut image = image("plain-cs");
    let offset = offset_of!(NxSuperblock, xp_data_blocks);
    patch_u32(&mut image, 0, offset, |n| n | XP_NONCONTIGUOUS);
    assert_refused("plain-cs", image, Unsupported::NonContiguousCheckpoint, 3);
}

#[test]
fn a_container_without_a_valid_checkpoint_is_refused() {
    let mut image = image("plain-cs");
    for at in container_superblocks(&image).into_iter().skip(1) {
        block(&mut image, at)[200] ^= 1;
    }
    assert_refused("plain-cs", image, Unsupported::NoValidCheckpoint, 3);
}

#[test]
fn volume_features_are_refused() {
    for (bits, want) in [
        (0x1000, Unsupported::UnknownVolumeFeature(0x1000)),
        (
            APFS_INCOMPAT_INCOMPLETE_RESTORE,
            Unsupported::IncompleteRestore,
        ),
    ] {
        let mut image = image("plain-cs");
        let at = volume_superblock(&image, 0);
        let offset = offset_of!(ApfsSuperblock, incompatible_features);
        patch_u64(&mut image, at, offset, |f| f | bits);
        assert_refused("plain-cs", image, want, 3);
    }
}

#[test]
fn an_encrypted_volume_without_the_one_key_flag_has_per_file_keys() {
    let mut image = image("enc-new");
    let at = volume_superblock(&image, 0);
    let offset = offset_of!(ApfsSuperblock, fs_flags);
    patch_u64(&mut image, at, offset, |f| f & !FS_ONEKEY);
    assert_refused("enc-new", image, Unsupported::PerFileKeys, 3);
}

#[test]
fn an_object_map_being_encrypted_is_refused() {
    let mut image = image("plain-cs");
    let omap = container(&image)
        .volume_superblock_at(0)
        .unwrap()
        .omap_oid
        .get();
    let offset = offset_of!(OmapPhys, flags);
    patch_u32(&mut image, omap, offset, |f| f | OMAP_ENCRYPTING);
    assert_refused("plain-cs", image, Unsupported::EncryptionInTransition, 3);
}

/// The hardware flag is forged in the wrapped volume key of `enc-new`'s container
/// keybag, which is then stored decrypted: the reader takes a keybag that is already a
/// valid object as it is.
#[test]
fn a_key_record_with_the_hardware_flag_is_refused_with_its_message() {
    let mut image = image("enc-new");
    let c = container(&image);
    let (start, count) = (c.keylocker().start.get(), c.keylocker().block_count.get());
    let uuid = c.uuid();
    let volume_uuid = c.volume_superblock_at(0).unwrap().uuid;
    let bag = &mut image[start as usize * BLOCK..][..count as usize * BLOCK];
    Xts::new(&uuid, &uuid).decrypt_units(first_unit(start, BLOCK as u32), bag);
    assert!(checksum::verify(bag), "the keybag decrypts");
    // In the key blob, field 81 (the volume UUID) is followed by field 82, whose first
    // byte holds the hardware flag.
    let pattern = [&[0x81, 0x10][..], &volume_uuid, &[0x82]].concat();
    let at = bag
        .windows(pattern.len())
        .position(|w| w == pattern)
        .unwrap();
    bag[at + pattern.len() + 1] |= 1;
    if count == 1 {
        restamp(&mut image, start);
    } else {
        let sum = checksum::fletcher64(&bag[8..]);
        bag[..8].copy_from_slice(&sum.to_le_bytes());
    }

    let info = russet("info", "hardware-info", &image, "enc-new");
    assert!(info.status.success());
    let stdout = String::from_utf8_lossy(&info.stdout);
    assert!(
        stdout.contains(&format!("cannot be mounted: {HARDWARE_BOUND}")),
        "{stdout}"
    );
    assert_refused("enc-new", image, Unsupported::HardwareBound, 5);
    assert_eq!(Unsupported::HardwareBound.to_string(), HARDWARE_BOUND);
}

/// A device that reads `inner` with some blocks replaced, so the 1.2 GiB `multi` image
/// need not be read into memory.
struct Patched {
    inner: FileDevice,
    blocks: HashMap<u64, Vec<u8>>,
}

impl BlockDevice for Patched {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.inner.read_at(offset, buf)?;
        for (at, bytes) in &self.blocks {
            let start = at * BLOCK as u64;
            if start >= offset && start < offset + buf.len() as u64 {
                buf[(start - offset) as usize..][..BLOCK].copy_from_slice(bytes);
            }
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

#[test]
fn two_volumes_of_one_name_are_ambiguous() {
    let path = common::fixture("multi");
    let plain = Container::open(Arc::new(FileDevice::open(&path).unwrap())).unwrap();
    let oid = plain.superblock().fs_oid[1].get();
    let at = plain
        .omap()
        .lookup(oid, plain.xid())
        .unwrap()
        .unwrap()
        .paddr;
    let mut sb = plain.blocks().read(at, BLOCK, "").unwrap().to_vec();
    let name = &mut sb[offset_of!(ApfsSuperblock, volname)..][..256];
    name.fill(0);
    name[..7].copy_from_slice(b"MultiCI");
    let sum = checksum::fletcher64(&sb[8..]);
    sb[..8].copy_from_slice(&sum.to_le_bytes());

    let dev = Patched {
        inner: FileDevice::open(&path).unwrap(),
        blocks: HashMap::from([(at, sb)]),
    };
    let container = Container::open(Arc::new(dev)).unwrap();
    let err = container
        .find_volume(&VolumeSelector::Name("MultiCI".into()))
        .err();
    let want = Unsupported::AmbiguousName("MultiCI".into());
    assert!(
        matches!(err, Some(Error::Unsupported(ref got)) if *got == want),
        "{err:?}"
    );
    let by_index = container.find_volume(&VolumeSelector::Index(1)).unwrap();
    assert_eq!(by_index.name, "MultiCI");
}
