//! One test per refusal of `eligibility::eligible`, each on a fixture or a copy forged in
//! memory (one field changed and its block's checksum recomputed), and the fixtures'
//! own verdicts. The refusals no opened container can show (a Fusion bit, a
//! non-contiguous checkpoint area, several map blocks) are tested in the module itself.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::mem::offset_of;
use std::sync::Arc;

use common::forge::{BLOCK, block, patch_u32, patch_u64, restamp};
use russet_core::ondisk::object::TYPE_MASK;
use russet_core::ondisk::spaceman::{TYPE_REAPER, ZONES_OFFSET};
use russet_core::ondisk::{ApfsSuperblock, NxSuperblock};
use russet_core::{Container, EncryptionState, FileDevice, MemDevice, VolumeInfo, checksum};
use russet_write::eligibility::{
    Access, Eligible, Feature, Options, Refusal, SpaceShape, Target, eligible,
};

const IMAGE: Options = Options {
    target: Target::ImageFile,
    access: Access::Exclusive,
    allow_untested_writer: false,
};

fn image(name: &str) -> Vec<u8> {
    std::fs::read(common::fixture(name)).unwrap()
}

fn container(image: &[u8]) -> Container {
    Container::open(Arc::new(MemDevice::new(image.to_vec()))).unwrap()
}

/// The verdict on the first volume of `image`, without a key, as an image file.
fn judge(image: &[u8]) -> Result<Eligible, Vec<Refusal>> {
    let c = container(image);
    eligible(&c, &common::first_volume(&c), None, &IMAGE)
}

/// Asserts that `image` is refused for exactly `want`.
fn assert_refused(image: &[u8], want: &[Refusal]) {
    assert_eq!(judge(image).unwrap_err(), want);
}

/// Block 0 and every container superblock in the descriptor area.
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

/// Applies `f` to the `u64` at `offset` of every container superblock, so that block 0
/// stays equal to the newest checkpoint.
fn patch_containers(image: &mut [u8], offset: usize, f: impl Fn(u64) -> u64) {
    for at in container_superblocks(image) {
        patch_u64(image, at, offset, &f);
    }
}

/// The physical address of the first volume's superblock.
fn volume_superblock(image: &[u8]) -> u64 {
    let c = container(image);
    let oid = c.superblock().fs_oid[0].get();
    c.omap().lookup(oid, c.xid()).unwrap().unwrap().paddr
}

fn patch_volume(image: &mut [u8], offset: usize, f: impl Fn(u64) -> u64) {
    let at = volume_superblock(image);
    patch_u64(image, at, offset, f);
}

/// The address of the checkpoint's ephemeral object of type `kind`.
fn ephemeral(image: &[u8], kind: u32) -> u64 {
    let c = container(image);
    let m = c.checkpoint_mappings().iter();
    m.into_iter()
        .find(|m| m.type_and_flags.get() & TYPE_MASK == kind)
        .unwrap()
        .paddr
        .get()
}

fn space_manager(image: &[u8]) -> u64 {
    container(image).space_manager_object().unwrap().0
}

/// The `apfs_modified_by` entries of the first volume, set to `ids`.
fn set_modified_by(image: &mut [u8], ids: &[&str]) {
    let at = volume_superblock(image);
    let start = offset_of!(ApfsSuperblock, modified_by);
    let b = block(image, at);
    for (i, id) in ids.iter().enumerate() {
        let entry = &mut b[start + 48 * i..][..32];
        entry.fill(0);
        entry[..id.len()].copy_from_slice(id.as_bytes());
    }
    restamp(image, at);
}

fn feature(field: &'static str, bit: u64, name: Option<&'static str>) -> Refusal {
    Refusal::Feature {
        feature: Feature { field, bit, name },
    }
}

/// `plain-cs` and `gpt` have 40 MiB containers, below the 64 MiB floor.
fn low_space(image: &[u8]) -> Refusal {
    let c = container(image);
    let free = c.space_manager().unwrap().devices[0].free_count.get();
    Refusal::LowFreeSpace {
        free_mib: (free * 4096) >> 20,
        floor_mib: 64,
    }
}

