//! Opening a container: find its newest valid checkpoint, check its features, open its
//! object map and list its volumes.

use std::sync::Arc;

use zerocopy::FromBytes;

use crate::cache::{SMALL_NODE_BYTES, node_cache};
use crate::crypto::{EncryptionState, encryption_state};
use crate::device::{ALIGN, AlignedBuf, BlockDevice, Blocks};
use crate::omap::Omap;
use crate::ondisk::checkpoint::MAP_LAST;
use crate::ondisk::object::{TYPE_CHECKPOINT_MAP, TYPE_FS, TYPE_NX_SUPERBLOCK};
use crate::ondisk::superblock::{INCOMPAT_FUSION, INCOMPAT_VERSION2, NX_MAGIC, XP_NONCONTIGUOUS};
use crate::ondisk::volume::{
    APFS_MAGIC, FS_UNENCRYPTED, INCOMPAT_CASE_INSENSITIVE, INCOMPAT_NORMALIZATION_INSENSITIVE,
    INCOMPAT_SEALED_VOLUME,
};
use crate::ondisk::{ApfsSuperblock, CheckpointMap, NxSuperblock, Prange, c_string, parse};
use crate::{Result, Unsupported, checksum, corrupt, gpt};

const MIN_BLOCK_SIZE: u32 = 4096;
const MAX_BLOCK_SIZE: u32 = 65536;

/// An open container at its newest valid checkpoint.
pub struct Container {
    blocks: Blocks,
    sb: Box<NxSuperblock>,
    omap: Omap,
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
        let (addr, sb) = newest_checkpoint(&blocks, &block0)?;
        if sb.block_size.get() != block_size {
            return Err(corrupt("container block size", addr));
        }

        let incompat = sb.incompatible_features.get();
        if incompat & INCOMPAT_FUSION != 0 {
            return Err(Unsupported::Fusion.into());
        }
        if incompat & !INCOMPAT_VERSION2 != 0 {
            return Err(Unsupported::ContainerFeatures(incompat & !INCOMPAT_VERSION2).into());
        }

        // The container's map locates only volume superblocks and a few other objects.
        let omap = Omap::open(
            blocks.clone(),
            sb.omap_oid.get(),
            node_cache(SMALL_NODE_BYTES),
            1024,
        )?;
        Ok(Container { blocks, sb, omap })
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
        let at = entry.paddr;
        let buf = self.blocks.read_object(at, "volume superblock")?;
        let sb = ApfsSuperblock::read_from_prefix(&buf)
            .map(|(sb, _)| Box::new(sb))
            .map_err(|_| corrupt("volume superblock", at))?;
        if sb.magic.get() != APFS_MAGIC || sb.header.kind() != TYPE_FS {
            return Err(corrupt("volume superblock magic", at));
        }
        Ok(sb)
    }

    pub fn volumes(&self) -> Result<Vec<VolumeInfo>> {
        let sbs = self.volume_superblocks()?;
        sbs.iter()
            .map(|(index, sb)| Ok(volume_info(*index, sb, encryption_state(self, sb)?)))
            .collect()
    }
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
        return Err(Unsupported::NotAContainer.into());
    }
    let mut buf = AlignedBuf::zeroed(ALIGN);
    dev.read_at(0, &mut buf)?;
    let sb: &NxSuperblock = parse(&buf, "container superblock", 0)?;
    if sb.magic.get() != NX_MAGIC {
        return Err(Unsupported::NotAContainer.into());
    }
    Ok(sb.clone())
}

/// Scans the checkpoint descriptor area and returns the superblock with the highest
/// xid whose checkpoint-mapping blocks are all present and valid, with its address.
fn newest_checkpoint(blocks: &Blocks, block0: &NxSuperblock) -> Result<(u64, Box<NxSuperblock>)> {
    let desc_blocks = block0.xp_desc_blocks.get();
    if desc_blocks & XP_NONCONTIGUOUS != 0 {
        return Err(Unsupported::NonContiguousCheckpoints.into());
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
        if checkpoint_maps_valid(blocks, block0, &sb)? {
            return Ok((addr, sb));
        }
    }
    Err(Unsupported::NoValidCheckpoint.into())
}

/// A checkpoint is `xp_desc_len` descriptor blocks from `xp_desc_index`, wrapping at the
/// end of the area: mapping blocks, the last flagged `MAP_LAST`, then the superblock.
fn checkpoint_maps_valid(
    blocks: &Blocks,
    block0: &NxSuperblock,
    sb: &NxSuperblock,
) -> Result<bool> {
    let area_len = u64::from(block0.xp_desc_blocks.get());
    let (first, len) = (
        u64::from(sb.xp_desc_index.get()),
        u64::from(sb.xp_desc_len.get()),
    );
    let maps = len.saturating_sub(1);
    if first >= area_len || len > area_len || maps == 0 {
        return Ok(false);
    }
    let base = block0.xp_desc_base.get();
    for k in 0..maps {
        let index = first.saturating_add(k).checked_rem(area_len).unwrap_or(0);
        let addr = base.saturating_add(index);
        let buf = blocks.read(addr, blocks.block_size() as usize, "checkpoint map")?;
        if !checksum::verify(&buf) {
            return Ok(false);
        }
        let Ok(map) = parse::<CheckpointMap>(&buf, "checkpoint map", addr) else {
            return Ok(false);
        };
        let is_last = map.flags.get() & MAP_LAST != 0;
        if map.header.kind() != TYPE_CHECKPOINT_MAP
            || map.header.xid.get() != sb.header.xid.get()
            || is_last != (k.saturating_add(1) == maps)
        {
            return Ok(false);
        }
    }
    Ok(true)
}
