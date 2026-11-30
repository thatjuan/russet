//! Whether a volume may be mounted read-write: every test of WRITE-DESIGN.md "What a
//! read-write mount accepts", judged before any writer exists for the mount.
//!
//! `russet mount --read-write` calls [`eligible`] after opening the container and before
//! opening the volume for writing; a refusal makes the mount read-only and prints every
//! reason. `russet info` calls it too, for its "writable" line. The per-file rules the
//! writer asks as it goes are in [`files`].

mod files;
mod unicode14;

use std::fmt;

use russet_core::ondisk::object::TYPE_MASK;
use russet_core::ondisk::omap::{OMAP_DECRYPTING, OMAP_ENCRYPTING, OMAP_KEYROLLING};
use russet_core::ondisk::snapshot::{SFQ_MAIN, SpacemanHead};
use russet_core::ondisk::spaceman::TYPE_REAPER;
use russet_core::ondisk::superblock::{INCOMPAT_FUSION, INCOMPAT_VERSION2, XP_NONCONTIGUOUS};
use russet_core::ondisk::volume::{
    FS_ONEKEY, FS_UNENCRYPTED, INCOMPAT_CASE_INSENSITIVE, INCOMPAT_ENC_ROLLED,
    INCOMPAT_NORMALIZATION_INSENSITIVE, INCOMPAT_SEALED_VOLUME,
};
use russet_core::ondisk::{ApfsSuperblock, BtreeInfo, NxSuperblock, OmapPhys, c_string, parse};
use russet_core::{Container, EncryptionState, VolumeInfo, VolumeKey, checksum};
use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

pub use files::{
    INODE_DIR_STATS_ORIGIN, INODE_IS_PURGEABLE, INODE_MAINTAIN_DIR_STATS,
    INODE_WANTS_TO_BE_PURGEABLE, SF_DATALESS, may_create_in, may_modify, name_ok,
};

/// What the volume's container is stored on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    ImageFile,
    /// A block device on a platform that does not support device writes.
    BlockDevice,
    /// A Linux block device, with the caller's write checks reported in `Access`.
    LinuxBlockDevice,
}

/// Whether the mount could hold the device for itself, as `FileDevice::open_rw` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    /// The caller holds it, or could take the hold.
    Exclusive,
    /// Another writer or a mount holds it.
    Held,
    /// It cannot be opened for writing, for the reason given.
    Denied(String),
}

/// The facts about the device that the container alone does not show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub target: Target,
    pub access: Access,
    /// Admit a volume whose last writer is not on the tested list, for testing by
    /// hand against a macOS release before it has passed the gates. Every other
    /// refusal stands.
    pub allow_untested_writer: bool,
}

/// A volume admitted to a read-write mount at the container's checkpoint `xid`. It can
/// only be had from [`eligible`].
#[derive(Debug, PartialEq, Eq)]
pub struct Eligible {
    volume: usize,
    xid: u64,
}

impl Eligible {
    /// The admitted volume's index in the container's volume list.
    pub fn volume(&self) -> usize {
        self.volume
    }
    /// The checkpoint the decision was taken at. A writer that finds a newer one on the
    /// device must decide again.
    pub fn xid(&self) -> u64 {
        self.xid
    }
}

/// A part of the space manager outside the shape the writer accepts: a container no
/// larger than the largest tested, directly listed chunk-info blocks, a one- or
/// two-block internal-pool bitmap, valid main-device allocation zones and no tier-2
/// device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpaceShape {
    /// The container's block count, above the largest the writer was tested on.
    ContainerBlocks(u64),
    ChunkInfoBlocks(u32),
    AddressBlocks(u32),
    PoolBitmapBlocks(u32),
    AllocationZones,
    Tier2Device,
}