#[test]
fn plain_ci_is_eligible() {
    let image = image("plain-ci");
    let c = container(&image);
    let admitted = eligible(&c, &common::first_volume(&c), None, &IMAGE).unwrap();
    assert_eq!((admitted.volume(), admitted.xid()), (0, c.xid()));
}

#[test]
fn plain_cs_and_gpt_are_refused_for_free_space_only() {
    for name in ["plain-cs", "gpt"] {
        let image = image(name);
        let refused = judge(&image).unwrap_err();
        assert_eq!(refused, [low_space(&image)], "{name}");
        assert!(matches!(
            refused[0],
            Refusal::LowFreeSpace {
                free_mib: 1..64,
                ..
            }
        ));
    }
    let message = low_space(&image("plain-cs")).to_string();
    assert!(
        message.ends_with(
            "under the floor of 64 MiB a writable mount keeps: 64 MiB or 2% of the \
             container, whichever is larger"
        ),
        "{message}"
    );
}

#[test]
fn multi_is_refused_for_its_three_volumes() {
    let c = Container::open(Arc::new(
        FileDevice::open(common::fixture("multi")).unwrap(),
    ))
    .unwrap();
    for v in c.volumes().unwrap() {
        let refused = eligible(&c, &v, None, &IMAGE).unwrap_err();
        assert_eq!(refused[0], Refusal::MultipleVolumes(3), "{}", v.name);
        let rest = &refused[1..];
        if v.encrypted {
            assert_eq!(rest, [Refusal::Locked], "{}", v.name);
        } else {
            assert_eq!(rest, [], "{}", v.name);
        }
    }
    assert_eq!(
        Refusal::MultipleVolumes(3).to_string(),
        "the container has 3 volumes, and russet writes only to a container with one; \
         move the volume to a container of its own on a Mac"
    );
}

/// Step B: a one-key volume is refused only while locked. The 40 MiB fixtures are below
/// the floor either way; `enc-rolled` also keeps APFS_INCOMPAT_ENC_ROLLED from its roll.
#[test]
fn enc_new_and_enc_rolled_are_refused_only_while_locked() {
    for (name, passphrase) in [
        ("enc-new", "test-passphrase-1"),
        ("enc-rolled", "test-passphrase-2"),
    ] {
        let image = image(name);
        let space = low_space(&image);
        assert_refused(&image, &[space.clone(), Refusal::Locked]);
        let c = container(&image);
        let v = common::first_volume(&c);
        let sb = c.volume_superblock_at(0).unwrap();
        let key = russet_core::unlock(&c, &sb, passphrase.as_bytes(), None).unwrap();
        let refused = eligible(&c, &v, Some(&key), &IMAGE).unwrap_err();
        assert_eq!(refused, [space], "{name}");
    }
    assert_eq!(
        Refusal::Encrypted.to_string(),
        "the volume is encrypted with more than one key, which this version does not write"
    );
    assert_eq!(
        Refusal::Locked.to_string(),
        "the volume is locked; unlock it to write to it"
    );
}

#[test]
fn a_forged_snapshot_count_is_refused() {
    // The `snapshots` fixture is not made yet (fixtures/README.md).
    let mut image = image("plain-ci");
    patch_volume(&mut image, offset_of!(ApfsSuperblock, num_snapshots), |_| 2);
    assert_refused(&image, &[Refusal::Snapshots(2)]);
    assert_eq!(
        Refusal::Snapshots(2).to_string(),
        "the volume has 2 snapshots; delete them on a Mac to write to it"
    );
}

#[test]
fn a_sealed_forgery_is_refused() {
    let mut image = image("plain-ci");
    let offset = offset_of!(ApfsSuperblock, incompatible_features);
    patch_volume(&mut image, offset, |f| f | 0x20);
    assert_refused(&image, &[Refusal::Sealed]);
    assert_eq!(
        Refusal::Sealed.to_string(),
        "the volume is sealed and can never be modified"
    );
}

