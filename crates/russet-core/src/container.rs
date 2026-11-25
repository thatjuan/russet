//! Opening a container: find its newest valid checkpoint, check its features, open its
//! object map and list its volumes.

use std::sync::Arc;

use zerocopy::FromBytes;

use crate::cache::{SMALL_NODE_BYTES, node_cache};
use crate::crypto::{EncryptionState, encryption_state};
use crate::device::{ALIGN, AlignedBuf, BlockDevice, Blocks};
use crate::omap::Omap;
use crate::ondisk::checkpoint::MAP_LAST;
use crate::ondisk::object::{TYPE_CHECKPOINT_MAP, TYPE_FS, TYPE_MASK, TYPE_NX_SUPERBLOCK};
use crate::ondisk::snapshot::{SFQ_MAIN, SpacemanHead, TYPE_SPACEMAN};
use crate::ondisk::superblock::{INCOMPAT_FUSION, INCOMPAT_VERSION2, NX_MAGIC, XP_NONCONTIGUOUS};
use crate::ondisk::volume::{
    APFS_MAGIC, FS_UNENCRYPTED, INCOMPAT_CASE_INSENSITIVE, INCOMPAT_INCOMPLETE_RESTORE,
    INCOMPAT_KNOWN, INCOMPAT_NORMALIZATION_INSENSITIVE, INCOMPAT_SEALED_VOLUME,
};
use crate::ondisk::{
    ApfsSuperblock, CheckpointMap, CheckpointMapping, NxSuperblock, Prange, c_string, parse,
};
use crate::snapshot::{self, SnapshotInfo};
use crate::{Error, Result, Unsupported, checksum, corrupt, gpt};

pub(crate) const MIN_BLOCK_SIZE: u32 = 4096;
pub(crate) const MAX_BLOCK_SIZE: u32 = 65536;
/// The largest ephemeral object read, in bytes: the space manager of a large container
/// spans several blocks.
const MAX_EPHEMERAL_BYTES: u32 = 1 << 20;

/// An open container at its newest valid checkpoint.
pub struct Container {
    blocks: Blocks,
    sb: Box<NxSuperblock>,
    omap: Omap,
    /// The checkpoint's mapping of the space manager: its address and size in bytes.
    spaceman: Option<(u64, u32)>,
    /// Every ephemeral object of the checkpoint.
    mappings: Vec<CheckpointMapping>,
}

/// Which volume to open: by position in the container's volume list, or by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VolumeSelector {
    Index(usize),
    Name(String),
}

/// What `russet info` shows about one volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeInfo {
    /// Position in the container's volume list.
    pub index: usize,
    pub name: String,
    pub uuid: [u8; 16],
    pub role: u16,
    pub case_insensitive: bool,
    pub normalization_insensitive: bool,
    pub sealed: bool,
    /// Whether the volume is flagged encrypted; `encryption` says what that allows.
    pub encrypted: bool,
    pub encryption: EncryptionState,
    pub incompatible_features: u64,
    pub fs_flags: u64,
    pub file_count: u64,
    pub allocated_blocks: u64,
    pub snapshot_count: u64,
    /// Why the volume cannot be opened, if it cannot. `Volume::open` raises the same.
    pub refusal: Option<Unsupported>,
    /// The first "modified by" entry, tool name and version; the formatting tool when
    /// there is none.
    pub last_modified_by: String,
}

impl Container {
    /// Opens the container on `dev`, or in the first APFS partition when `dev` starts
    /// with a GPT.
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Container> {
        let dev = gpt::container_device(dev)?;
        let block0 = read_block_zero(dev.as_ref())?;
        let block_size = block0.block_size.get();
        if !block_size.is_power_of_two() || !(MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&block_size)
        {
            return Err(corrupt("container block size", 0));
        }
        let blocks = Blocks::new(dev, block_size);
        let (addr, sb, mappings) = newest_checkpoint(&blocks, &block0)?;
        Self::from_checkpoint(blocks, addr, sb, mappings)
    }

    /// Opens a container read-only, finding the descriptor ring independently of
    /// block zero when that copy cannot be read or fails validation.
    pub fn open_recovering_block_zero(dev: Arc<dyn BlockDevice>) -> Result<Self> {
        match crate::recovery::BlockZeroRecovery::plan(Arc::clone(&dev))? {
            Some(plan) => Ok(plan.into_container()),
            None => Self::open(dev),
        }
    }