impl fmt::Display for SpaceShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpaceShape::ContainerBlocks(n) => write!(
                f,
                "{n} blocks, more than the {} of the largest container the writer has been \
                 tested on; russet writes only layouts it has checked",
                crate::alloc::MAX_TESTED_BLOCKS
            ),
            SpaceShape::ChunkInfoBlocks(n) => write!(
                f,
                "a chunk-info block count of {n} that disagrees with the chunk geometry"
            ),
            SpaceShape::AddressBlocks(n) => write!(
                f,
                "{n} chunk-info address blocks, which the writer does not write"
            ),
            SpaceShape::PoolBitmapBlocks(n) => write!(
                f,
                "an internal-pool bitmap of {n} blocks, where the writer accepts one or two"
            ),
            SpaceShape::AllocationZones => {
                write!(
                    f,
                    "an invalid allocation-zone table or zones on a secondary device"
                )
            }
            SpaceShape::Tier2Device => write!(f, "a second (tier-2) device"),
        }
    }
}

/// A feature or flag bit set on the container or volume that the writer does not
/// implement, with the field it is in and its name in Apple's reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feature {
    pub field: &'static str,
    pub bit: u64,
    /// `None` for a bit the reference does not name.
    pub name: Option<&'static str>,
}

impl fmt::Display for Feature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name {
            Some(name) => write!(f, "{name} ({:#x} in {})", self.bit, self.field),
            None => write!(f, "unknown bit {:#x} in {}", self.bit, self.field),
        }
    }
}

/// One reason a volume may not be written, with what a person can do about it. Each test
/// of WRITE-DESIGN.md "What a read-write mount accepts" has its variant.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error(
        "the container has {0} volumes, and russet writes only to a container with one; \
         move the volume to a container of its own on a Mac"
    )]
    MultipleVolumes(usize),
    #[error(
        "the volume has role {0:#x}, which macOS or the firmware owns; only volumes \
         without a role are written"
    )]
    Role(u16),
    #[error("the volume is sealed and can never be modified")]
    Sealed,
    #[error("the volume belongs to a volume group, which only macOS modifies")]
    VolumeGroup,
    #[error("the volume has {0} snapshots; delete them on a Mac to write to it")]
    Snapshots(u64),
    #[error("a revert to a snapshot is pending; mount the volume on a Mac to finish it")]
    RevertPending,
    #[error("the volume is encrypted with more than one key, which this version does not write")]
    Encrypted,
    #[error("the volume is locked; unlock it to write to it")]
    Locked,
    #[error("encryption, decryption or key rolling is in progress; let it finish on a Mac")]
    EncryptionTransition,
    #[error("the volume encrypts each file with its own key, which russet cannot write")]
    PerFileKeys,
    #[error("the volume's keys are held by the Secure Enclave of the Mac that made it")]
    HardwareCrypto,
    #[error("the container is part of a Fusion drive, which russet does not write")]
    Fusion,
    #[error("block 0 has a bad checksum; use russet repair-block0 on an image")]
    BlockZeroChecksum,
    #[error(
        "the container was not cleanly unmounted (block 0 is at xid {block0_xid}, the \
         newest checkpoint at xid {newest_xid}{differs}); mount it once on a Mac",
        differs = if block0_xid == newest_xid { ", and their contents differ" } else { "" }
    )]
    UncleanUnmount { block0_xid: u64, newest_xid: u64 },
    #[error(
        "the reaper is part-way through deleting a large object; mount the volume on a \
         Mac until it finishes"
    )]
    ReaperBusy,
    #[error("last written by {0:?}, a macOS release russet has not been tested against")]
    UntestedWriter(String),
    #[error("the {} uses {feature}, which the writer does not implement", feature.field_owner())]
    Feature { feature: Feature },
    #[error("the checkpoint area is not contiguous, which the writer does not write")]
    NonContiguousCheckpoint,
    #[error("the space manager has {0}")]
    SpaceManager(SpaceShape),
    #[error(
        "the main free queue has {nodes} of its {limit} nodes; mount the volume on a Mac \
         once, which releases the queue"
    )]
    MainQueueNearLimit { nodes: u64, limit: u16 },
    #[error(
        "{free_mib} MiB is free, under the floor of {floor_mib} MiB a writable mount \
         keeps: 64 MiB or 2% of the container, whichever is larger"
    )]
    LowFreeSpace { free_mib: u64, floor_mib: u64 },
    #[error("writing to block devices requires Linux")]
    BlockDevice,
    #[error("the device is held by another process; unmount or close it first")]
    Held,
    #[error("the device cannot be opened for writing: {0}")]
    Unwritable(String),
    #[error("cannot judge the volume: {0}; run `russet check`")]
    Unreadable(String),
}