#[test]
fn a_role_is_refused() {
    let mut image = image("plain-ci");
    let at = volume_superblock(&image);
    patch_u32(&mut image, at, offset_of!(ApfsSuperblock, role), |r| {
        r | 0x40
    });
    assert_refused(&image, &[Refusal::Role(0x40)]);
    assert_eq!(
        Refusal::Role(0x40).to_string(),
        "the volume has role 0x40, which macOS or the firmware owns; only volumes \
         without a role are written"
    );
}

#[test]
fn a_volume_group_is_refused() {
    let mut image = image("plain-ci");
    patch_volume(
        &mut image,
        offset_of!(ApfsSuperblock, volume_group_id),
        |_| 7,
    );
    assert_refused(&image, &[Refusal::VolumeGroup]);
    assert_eq!(
        Refusal::VolumeGroup.to_string(),
        "the volume belongs to a volume group, which only macOS modifies"
    );
}

#[test]
fn a_pending_revert_is_refused() {
    let mut image = image("plain-ci");
    patch_volume(&mut image, offset_of!(ApfsSuperblock, revert_to_xid), |_| 3);
    assert_refused(&image, &[Refusal::RevertPending]);
    assert_eq!(
        Refusal::RevertPending.to_string(),
        "a revert to a snapshot is pending; mount the volume on a Mac to finish it"
    );
}

#[test]
fn an_encryption_transition_is_refused() {
    let mut image = image("plain-ci");
    patch_volume(&mut image, offset_of!(ApfsSuperblock, er_state_oid), |_| {
        0x400
    });
    assert_refused(&image, &[Refusal::EncryptionTransition]);
    assert_eq!(
        Refusal::EncryptionTransition.to_string(),
        "encryption, decryption or key rolling is in progress; let it finish on a Mac"
    );
}

#[test]
fn per_file_keys_are_refused() {
    let mut image = image("enc-new");
    patch_volume(&mut image, offset_of!(ApfsSuperblock, fs_flags), |f| {
        f & !0x8
    });
    let refused = judge(&image).unwrap_err();
    assert!(refused.contains(&Refusal::PerFileKeys), "{refused:?}");
    assert_eq!(
        Refusal::PerFileKeys.to_string(),
        "the volume encrypts each file with its own key, which russet cannot write"
    );
}

#[test]
fn hardware_crypto_is_refused() {
    // The encryption state is the reader's classification; refusals.rs forges the key
    // blob behind it. Here the state is given as the reader would report it.
    let image = image("plain-ci");
    let c = container(&image);
    let v = VolumeInfo {
        encryption: EncryptionState::HardwareBound,
        ..common::first_volume(&c)
    };
    let refused = eligible(&c, &v, None, &IMAGE).unwrap_err();
    assert_eq!(refused, [Refusal::HardwareCrypto]);
    assert_eq!(
        Refusal::HardwareCrypto.to_string(),
        "the volume's keys are held by the Secure Enclave of the Mac that made it"
    );
}

#[test]
fn a_fusion_set_is_refused() {
    let mut image = image("plain-ci");
    patch_containers(&mut image, offset_of!(NxSuperblock, fusion_uuid), |_| 1);
    assert_refused(&image, &[Refusal::Fusion]);
    assert_eq!(
        Refusal::Fusion.to_string(),
        "the container is part of a Fusion drive, which russet does not write"
    );
}