    pub(crate) fn from_checkpoint(
        blocks: Blocks,
        addr: u64,
        sb: Box<NxSuperblock>,
        mappings: Vec<CheckpointMapping>,
    ) -> Result<Self> {
        if sb.block_size.get() != blocks.block_size() {
            return Err(corrupt("container block size", addr));
        }

        let incompat = sb.incompatible_features.get();
        if incompat & INCOMPAT_FUSION != 0 {
            return Err(Unsupported::Fusion.into());
        }
        if incompat & !INCOMPAT_VERSION2 != 0 {
            return Err(Unsupported::UnknownContainerFeature(incompat & !INCOMPAT_VERSION2).into());
        }
        let spaceman_oid = sb.spaceman_oid.get();
        let spaceman = mappings
            .iter()
            .find(|m| {
                m.oid.get() == spaceman_oid && m.type_and_flags.get() & TYPE_MASK == TYPE_SPACEMAN
            })
            .map(|m| (m.paddr.get(), m.size.get()));

        // The container's map locates only volume superblocks and a few other objects.
        let omap = Omap::open(
            blocks.clone(),
            sb.omap_oid.get(),
            node_cache(SMALL_NODE_BYTES),
            1024,
        )?;
        Ok(Container {
            blocks,
            sb,
            omap,
            spaceman,
            mappings,
        })
    }

    pub fn block_size(&self) -> u32 {
        self.sb.block_size.get()
    }
    pub fn block_count(&self) -> u64 {
        self.sb.block_count.get()
    }
    /// Size in bytes.
    pub fn size(&self) -> u64 {
        self.block_count()
            .saturating_mul(u64::from(self.block_size()))
    }
    pub fn uuid(&self) -> [u8; 16] {
        self.sb.uuid
    }
    /// Transaction identifier of the checkpoint in use.
    pub fn xid(&self) -> u64 {
        self.sb.header.xid.get()
    }
    /// Where the container keybag is.
    pub fn keylocker(&self) -> Prange {
        self.sb.keylocker
    }
    pub fn superblock(&self) -> &NxSuperblock {
        &self.sb
    }
    pub fn omap(&self) -> &Omap {
        &self.omap
    }
    pub fn blocks(&self) -> &Blocks {
        &self.blocks
    }
    /// The ephemeral objects of the checkpoint in use, as its mapping blocks list them.
    pub fn checkpoint_mappings(&self) -> &[CheckpointMapping] {
        &self.mappings
    }

    /// The volume superblocks, with their index in the volume list.
    pub fn volume_superblocks(&self) -> Result<Vec<(usize, Box<ApfsSuperblock>)>> {
        let slots = self.sb.fs_oid.iter().map(|oid| oid.get()).enumerate();
        slots
            .filter(|&(_, oid)| oid != 0)
            .map(|(index, oid)| Ok((index, self.volume_superblock(oid)?)))
            .collect()
    }

    /// The superblock of the volume at `index` in the volume list, `NotFound` when that
    /// slot is empty or out of range.
    pub fn volume_superblock_at(&self, index: usize) -> Result<Box<ApfsSuperblock>> {
        let oid = self.sb.fs_oid.get(index).map(|oid| oid.get());
        match oid {
            Some(oid) if oid != 0 => self.volume_superblock(oid),
            _ => Err(crate::Error::NotFound),
        }
    }

    fn volume_superblock(&self, oid: u64) -> Result<Box<ApfsSuperblock>> {
        let entry = self
            .omap
            .lookup(oid, self.xid())?
            .ok_or(corrupt("volume superblock mapping", self.sb.omap_oid.get()))?;
        read_volume_superblock(&self.blocks, entry.paddr)
    }

    pub fn volumes(&self) -> Result<Vec<VolumeInfo>> {
        let sbs = self.volume_superblocks()?;
        sbs.iter()
            .map(|(index, sb)| Ok(volume_info(*index, sb, encryption_state(self, sb)?)))
            .collect()
    }

    /// The volume `selector` names: `NotFound` when none does, `AmbiguousName` when two
    /// volumes have the name.
    pub fn find_volume(&self, selector: &VolumeSelector) -> Result<VolumeInfo> {
        let mut found = self.volumes()?.into_iter().filter(|v| match selector {
            VolumeSelector::Index(index) => v.index == *index,
            VolumeSelector::Name(name) => &v.name == name,
        });
        let first = found.next().ok_or(Error::NotFound)?;
        match found.next() {
            Some(_) => Err(Unsupported::AmbiguousName(first.name).into()),
            None => Ok(first),
        }
    }

    /// The snapshots of `volume`, oldest first. The snapshot metadata tree is not
    /// encrypted, so this works on a locked volume too.
    pub fn snapshots(&self, volume: &VolumeInfo) -> Result<Vec<SnapshotInfo>> {
        let sb = self.volume_superblock_at(volume.index)?;
        let nodes = node_cache(SMALL_NODE_BYTES);
        let omap = Arc::new(Omap::open(
            self.blocks.clone(),
            sb.omap_oid.get(),
            nodes.clone(),
            64,
        )?);
        let tree = snapshot::tree(&self.blocks, nodes, &omap, self.xid(), &sb)?;
        snapshot::list(tree.as_ref())
    }