impl Feature {
    fn field_owner(&self) -> &'static str {
        if self.field.starts_with("nx_") {
            "container"
        } else {
            "volume"
        }
    }
}

/// The identities of the tested writers, from `tested.txt`.
const TESTED: &str = include_str!("tested.txt");

/// Decides whether `volume` of `container` may be mounted read-write. Every refusal is
/// collected, not only the first. `key` is the volume key of an unlocked encrypted
/// volume.
pub fn eligible(
    container: &Container,
    volume: &VolumeInfo,
    key: Option<&VolumeKey>,
    options: &Options,
) -> Result<Eligible, Vec<Refusal>> {
    let mut refusals = Vec::new();
    let nx = container.superblock();
    match options.target {
        Target::ImageFile | Target::LinuxBlockDevice => {}
        Target::BlockDevice => refusals.push(Refusal::BlockDevice),
    }
    match &options.access {
        Access::Exclusive => {}
        Access::Held => refusals.push(Refusal::Held),
        Access::Denied(why) => refusals.push(Refusal::Unwritable(why.clone())),
    }
    refusals.extend(container_refusals(nx));
    let unreadable = |err: russet_core::Error| Refusal::Unreadable(err.to_string());
    let mut checks = |result: Result<Vec<Refusal>, russet_core::Error>| match result {
        Ok(found) => refusals.extend(found),
        Err(err) => refusals.push(unreadable(err)),
    };
    checks(block_zero(container));
    checks(reaper(container));
    checks(space_manager(container, key));
    checks(container.volume_superblock_at(volume.index).and_then(|sb| {
        let mut found = volume_refusals(&sb, &volume.encryption, key.is_some());
        found.extend(volume_maps(container, volume, &sb)?);
        Ok(found)
    }));
    // Two tests can find the same thing, such as a transition in both the superblock and
    // the object map; each reason is given once.
    let mut unique: Vec<Refusal> = Vec::with_capacity(refusals.len());
    for refusal in refusals {
        if options.allow_untested_writer && matches!(refusal, Refusal::UntestedWriter(_)) {
            continue;
        }
        if !unique.contains(&refusal) {
            unique.push(refusal);
        }
    }
    if unique.is_empty() {
        Ok(Eligible {
            volume: volume.index,
            xid: container.xid(),
        })
    } else {
        Err(unique)
    }
}

/// What the container superblock alone refuses.
fn container_refusals(nx: &NxSuperblock) -> Vec<Refusal> {
    let mut refusals = Vec::new();
    let volumes = nx.fs_oid.iter().filter(|oid| oid.get() != 0).count();
    if volumes > 1 {
        refusals.push(Refusal::MultipleVolumes(volumes));
    }
    let fusion = nx.incompatible_features.get() & INCOMPAT_FUSION != 0
        || nx.fusion_uuid != [0; 16]
        || nx.fusion_mt_oid.get() != 0
        || nx.fusion_wbc_oid.get() != 0;
    if fusion {
        refusals.push(Refusal::Fusion);
    }
    if (nx.xp_desc_blocks.get() | nx.xp_data_blocks.get()) & XP_NONCONTIGUOUS != 0 {
        refusals.push(Refusal::NonContiguousCheckpoint);
    }
    refusals.extend(features(
        "nx_features",
        nx.features.get(),
        0,
        &[(0x1, "NX_FEATURE_DEFRAG"), (0x2, "NX_FEATURE_LCFD")],
    ));
    refusals.extend(features(
        "nx_readonly_compatible_features",
        nx.readonly_compatible_features.get(),
        0,
        &[],
    ));
    refusals.extend(features(
        "nx_incompatible_features",
        nx.incompatible_features.get(),
        INCOMPAT_VERSION2 | INCOMPAT_FUSION,
        &[(0x1, "NX_INCOMPAT_VERSION1")],
    ));
    refusals.extend(features(
        "nx_flags",
        nx.flags.get(),
        NX_CRYPTO_SW,
        &[(0x1, "NX_RESERVED_1"), (0x2, "NX_RESERVED_2")],
    ));
    refusals
}

/// `nx_flags`: the container uses software cryptography; set on every container macOS
/// formats for an external disk.
const NX_CRYPTO_SW: u64 = 0x4;

