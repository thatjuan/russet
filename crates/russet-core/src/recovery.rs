//! Recovering the bootstrap copy of the container superblock from its descriptor ring.

use std::sync::Arc;

use crate::check::checkpoint::{Slots, mappings};
use crate::container::{MAX_BLOCK_SIZE, MIN_BLOCK_SIZE, newest_checkpoint};
use crate::device::{ALIGN, AlignedBuf, BlockDevice, Blocks, OffsetDevice};
use crate::ondisk::object::{OBJ_EPHEMERAL, TYPE_NX_SUPERBLOCK};
use crate::ondisk::superblock::{NX_MAGIC, XP_NONCONTIGUOUS};
use crate::ondisk::{NxSuperblock, parse};
use crate::{Container, Error, Result, Unsupported, checksum, corrupt, gpt};

/// Bounds the blind search and the amount of ring metadata accepted from a candidate.
const SEARCH_BYTES: u64 = 16 << 20;

/// A read-only recovery plan. The replacement is the entire verified ring superblock.
pub struct BlockZeroRecovery {
    /// Byte offset of block zero in the supplied image, including any GPT partition offset.
    pub offset: u64,
    /// Block address of the source superblock, relative to the APFS container.
    pub checkpoint_block: u64,
    pub replacement: AlignedBuf,
    container: Container,
}

impl BlockZeroRecovery {
    /// Inspects block zero and returns `None` if it already verifies. No bytes from a
    /// bad block zero are used to locate or choose a replacement.
    pub fn plan(dev: Arc<dyn BlockDevice>) -> Result<Option<Self>> {
        let (offset, dev) = match gpt::recovery_partition_range(dev.as_ref())? {
            Some(range) => (range.start, Arc::new(OffsetDevice::within(dev, range)) as _),
            None => (0, dev),
        };
        let mut head = AlignedBuf::zeroed(ALIGN);
        if valid_block_zero(dev.as_ref(), &mut head) {
            return Ok(None);
        }

        let mut ring: Option<Ring> = None;
        for at in (ALIGN as u64..dev.len().min(SEARCH_BYTES)).step_by(ALIGN) {
            if dev.read_at(at, &mut head).is_err() {
                continue;
            }
            if let Some(sb) = superblock(&head)
                && let Some(found) = Ring::locate(dev.len(), at, sb)
                && verifies(dev.as_ref(), at, &head, sb.block_size.get())
            {
                if ring.as_ref().is_some_and(|ring| ring != &found) {
                    return Err(corrupt("conflicting checkpoint rings", 0));
                }
                ring = Some(found);
            }
        }
        let ring = ring.ok_or(Unsupported::NoValidCheckpoint)?;
        let (checkpoint_block, replacement, container) = ring.newest(dev)?;
        Ok(Some(Self {
            offset,
            checkpoint_block,
            replacement,
            container,
        }))
    }

    pub fn xid(&self) -> u64 {
        self.container.xid()
    }

    /// Refuses a repair if a normal open would choose a different checkpoint after
    /// the replacement, for example a newer checkpoint with corrupt ephemeral objects.
    pub fn check_replacement(&self) -> Result<()> {
        let (at, _, _) = newest_checkpoint(self.container.blocks(), self.container.superblock())?;
        if at != self.checkpoint_block {
            return Err(corrupt(
                "a newer checkpoint disagrees with the recovery plan",
                at,
            ));
        }
        Ok(())
    }

    pub(crate) fn into_container(self) -> Container {
        self.container
    }
}

fn superblock(bytes: &[u8]) -> Option<&NxSuperblock> {
    let sb = parse::<NxSuperblock>(bytes, "container superblock", 0).ok()?;
    let size = sb.block_size.get();
    (sb.magic.get() == NX_MAGIC
        && size.is_power_of_two()
        && (MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&size)
        && sb.header.type_and_flags.get() == OBJ_EPHEMERAL | TYPE_NX_SUPERBLOCK
        && sb.header.oid.get() == 1
        && sb.header.xid.get() != 0)
        .then_some(sb)
}

fn valid_block_zero(dev: &dyn BlockDevice, head: &mut [u8]) -> bool {
    dev.read_at(0, head).is_ok()
        && superblock(head).is_some_and(|sb| verifies(dev, 0, head, sb.block_size.get()))
}