    /// The free blocks of the main device, from the space manager of the checkpoint: its
    /// free count plus the blocks in its free queue, which macOS also counts as free.
    pub fn free_blocks(&self) -> Result<u64> {
        let head = self.space_manager()?;
        let [main, _] = &head.devices;
        let queued = head.free_queues.get(SFQ_MAIN).map_or(0, |q| q.count.get());
        Ok(main.free_count.get().saturating_add(queued))
    }

    /// The start of the checkpoint's space manager, up to its free queues.
    pub fn space_manager(&self) -> Result<SpacemanHead> {
        let (_, buf) = self.space_manager_object()?;
        Ok(*parse::<SpacemanHead>(&buf, "space manager", 0)?)
    }

    /// The whole space manager object, verified, and its address.
    pub fn space_manager_object(&self) -> Result<(u64, AlignedBuf)> {
        let (addr, size) = self
            .spaceman
            .ok_or(corrupt("space manager mapping", self.sb.spaceman_oid.get()))?;
        let bs = self.block_size();
        if size == 0 || size > MAX_EPHEMERAL_BYTES || !size.is_multiple_of(bs) {
            return Err(corrupt("space manager size", addr));
        }
        let buf = self.blocks.read(addr, size as usize, "space manager")?;
        let head: &SpacemanHead = parse(&buf, "space manager", addr)?;
        if !checksum::verify(&buf) || head.header.kind() != TYPE_SPACEMAN {
            return Err(corrupt("space manager", addr));
        }
        Ok((addr, buf))
    }
}

/// Reads the volume superblock at physical block `at`, checking its checksum, magic
/// and type.
pub(crate) fn read_volume_superblock(blocks: &Blocks, at: u64) -> Result<Box<ApfsSuperblock>> {
    let buf = blocks.read_object(at, "volume superblock")?;
    let sb = ApfsSuperblock::read_from_prefix(&buf)
        .map(|(sb, _)| Box::new(sb))
        .map_err(|_| corrupt("volume superblock", at))?;
    if sb.magic.get() != APFS_MAGIC || sb.header.kind() != TYPE_FS {
        return Err(corrupt("volume superblock magic", at));
    }
    Ok(sb)
}

/// Why a volume, live or at a snapshot, cannot be read, judged from its superblock.
pub(crate) fn feature_refusal(sb: &ApfsSuperblock) -> Option<Unsupported> {
    let incompat = sb.incompatible_features.get();
    if incompat & !INCOMPAT_KNOWN != 0 {
        return Some(Unsupported::UnknownVolumeFeature(
            incompat & !INCOMPAT_KNOWN,
        ));
    }
    (incompat & INCOMPAT_INCOMPLETE_RESTORE != 0).then_some(Unsupported::IncompleteRestore)
}

/// Formats a UUID the way macOS shows it: bytes in stored order, 8-4-4-4-12, upper case.
pub fn uuid_string(uuid: &[u8; 16]) -> String {
    let hex: String = uuid.iter().map(|b| format!("{b:02X}")).collect();
    let part = |r: std::ops::Range<usize>| hex.get(r).unwrap_or_default();
    format!(
        "{}-{}-{}-{}-{}",
        part(0..8),
        part(8..12),
        part(12..16),
        part(16..20),
        part(20..32)
    )
}

fn volume_info(index: usize, sb: &ApfsSuperblock, encryption: EncryptionState) -> VolumeInfo {
    let incompat = sb.incompatible_features.get();
    let fs_flags = sb.fs_flags.get();
    let refusal = feature_refusal(sb).or_else(|| encryption.refusal());
    VolumeInfo {
        index,
        name: c_string(&sb.volname),
        uuid: sb.uuid,
        role: sb.role.get(),
        case_insensitive: incompat & INCOMPAT_CASE_INSENSITIVE != 0,
        normalization_insensitive: incompat & INCOMPAT_NORMALIZATION_INSENSITIVE != 0,
        sealed: incompat & INCOMPAT_SEALED_VOLUME != 0,
        encrypted: fs_flags & FS_UNENCRYPTED == 0,
        encryption,
        incompatible_features: incompat,
        fs_flags,
        file_count: sb.num_files.get(),
        allocated_blocks: sb.alloc_count.get(),
        snapshot_count: sb.num_snapshots.get(),
        refusal,
        last_modified_by: last_modified_by(sb),
    }
}