#[test]
fn an_unclean_unmount_is_refused() {
    let original = image("plain-ci");
    let xid = container(&original).xid();
    let mut behind = original.clone();
    patch_u64(&mut behind, 0, offset_of!(NxSuperblock, header) + 16, |x| {
        x - 1
    });
    let refusal = Refusal::UncleanUnmount {
        block0_xid: xid - 1,
        newest_xid: xid,
    };
    assert_refused(&behind, std::slice::from_ref(&refusal));
    assert_eq!(
        refusal.to_string(),
        format!(
            "the container was not cleanly unmounted (block 0 is at xid {}, the newest \
             checkpoint at xid {xid}); mount it once on a Mac",
            xid - 1
        )
    );

    // The same xid with other contents; the first counter alone may differ.
    let counter = offset_of!(NxSuperblock, counters);
    let mut counted = original.clone();
    patch_u64(&mut counted, 0, counter, |n| n + 3);
    assert!(judge(&counted).is_ok());
    let mut differs = original;
    patch_u64(&mut differs, 0, counter + 8, |n| n + 1);
    let refusal = Refusal::UncleanUnmount {
        block0_xid: xid,
        newest_xid: xid,
    };
    assert_refused(&differs, std::slice::from_ref(&refusal));
    assert!(refusal.to_string().contains(", and their contents differ)"));
}

#[test]
fn a_bad_block_zero_checksum_is_refused_even_when_the_header_is_intact() {
    let mut torn = image("plain-ci");
    torn[4095] ^= 1;
    assert_refused(&torn, &[Refusal::BlockZeroChecksum]);
}

#[test]
fn a_busy_reaper_is_refused() {
    let original = image("plain-ci");
    let reaper = ephemeral(&original, TYPE_REAPER);
    // nr_flags, after the header and four 64-bit fields.
    let mut continuing = original.clone();
    patch_u32(&mut continuing, reaper, 64, |f| f | 0x2);
    assert_refused(&continuing, &[Refusal::ReaperBusy]);
    let mut behind = original;
    patch_u64(&mut behind, reaper, 32, |next| next + 1);
    assert_refused(&behind, &[Refusal::ReaperBusy]);
    assert_eq!(
        Refusal::ReaperBusy.to_string(),
        "the reaper is part-way through deleting a large object; mount the volume on a \
         Mac until it finishes"
    );
}

#[test]
fn a_reap_list_with_entries_is_refused() {
    // The fixtures whose volume `hdiutil` deleted and remade have a reap list
    // (docs/format/commit.md). nrl_count follows the header, nrl_next, nrl_flags and
    // nrl_max.
    let (name, list) = ["plain-cs", "gpt", "compressed", "plain-ci"]
        .into_iter()
        .find_map(|name| {
            let image = image(name);
            let c = container(&image);
            let list = c
                .checkpoint_mappings()
                .iter()
                .find(|m| m.type_and_flags.get() & TYPE_MASK == 0x12)?
                .paddr
                .get();
            Some((name, list))
        })
        .unwrap();
    let mut image = image(name);
    let before = judge(&image).err().unwrap_or_default();
    patch_u32(&mut image, list, 48, |_| 1);
    let mut want = before;
    want.push(Refusal::ReaperBusy);
    let mut got = judge(&image).unwrap_err();
    got.sort_by_key(|r| r.to_string());
    want.sort_by_key(|r| r.to_string());
    assert_eq!(got, want, "{name}");
}

#[test]
fn an_untested_writer_is_refused_and_russet_is_skipped() {
    let original = image("plain-ci");
    let mut newer = original.clone();
    set_modified_by(&mut newer, &["apfs_kext (3400.1.1)"]);
    let refusal = Refusal::UntestedWriter("apfs_kext (3400.1.1)".into());
    assert_refused(&newer, std::slice::from_ref(&refusal));
    assert_eq!(
        refusal.to_string(),
        "last written by \"apfs_kext (3400.1.1)\", a macOS release russet has not been \
         tested against"
    );
    // The option admits it, and lifts no other refusal.
    let allowed = Options {
        allow_untested_writer: true,
        ..IMAGE
    };
    let c = container(&newer);
    assert!(eligible(&c, &common::first_volume(&c), None, &allowed).is_ok());
    let multi = image("multi");
    let c = container(&multi);
    assert_eq!(
        eligible(&c, &common::first_volume(&c), None, &allowed),
        eligible(&c, &common::first_volume(&c), None, &IMAGE)
    );
    // russet's own stamp counts as tested, and the macOS release before it is judged.
    let mut ours = original.clone();
    set_modified_by(&mut ours, &["russet (0.1.0)", "apfs_kext (3288.41.1)"]);
    assert!(judge(&ours).is_ok());
    let mut after_newer = original;
    set_modified_by(
        &mut after_newer,
        &["russet (0.1.0)", "apfs_kext (3400.1.1)"],
    );
    assert_refused(&after_newer, &[refusal]);
}