fn verifies(dev: &dyn BlockDevice, offset: u64, head: &[u8], size: u32) -> bool {
    if size as usize == head.len() {
        return checksum::verify(head);
    }
    let mut bytes = AlignedBuf::zeroed(size as usize);
    dev.read_at(offset, &mut bytes).is_ok() && checksum::verify(&bytes)
}

#[derive(PartialEq, Eq)]
struct Ring {
    uuid: [u8; 16],
    block_size: u32,
    block_count: u64,
    desc: std::ops::Range<u64>,
    data: std::ops::Range<u64>,
}

impl Ring {
    /// Accept only a superblock in the last descriptor slot of its own checkpoint.
    fn locate(device_len: u64, offset: u64, sb: &NxSuperblock) -> Option<Self> {
        let size = u64::from(sb.block_size.get());
        let total = sb.block_count.get();
        let desc_len = u64::from(sb.xp_desc_blocks.get());
        let data_len = u64::from(sb.xp_data_blocks.get());
        let desc_start = sb.xp_desc_base.get();
        let data_start = sb.xp_data_base.get();
        let desc = desc_start..desc_start.checked_add(desc_len)?;
        let data = data_start..data_start.checked_add(data_len)?;
        let first = u64::from(sb.xp_desc_index.get());
        let len = u64::from(sb.xp_desc_len.get());
        if total.checked_mul(size)? > device_len
            || (desc_len | data_len) & u64::from(XP_NONCONTIGUOUS) != 0
            || desc_len.checked_mul(size)? > SEARCH_BYTES
            || desc.start == 0
            || data.start == 0
            || data.is_empty()
            || desc.end > total
            || data.end > total
            || (desc.start < data.end && data.start < desc.end)
            || len < 2
            || len > desc_len
            || first >= desc_len
        {
            return None;
        }
        let last = first
            .checked_add(len)?
            .checked_sub(1)?
            .checked_rem(desc_len)?;
        (desc_start.checked_add(last)?.checked_mul(size)? == offset).then_some(Self {
            uuid: sb.uuid,
            block_size: sb.block_size.get(),
            block_count: total,
            desc,
            data,
        })
    }

    fn newest(&self, dev: Arc<dyn BlockDevice>) -> Result<(u64, AlignedBuf, Container)> {
        let size = u64::from(self.block_size);
        let len = self
            .block_count
            .checked_mul(size)
            .ok_or(corrupt("container size", 0))?;
        let dev = Arc::new(OffsetDevice::within(dev, 0..len));
        let blocks = Blocks::new(dev, self.block_size);
        let mut candidates = Vec::new();
        for at in self.desc.clone() {
            let bytes = blocks.read(at, size as usize, "checkpoint descriptor")?;
            let Some(sb) = superblock(&bytes).filter(|_| checksum::verify(&bytes)) else {
                continue;
            };
            if at
                .checked_mul(size)
                .and_then(|offset| Self::locate(blocks.device_len(), offset, sb))
                .as_ref()
                != Some(self)
            {
                return Err(corrupt("conflicting checkpoint superblock", at));
            }
            candidates.push((sb.header.xid.get(), at, Box::new(sb.clone()), bytes));
        }
        candidates.sort_unstable_by_key(|(xid, ..)| std::cmp::Reverse(*xid));
        if candidates
            .windows(2)
            .any(|pair| matches!(pair, [a, b] if a.0 == b.0))
        {
            return Err(corrupt("duplicate checkpoint transaction", 0));
        }
        for (_, at, sb, bytes) in candidates {
            if u64::from(sb.xp_data_len.get())
                .checked_mul(size)
                .is_none_or(|bytes| bytes > SEARCH_BYTES)
            {
                return Err(corrupt("checkpoint data exceeds the recovery limit", at));
            }
            match Self::open_checkpoint(&blocks, at, sb) {
                Ok(container) => return Ok((at, bytes, container)),
                Err(Error::Corrupt { .. }) => continue,
                Err(err) => return Err(err),
            }
        }
        Err(Unsupported::NoValidCheckpoint.into())
    }

    fn open_checkpoint(blocks: &Blocks, at: u64, sb: Box<NxSuperblock>) -> Result<Container> {
        let slots = Slots::read(&sb)?;
        let mappings = mappings(blocks, &sb, &slots)?;
        let container = Container::from_checkpoint(blocks.clone(), at, sb, mappings)?;
        container.volume_superblocks()?;
        Ok(container)
    }
}