/// The first "modified by" entry, or the formatting tool when the volume has not been
/// modified since it was made.
fn last_modified_by(sb: &ApfsSuperblock) -> String {
    let first = c_string(&sb.modified_by[0].id);
    if first.is_empty() {
        c_string(&sb.formatted_by.id)
    } else {
        first
    }
}

/// Reads the copy of the superblock at block 0, which locates the checkpoint area.
fn read_block_zero(dev: &dyn BlockDevice) -> Result<NxSuperblock> {
    if dev.len() < ALIGN as u64 {
        return Err(Unsupported::NotApfs.into());
    }
    let mut buf = AlignedBuf::zeroed(ALIGN);
    dev.read_at(0, &mut buf)?;
    let sb: &NxSuperblock = parse(&buf, "container superblock", 0)?;
    if sb.magic.get() != NX_MAGIC {
        return Err(Unsupported::NotApfs.into());
    }
    Ok(sb.clone())
}

/// A checkpoint superblock, its address, and the ephemeral objects its mapping blocks
/// list.
type Checkpoint = (u64, Box<NxSuperblock>, Vec<CheckpointMapping>);

/// Scans the checkpoint descriptor area and returns the superblock with the highest
/// xid whose checkpoint-mapping blocks are all present and valid.
pub(crate) fn newest_checkpoint(blocks: &Blocks, block0: &NxSuperblock) -> Result<Checkpoint> {
    let desc_blocks = block0.xp_desc_blocks.get();
    if (desc_blocks | block0.xp_data_blocks.get()) & XP_NONCONTIGUOUS != 0 {
        return Err(Unsupported::NonContiguousCheckpoint.into());
    }
    let base = block0.xp_desc_base.get();
    let mut candidates = Vec::new();
    for i in 0..u64::from(desc_blocks) {
        let addr = base
            .checked_add(i)
            .ok_or(corrupt("checkpoint area", base))?;
        let buf = blocks.read(addr, blocks.block_size() as usize, "checkpoint area")?;
        if !checksum::verify(&buf) {
            continue;
        }
        let Ok((sb, _)) = NxSuperblock::read_from_prefix(&buf) else {
            continue;
        };
        if sb.header.kind() == TYPE_NX_SUPERBLOCK && sb.magic.get() == NX_MAGIC {
            candidates.push((addr, Box::new(sb)));
        }
    }
    candidates.sort_by_key(|(_, sb)| std::cmp::Reverse(sb.header.xid.get()));
    for (addr, sb) in candidates {
        if let Some(mappings) = checkpoint_mappings(blocks, block0, &sb)? {
            return Ok((addr, sb, mappings));
        }
    }
    Err(Unsupported::NoValidCheckpoint.into())
}

/// A checkpoint is `xp_desc_len` descriptor blocks from `xp_desc_index`, wrapping at the
/// end of the area: mapping blocks, the last flagged `MAP_LAST`, then the superblock.
/// Returns the mappings when every mapping block is present and valid.
pub(crate) fn checkpoint_mappings(
    blocks: &Blocks,
    block0: &NxSuperblock,
    sb: &NxSuperblock,
) -> Result<Option<Vec<CheckpointMapping>>> {
    let area_len = u64::from(block0.xp_desc_blocks.get());
    let (first, len) = (
        u64::from(sb.xp_desc_index.get()),
        u64::from(sb.xp_desc_len.get()),
    );
    let maps = len.saturating_sub(1);
    if first >= area_len || len > area_len || maps == 0 {
        return Ok(None);
    }
    let mut mappings = Vec::new();
    let base = block0.xp_desc_base.get();
    for k in 0..maps {
        let index = first.saturating_add(k).checked_rem(area_len).unwrap_or(0);
        let addr = base.saturating_add(index);
        let buf = blocks.read(addr, blocks.block_size() as usize, "checkpoint map")?;
        if !checksum::verify(&buf) {
            return Ok(None);
        }
        let Ok(map) = parse::<CheckpointMap>(&buf, "checkpoint map", addr) else {
            return Ok(None);
        };
        let is_last = map.flags.get() & MAP_LAST != 0;
        if map.header.kind() != TYPE_CHECKPOINT_MAP
            || map.header.xid.get() != sb.header.xid.get()
            || is_last != (k.saturating_add(1) == maps)
        {
            return Ok(None);
        }
        let listed = buf.get(size_of::<CheckpointMap>()..).unwrap_or_default();
        let (listed, _) =
            <[CheckpointMapping]>::ref_from_prefix_with_elems(listed, map.count.get() as usize)
                .map_err(|_| corrupt("checkpoint map count", addr))?;
        mappings.extend_from_slice(listed);
    }
    Ok(Some(mappings))
}