#[test]
fn unimplemented_feature_bits_are_refused_by_name() {
    let mut image = image("plain-ci");
    patch_containers(&mut image, offset_of!(NxSuperblock, features), |f| f | 0x1);
    patch_volume(&mut image, offset_of!(ApfsSuperblock, features), |f| {
        f | 0x8
    });
    let offset = offset_of!(ApfsSuperblock, readonly_compatible_features);
    patch_volume(&mut image, offset, |f| f | 0x100);
    let refusals = [
        feature("nx_features", 0x1, Some("NX_FEATURE_DEFRAG")),
        feature("apfs_features", 0x8, Some("APFS_FEATURE_STRICTATIME")),
        feature("apfs_readonly_compatible_features", 0x100, None),
    ];
    assert_refused(&image, &refusals);
    assert_eq!(
        refusals[0].to_string(),
        "the container uses NX_FEATURE_DEFRAG (0x1 in nx_features), which the writer \
         does not implement"
    );
    assert_eq!(
        refusals[2].to_string(),
        "the volume uses unknown bit 0x100 in apfs_readonly_compatible_features, which \
         the writer does not implement"
    );
}

#[test]
fn unsupported_space_manager_shapes_are_refused() {
    let original = image("plain-ci");
    let sm = space_manager(&original);
    // spaceman_device_t of the main device at 48: cib count at 64, cab count at 68;
    // the tier-2 device at 96; the pool bitmap's size in blocks at 160.
    let cases: [(usize, u32, SpaceShape); 4] = [
        (64, 2, SpaceShape::ChunkInfoBlocks(2)),
        (68, 1, SpaceShape::AddressBlocks(1)),
        (160, 3, SpaceShape::PoolBitmapBlocks(3)),
        (96, 8, SpaceShape::Tier2Device),
    ];
    for (offset, value, shape) in cases {
        let mut image = original.clone();
        patch_u32(&mut image, sm, offset, |_| value);
        let refused = judge(&image).unwrap_err();
        assert_eq!(refused, [Refusal::SpaceManager(shape.clone())], "{shape}");
    }
    let mut zoned = original;
    patch_u64(&mut zoned, sm, ZONES_OFFSET, |_| 8192);
    patch_u64(&mut zoned, sm, ZONES_OFFSET + 8, |_| 8224);
    patch_u32(&mut zoned, sm, ZONES_OFFSET + 128, |_| 1);
    assert!(judge(&zoned).is_ok());
    patch_u32(&mut zoned, sm, ZONES_OFFSET + 128, |_| 0);
    assert_refused(
        &zoned,
        &[Refusal::SpaceManager(SpaceShape::AllocationZones)],
    );
    assert_eq!(
        Refusal::SpaceManager(SpaceShape::ChunkInfoBlocks(2)).to_string(),
        "the space manager has a chunk-info block count of 2 that disagrees with the chunk geometry"
    );
}

/// `bytes`, then zeros to `len`: a container larger than its fixture's image.
struct Padded(Vec<u8>, u64);

impl russet_core::BlockDevice for Padded {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        buf.fill(0);
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if let Some(have) = self.0.get(start..) {
            let n = have.len().min(buf.len());
            buf[..n].copy_from_slice(&have[..n]);
        }
        Ok(())
    }

    fn len(&self) -> u64 {
        self.1
    }
}