/// A `Feature` refusal for every bit of `value` outside `allowed`, named from `names`.
fn features(
    field: &'static str,
    value: u64,
    allowed: u64,
    names: &[(u64, &'static str)],
) -> impl Iterator<Item = Refusal> {
    let extra = value & !allowed;
    let names = names.to_vec();
    (0..64u32)
        .filter_map(|shift| 1u64.checked_shl(shift))
        .filter(move |bit| extra & bit != 0)
        .map(move |bit| Refusal::Feature {
            feature: Feature {
                field,
                bit,
                name: names.iter().find(|(b, _)| *b == bit).map(|&(_, n)| n),
            },
        })
}

/// Block 0 against the newest checkpoint's superblock. At a clean unmount macOS leaves
/// them equal but for the checksum and `nx_counters[0]`, the count of checksums computed
/// (`docs/format/commit.md`, "Block 0").
fn block_zero(container: &Container) -> Result<Vec<Refusal>, russet_core::Error> {
    let newest = container.superblock();
    let buf = container.blocks().read(
        0,
        container.block_size() as usize,
        "container superblock at block 0",
    )?;
    if !checksum::verify(&buf) {
        return Ok(vec![Refusal::BlockZeroChecksum]);
    }
    let block0 = parse::<NxSuperblock>(&buf, "container superblock at block 0", 0)?;
    let comparable = |sb: &NxSuperblock| {
        let mut sb = sb.clone();
        sb.header.checksum = 0.into();
        if let Some(count) = sb.counters.first_mut() {
            *count = 0.into();
        }
        sb
    };
    let (block0_xid, newest_xid) = (block0.header.xid.get(), container.xid());
    let same = comparable(block0).as_bytes() == comparable(newest).as_bytes();
    Ok(if same {
        Vec::new()
    } else {
        vec![Refusal::UncleanUnmount {
            block0_xid,
            newest_xid,
        }]
    })
}

/// The fixed part of the reaper (`nx_reaper_phys_t`), up to its flags.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
struct ReaperHead {
    header: russet_core::ondisk::ObjHeader,
    next_reap_id: U64,
    completed_id: U64,
    head: U64,
    tail: U64,
    flags: U32,
}

/// The fixed part of a reap list (`nx_reap_list_phys_t`), up to its entry count.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, Debug)]
#[repr(C)]
struct ReapListHead {
    header: russet_core::ondisk::ObjHeader,
    next: U64,
    flags: U32,
    max: U32,
    count: U32,
}

/// `nr_flags`: the reaper has an object part-way through.
const NR_CONTINUE: u32 = 0x2;
const TYPE_REAP_LIST: u32 = 0x12;

/// The reaper is idle when `nr_completed_id + 1` equals `nr_next_reap_id`, `NR_CONTINUE`
/// is clear and no reap list of the checkpoint holds entries.
fn reaper(container: &Container) -> Result<Vec<Refusal>, russet_core::Error> {
    let reaper_oid = container.superblock().reaper_oid.get();
    let mut idle = true;
    let mut found = false;
    for m in container.checkpoint_mappings() {
        let kind = m.type_and_flags.get() & TYPE_MASK;
        let is_reaper = kind == TYPE_REAPER && m.oid.get() == reaper_oid;
        if !is_reaper && kind != TYPE_REAP_LIST {
            continue;
        }
        let at = m.paddr.get();
        let buf = container.blocks().read_object(at, "reaper")?;
        if is_reaper {
            found = true;
            let r = parse::<ReaperHead>(&buf, "reaper", at)?;
            let caught_up = r.completed_id.get().checked_add(1) == Some(r.next_reap_id.get());
            idle &= caught_up && r.flags.get() & NR_CONTINUE == 0;
        } else {
            idle &= parse::<ReapListHead>(&buf, "reap list", at)?.count.get() == 0;
        }
    }
    if !found {
        return Err(russet_core::Error::Corrupt {
            what: "reaper mapping",
            block: reaper_oid,
        });
    }
    Ok(if idle {
        Vec::new()
    } else {
        vec![Refusal::ReaperBusy]
    })
}

/// The space manager's shape, the main free queue's room and the free space.
fn space_manager(
    container: &Container,
    key: Option<&VolumeKey>,
) -> Result<Vec<Refusal>, russet_core::Error> {
    let (addr, sm) = container.space_manager_object()?;
    let head = parse::<SpacemanHead>(&sm, "space manager", addr)?;
    let [main, tier2] = &head.devices;
    let mut refusals = Vec::new();
    let mut shape = |bad: bool, s: SpaceShape| {
        if bad {
            refusals.push(Refusal::SpaceManager(s));
        }
    };
    shape(
        container.block_count() > crate::alloc::MAX_TESTED_BLOCKS,
        SpaceShape::ContainerBlocks(container.block_count()),
    );
    shape(
        !crate::alloc::valid_cib_count(head),
        SpaceShape::ChunkInfoBlocks(main.cib_count.get()),
    );
    shape(
        main.cab_count.get() != 0,
        SpaceShape::AddressBlocks(main.cab_count.get()),
    );
    let pool_bitmap = head.ip_bm_size_in_blocks.get();
    shape(
        !crate::alloc::supported_pool_bitmap(head),
        SpaceShape::PoolBitmapBlocks(pool_bitmap),
    );
    shape(
        crate::alloc::main_zones(&sm, container.block_count()).is_none(),
        SpaceShape::AllocationZones,
    );
    // A tier-2 device has blocks and chunks; its address offset is set on every container.
    let tier2_counts = [
        tier2.block_count.get(),
        tier2.chunk_count.get(),
        tier2.cib_count.get().into(),
        tier2.cab_count.get().into(),
        tier2.free_count.get(),
    ];
    shape(
        tier2_counts.iter().any(|&n| n != 0),
        SpaceShape::Tier2Device,
    );

    let queue = head
        .free_queues
        .get(SFQ_MAIN)
        .ok_or(russet_core::Error::Corrupt {
            what: "main free queue",
            block: addr,
        })?;
    let limit = queue.tree_node_limit.get();
    let nodes = queue_nodes(container, queue.tree_oid.get())?;
    // The writer stops committing when the tree would come within one node of its limit.
    if nodes.saturating_add(1) >= u64::from(limit) {
        refusals.push(Refusal::MainQueueNearLimit { nodes, limit });
    }

    let floor = crate::alloc::free_space_floor(container);
    let free = main.free_count.get();
    let mib = |blocks: u64| blocks.saturating_mul(u64::from(container.block_size())) >> 20;
    if free < floor {
        refusals.push(Refusal::LowFreeSpace {
            free_mib: mib(free),
            floor_mib: mib(floor),
        });
    }
    // A mount commits before the next commit would leave no room for another change
    // (issue 127), so a volume left there takes none: refuse it for the queue or for
    // the space the change needs above the floor. A volume the writer cannot open is
    // refused for its own reasons elsewhere.
    if refusals.is_empty()
        && let Ok(room) = crate::txn::Txn::begin_keyed(
            container,
            None,
            key.map(|key| std::sync::Arc::new(VolumeKey::from_bytes(*key.bytes()))),
        )
        .and_then(|tx| tx.headroom())
        && !room.fits_another()
    {
        if room.queue_is_full() {
            refusals.push(Refusal::MainQueueNearLimit {
                nodes: room.queue_nodes,
                limit: room.queue_limit,
            });
        } else {
            refusals.push(Refusal::LowFreeSpace {
                free_mib: mib(free),
                floor_mib: mib(floor.saturating_add(room.allocated_after_another)),
            });
        }
    }
    Ok(refusals)
}

/// The node count of the free-queue tree rooted at ephemeral object `oid`, 0 for none.
fn queue_nodes(container: &Container, oid: u64) -> Result<u64, russet_core::Error> {
    if oid == 0 {
        return Ok(0);
    }
    let corrupt = |what| russet_core::Error::Corrupt { what, block: oid };
    let root = container
        .checkpoint_mappings()
        .iter()
        .find(|m| m.oid.get() == oid)
        .ok_or(corrupt("free-queue mapping"))?
        .paddr
        .get();
    let node = container.blocks().read_object(root, "free-queue root")?;
    let info_at = node
        .len()
        .checked_sub(size_of::<BtreeInfo>())
        .ok_or(corrupt("free-queue root"))?;
    let info = parse::<BtreeInfo>(node.get(info_at..).unwrap_or_default(), "tree info", root)?;
    Ok(info.node_count.get())
}

/// What the volume superblock and its encryption state refuse.
fn volume_refusals(
    sb: &ApfsSuperblock,
    encryption: &EncryptionState,
    unlocked: bool,
) -> Vec<Refusal> {
    let mut refusals = Vec::new();
    let role = sb.role.get();
    if role != 0 {
        refusals.push(Refusal::Role(role));
    }
    let incompat = sb.incompatible_features.get();
    if incompat & INCOMPAT_SEALED_VOLUME != 0
        || sb.integrity_meta_oid.get() != 0
        || sb.fext_tree_oid.get() != 0
    {
        refusals.push(Refusal::Sealed);
    }
    if sb.volume_group_id != [0; 16]
        || sb.features.get() & APFS_FEATURE_VOLGRP_SYSTEM_INO_SPACE != 0
    {
        refusals.push(Refusal::VolumeGroup);
    }
    if sb.revert_to_xid.get() != 0 || sb.revert_to_sblock_oid.get() != 0 {
        refusals.push(Refusal::RevertPending);
    }
    let encrypted = sb.fs_flags.get() & FS_UNENCRYPTED == 0;
    match encryption {
        EncryptionState::Unencrypted => {}
        EncryptionState::Software { .. } => {}
        EncryptionState::HardwareBound => refusals.push(Refusal::HardwareCrypto),
        EncryptionState::PerFileKeys => refusals.push(Refusal::PerFileKeys),
        EncryptionState::InTransition => refusals.push(Refusal::EncryptionTransition),
    }
    if sb.er_state_oid.get() != 0 && *encryption != EncryptionState::InTransition {
        refusals.push(Refusal::EncryptionTransition);
    }
    if encrypted {
        // Step B writes one-key software encryption, unlocked. The other kinds are
        // refused by their state above; this catches any without FS_ONEKEY.
        if sb.fs_flags.get() & FS_ONEKEY == 0
            && matches!(encryption, EncryptionState::Software { .. })
        {
            refusals.push(Refusal::Encrypted);
        }
        if !unlocked {
            refusals.push(Refusal::Locked);
        }
    }
    refusals.extend(features(
        "apfs_features",
        sb.features.get(),
        APFS_FEATURE_HARDLINK_MAP_RECORDS | APFS_FEATURE_VOLGRP_SYSTEM_INO_SPACE,
        &[
            (0x1, "APFS_FEATURE_DEFRAG_PRERELEASE"),
            (0x4, "APFS_FEATURE_DEFRAG"),
            (0x8, "APFS_FEATURE_STRICTATIME"),
        ],
    ));
    refusals.extend(features(
        "apfs_readonly_compatible_features",
        sb.readonly_compatible_features.get(),
        0,
        &[],
    ));
    // A volume encrypted after it was filled keeps APFS_INCOMPAT_ENC_ROLLED once the
    // roll is done (`enc-rolled`); a roll in progress is refused as a transition.
    let rolled = if encrypted { INCOMPAT_ENC_ROLLED } else { 0 };
    refusals.extend(features(
        "apfs_incompatible_features",
        incompat,
        INCOMPAT_CASE_INSENSITIVE
            | INCOMPAT_NORMALIZATION_INSENSITIVE
            | INCOMPAT_SEALED_VOLUME
            | rolled,
        &[
            (0x02, "APFS_INCOMPAT_DATALESS_SNAPS"),
            (0x04, "APFS_INCOMPAT_ENC_ROLLED"),
            (0x10, "APFS_INCOMPAT_INCOMPLETE_RESTORE"),
            (0x40, "APFS_INCOMPAT_RESERVED_40"),
        ],
    ));
    refusals.extend(features(
        "apfs_fs_flags",
        sb.fs_flags.get(),
        FS_UNENCRYPTED | FS_ONEKEY,
        &[
            (0x02, "APFS_FS_RESERVED_2"),
            (0x04, "APFS_FS_RESERVED_4"),
            (0x10, "APFS_FS_SPILLEDOVER"),
            (0x20, "APFS_FS_RUN_SPILLOVER_CLEANER"),
            (0x40, "APFS_FS_ALWAYS_CHECK_EXTENTREF"),
            (0x80, "APFS_FS_RESERVED_80"),
            (0x100, "APFS_FS_RESERVED_100"),
        ],
    ));
    if let Some(writer) = untested_writer(sb) {
        refusals.push(Refusal::UntestedWriter(writer));
    }
    refusals
}

const APFS_FEATURE_HARDLINK_MAP_RECORDS: u64 = 0x2;
/// Set on the volumes of a volume group; refused as `VolumeGroup`.
const APFS_FEATURE_VOLGRP_SYSTEM_INO_SPACE: u64 = 0x10;

/// The newest writer other than russet, when it is not on the tested list: the first
/// entry of `apfs_modified_by` that russet did not write, or the formatting tool when
/// there is none.
fn untested_writer(sb: &ApfsSuperblock) -> Option<String> {
    let modified = sb.modified_by.iter().map(|m| c_string(&m.id));
    let writer = modified
        .take_while(|id| !id.is_empty())
        .find(|id| !id.starts_with("russet ("))
        .unwrap_or_else(|| c_string(&sb.formatted_by.id));
    let tested = |id: &str| {
        id.starts_with("russet (")
            || TESTED
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .any(|line| line == id)
    };
    (!tested(&writer)).then_some(writer)
}

/// What the volume's object map and snapshot tree refuse: snapshots, a pending revert
/// and an encryption transition recorded there.
fn volume_maps(
    container: &Container,
    volume: &VolumeInfo,
    sb: &ApfsSuperblock,
) -> Result<Vec<Refusal>, russet_core::Error> {
    let at = sb.omap_oid.get();
    let buf = container.blocks().read_object(at, "volume object map")?;
    let omap = parse::<OmapPhys>(&buf, "volume object map", at)?;
    let mut refusals = Vec::new();
    let listed = u64::try_from(container.snapshots(volume)?.len()).unwrap_or(u64::MAX);
    let snapshots = listed
        .max(sb.num_snapshots.get())
        .max(omap.snap_count.get().into());
    if snapshots != 0 {
        refusals.push(Refusal::Snapshots(snapshots));
    }
    if omap.pending_revert_min.get() != 0 || omap.pending_revert_max.get() != 0 {
        refusals.push(Refusal::RevertPending);
    }
    let transition = OMAP_ENCRYPTING | OMAP_DECRYPTING | OMAP_KEYROLLING;
    if omap.flags.get() & transition != 0 && volume.encryption != EncryptionState::InTransition {
        refusals.push(Refusal::EncryptionTransition);
    }
    Ok(refusals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerocopy::FromZeros;

    /// A one-volume container superblock with one map block, as every fixture has.
    fn nx() -> NxSuperblock {
        let mut nx = NxSuperblock::new_zeroed();
        nx.fs_oid[0] = 1026.into();
        nx.xp_desc_len = 2.into();
        nx.incompatible_features = INCOMPAT_VERSION2.into();
        nx.flags = NX_CRYPTO_SW.into();
        nx
    }

    // `Container::open` refuses these three before eligibility could see them.

    #[test]
    fn the_fusion_bit_is_refused() {
        assert_eq!(container_refusals(&nx()), []);
        let mut fusion = nx();
        fusion.incompatible_features = (INCOMPAT_VERSION2 | INCOMPAT_FUSION).into();
        assert_eq!(container_refusals(&fusion), [Refusal::Fusion]);
    }

    #[test]
    fn a_non_contiguous_checkpoint_area_is_refused() {
        let mut nx = nx();
        nx.xp_data_blocks = (XP_NONCONTIGUOUS | 120).into();
        assert_eq!(container_refusals(&nx), [Refusal::NonContiguousCheckpoint]);
        assert_eq!(
            Refusal::NonContiguousCheckpoint.to_string(),
            "the checkpoint area is not contiguous, which the writer does not write"
        );
    }

    #[test]
    fn a_checkpoint_of_several_map_blocks_is_accepted() {
        let mut nx = nx();
        nx.xp_desc_len = 4.into();
        assert_eq!(container_refusals(&nx), []);
    }
}