#[test]
fn a_container_larger_than_the_largest_tested_is_refused() {
    // One block more than the 2 TB container of #205, the largest the writer was tested on.
    let blocks = 488_370_193;
    let mut image = image("plain-ci");
    patch_containers(&mut image, offset_of!(NxSuperblock, block_count), |_| {
        blocks
    });
    let c = Container::open(Arc::new(Padded(image, blocks * BLOCK as u64))).unwrap();
    assert_eq!(c.block_count(), blocks);
    let refused = eligible(&c, &common::first_volume(&c), None, &IMAGE).unwrap_err();
    let shape = SpaceShape::ContainerBlocks(blocks);
    assert!(
        refused.contains(&Refusal::SpaceManager(shape.clone())),
        "{refused:?}"
    );
    assert_eq!(
        Refusal::SpaceManager(shape).to_string(),
        "the space manager has 488370193 blocks, more than the 488370192 of the largest \
         container the writer has been tested on; russet writes only layouts it has checked"
    );
}

#[test]
fn a_main_queue_near_its_node_limit_is_refused() {
    // sfq_tree_node_limit of the main queue: free queues at 200, 40 bytes each, the
    // limit 24 bytes in. The fixture's queue has one node, so a limit of 2 leaves no
    // room for another.
    let mut image = image("plain-ci");
    let sm = space_manager(&image);
    patch_u32(&mut image, sm, 200 + 40 + 24, |v| (v & !0xffff) | 2);
    let refusal = Refusal::MainQueueNearLimit { nodes: 1, limit: 2 };
    assert_refused(&image, std::slice::from_ref(&refusal));
    assert_eq!(
        refusal.to_string(),
        "the main free queue has 1 of its 2 nodes; mount the volume on a Mac once, \
         which releases the queue"
    );
}

/// macOS leaves a main queue past its node limit (fixture `queue-past-limit-27`, 14 nodes
/// against 8), which the checker accepts; the writer still refuses to start there.
#[test]
fn a_main_queue_macos_left_past_its_node_limit_is_refused() {
    let refused = judge(&image("queue-past-limit-27")).unwrap_err();
    assert!(
        refused.contains(&Refusal::MainQueueNearLimit {
            nodes: 14,
            limit: 8
        }),
        "{refused:?}"
    );
}

#[test]
fn the_device_is_judged_from_the_options() {
    let image = image("plain-ci");
    let c = container(&image);
    let v = common::first_volume(&c);
    let cases = [
        (
            Target::BlockDevice,
            Access::Exclusive,
            vec![Refusal::BlockDevice],
        ),
        (Target::ImageFile, Access::Held, vec![Refusal::Held]),
        (
            Target::ImageFile,
            Access::Denied("Permission denied".into()),
            vec![Refusal::Unwritable("Permission denied".into())],
        ),
    ];
    for (target, access, want) in cases {
        let options = Options {
            target,
            access,
            ..IMAGE
        };
        assert_eq!(eligible(&c, &v, None, &options).unwrap_err(), want);
    }
    let device = Options {
        target: Target::LinuxBlockDevice,
        ..IMAGE
    };
    assert!(eligible(&c, &v, None, &device).is_ok());

    // On an unsupported platform the device is refused and all reasons are collected.
    let enc = self::image("enc-new");
    let c = container(&enc);
    let block_device = Options {
        target: Target::BlockDevice,
        access: Access::Held,
        ..IMAGE
    };
    let refused = eligible(&c, &common::first_volume(&c), None, &block_device).unwrap_err();
    assert_eq!(&refused[..2], [Refusal::BlockDevice, Refusal::Held]);
    assert!(refused.len() > 3);
    assert_eq!(
        Refusal::BlockDevice.to_string(),
        "writing to block devices requires Linux"
    );
    assert_eq!(
        Refusal::Held.to_string(),
        "the device is held by another process; unmount or close it first"
    );
}

#[test]
fn an_unreadable_reaper_is_reported() {
    let mut image = image("plain-ci");
    let reaper = ephemeral(&image, TYPE_REAPER);
    block(&mut image, reaper)[40] ^= 1;
    let refused = judge(&image).unwrap_err();
    assert!(
        matches!(&refused[..], [Refusal::Unreadable(why)] if why.contains("reaper")),
        "{refused:?}"
    );
}
