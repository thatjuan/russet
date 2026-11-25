//! Deliberately damaged copies of an unencrypted fixture, one fault per invariant of
//! `russet_core::check`, each with every checksum it disturbs repaired so that only the
//! fault itself is wrong. The reader locates what to change; the bytes are patched in a
//! copy of the image.
//!
//! The faults expect the small matrix of `fixtures/content.py` (`files/size-1`,
//! `files/size-4097`), as in `plain-cs`.

use std::sync::Arc;

use russet_core::btree::Node;
use russet_core::catalog::{compare_keys, key_header, split_key};
use russet_core::check::Invariant;
use russet_core::device::AlignedBuf;
use russet_core::ondisk::catalog::{TYPE_DIR_REC, TYPE_FILE_EXTENT, TYPE_INODE};
use russet_core::ondisk::omap::{OmapKey, OmapPhys};
use russet_core::ondisk::snapshot::{SFQ_MAIN, SpacemanDevice, SpacemanHead};
use russet_core::ondisk::spaceman::{ChunkInfo, ChunkInfoBlock, FreeQueueKey};
use russet_core::ondisk::{NodeHeader, parse};
use russet_core::{Container, InodeId, MemDevice, Volume, checksum};
use zerocopy::FromBytes;

pub type Result<T> = std::result::Result<T, String>;

/// One kind of damage, named for the command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// A catalog node whose header xid is newer than the checkpoint.
    FutureXid,
    /// A free block marked allocated, with the free counts lowered to match.
    LeakedBlock,
    /// A file extent moved onto another file's block.
    DoublyReferenced,
    /// A chunk's free count one too high.
    WrongCount,
    /// A catalog node's mapping pointed at another catalog node.
    DanglingMapping,
    /// Two adjacent keys of a catalog leaf swapped.
    SwappedKeys,
    /// A directory entry's stored hash changed.
    WrongHash,
    /// A directory's child count one too high.
    WrongChildCount,
    /// A file's allocated size one block too large.
    WrongAllocatedSize,
    /// A block on the main free queue marked free, with the free counts raised to match.
    QueuedClearBit,
    /// The encryption flag set on an extent of an unencrypted volume.
    CryptoFlag,
    /// A catalog index entry's key lowered below its child's first key, still above the
    /// previous child's keys.
    IndexKeyBelow,
    /// `INODE_NO_RSRC_FORK` cleared on an inode that has no resource fork.
    NoRsrcForkFlag,
    /// A catalog leaf below the root left with no records.
    EmptyLeaf,
}

impl Fault {
    pub const ALL: [Fault; 14] = [
        Fault::FutureXid,
        Fault::LeakedBlock,
        Fault::DoublyReferenced,
        Fault::WrongCount,
        Fault::DanglingMapping,
        Fault::SwappedKeys,
        Fault::WrongHash,
        Fault::WrongChildCount,
        Fault::WrongAllocatedSize,
        Fault::QueuedClearBit,
        Fault::CryptoFlag,
        Fault::IndexKeyBelow,
        Fault::NoRsrcForkFlag,
        Fault::EmptyLeaf,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Fault::FutureXid => "future-xid",
            Fault::LeakedBlock => "leaked-block",
            Fault::DoublyReferenced => "doubly-referenced",
            Fault::WrongCount => "wrong-count",
            Fault::DanglingMapping => "dangling-mapping",
            Fault::SwappedKeys => "swapped-keys",
            Fault::WrongHash => "wrong-hash",
            Fault::WrongChildCount => "wrong-child-count",
            Fault::WrongAllocatedSize => "wrong-allocated-size",
            Fault::QueuedClearBit => "queued-clear-bit",
            Fault::CryptoFlag => "crypto-flag",
            Fault::IndexKeyBelow => "index-key-below",
            Fault::NoRsrcForkFlag => "no-rsrc-fork-flag",
            Fault::EmptyLeaf => "empty-leaf",
        }
    }

    pub fn from_name(name: &str) -> Option<Fault> {
        Fault::ALL.into_iter().find(|f| f.name() == name)
    }

    /// The invariant the fault was built to break.
    pub fn invariant(self) -> Invariant {
        match self {
            Fault::FutureXid => Invariant::Objects,
            Fault::LeakedBlock | Fault::DoublyReferenced => Invariant::Allocation,
            Fault::WrongCount => Invariant::Counts,
            Fault::DanglingMapping => Invariant::Mappings,
            Fault::SwappedKeys | Fault::IndexKeyBelow | Fault::EmptyLeaf => Invariant::Trees,
            Fault::WrongHash | Fault::WrongChildCount => Invariant::Names,
            Fault::WrongAllocatedSize | Fault::NoRsrcForkFlag => Invariant::Streams,
            Fault::QueuedClearBit => Invariant::Queues,
            Fault::CryptoFlag => Invariant::Crypto,
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Fault::FutureXid => {
                "the catalog leaf holding files/size-1's inode gets an xid five past the checkpoint's"
            }
            Fault::LeakedBlock => {
                "the highest free block of chunk 0 is marked allocated, and the chunk's and the space manager's free counts lowered by one"
            }
            Fault::DoublyReferenced => {
                "files/size-1's extent is moved onto the first block of files/size-4097"
            }
            Fault::WrongCount => "chunk 0's free count is raised by one",
            Fault::DanglingMapping => {
                "one catalog node's mapping in the volume object map points at another catalog node"
            }
            Fault::SwappedKeys => {
                "files/size-1's inode and the record after it swap places in their leaf's table of contents"
            }
            Fault::WrongHash => "the lowest hash bit of the entry files/size-1 is flipped",
            Fault::WrongChildCount => "the child count of directory files is raised by one",
            Fault::WrongAllocatedSize => "files/size-4097's allocated size is raised by one block",
            Fault::QueuedClearBit => {
                "the first block of the main free queue is marked free, and the free counts raised by one"
            }
            Fault::CryptoFlag => "files/size-1's extent gets the encryption flag 0x01",
            Fault::IndexKeyBelow => {
                "the catalog root's first index entry after the first whose key has an object id is lowered to that id with the record type below it"
            }
            Fault::NoRsrcForkFlag => "files/size-1's inode loses INODE_NO_RSRC_FORK (0x8000)",
            Fault::EmptyLeaf => {
                "the catalog's last leaf is left with no records: its key count and table of contents emptied"
            }
        }
    }
}

/// An image being damaged: its bytes, and the reader's view of the original.
struct Image {
    bytes: Vec<u8>,
    bs: usize,
    container: Arc<Container>,
    volume: Volume,
}

impl Image {
    fn open(bytes: Vec<u8>) -> Result<Image> {
        let container =
            Arc::new(Container::open(Arc::new(MemDevice::new(bytes.clone()))).map_err(err)?);
        let info = container
            .volumes()
            .map_err(err)?
            .into_iter()
            .next()
            .ok_or("no volume")?;
        let volume = Volume::open(Arc::clone(&container), &info, None, None).map_err(err)?;
        let bs = container.block_size() as usize;
        Ok(Image {
            bytes,
            bs,
            container,
            volume,
        })
    }

    fn block_mut(&mut self, addr: u64) -> Result<&mut [u8]> {
        let start = usize::try_from(addr).map_err(err)? * self.bs;
        self.bytes
            .get_mut(start..start + self.bs)
            .ok_or_else(|| format!("block {addr} outside the image"))
    }

    fn block(&self, addr: u64) -> Result<&[u8]> {
        let start = usize::try_from(addr).map_err(err)? * self.bs;
        self.bytes
            .get(start..start + self.bs)
            .ok_or_else(|| format!("block {addr} outside the image"))
    }

    /// Recomputes the Fletcher-64 checksum of the object in block `addr`.
    fn fix(&mut self, addr: u64) -> Result<()> {
        let block = self.block_mut(addr)?;
        let sum = checksum::fletcher64(&block[8..]);
        block[..8].copy_from_slice(&sum.to_le_bytes());
        Ok(())
    }

    /// Changes the value bytes `value`, found in block `addr`, with `edit`, and repairs
    /// the block's checksum.
    fn patch(&mut self, addr: u64, value: &[u8], edit: impl FnOnce(&mut [u8])) -> Result<()> {
        let block = self.block_mut(addr)?;
        let at = block
            .windows(value.len())
            .position(|w| w == value)
            .ok_or_else(|| format!("value not found in block {addr}"))?;
        edit(&mut block[at..at + value.len()]);
        self.fix(addr)
    }

    fn inode_of(&self, path: &str) -> Result<u64> {
        let mut id = self.volume.root();
        for part in path.split('/') {
            id = self
                .volume
                .lookup(id, part.as_bytes())
                .map_err(err)?
                .ok_or_else(|| format!("no {path}"))?
                .id;
        }
        Ok(id.0)
    }

    /// The catalog leaf holding `key`, and that record's key and value.
    fn record(&self, key: &[u8]) -> Result<(u64, Vec<u8>, Vec<u8>)> {
        let cursor = self.volume.catalog().seek(key).map_err(err)?;
        let (k, v) = cursor.entry().ok_or("no such record")?;
        Ok((cursor.addr(), k.to_vec(), v.to_vec()))
    }

    /// The catalog node with virtual identifier `oid`: its address and contents.
    fn catalog_node(&self, oid: u64) -> Result<(u64, Node)> {
        let at = self
            .volume
            .omap()
            .lookup(oid, self.container.xid())
            .map_err(err)?
            .ok_or("catalog node not mapped")?
            .paddr;
        let sizes = None;
        Ok((
            at,
            Node::decode(at, aligned(self.block(at)?), sizes).map_err(err)?,
        ))
    }

    fn inode_record(&self, path: &str) -> Result<(u64, Vec<u8>, Vec<u8>)> {
        self.record(&key_header(self.inode_of(path)?, TYPE_INODE))
    }

    fn first_extent(&self, path: &str) -> Result<(u64, Vec<u8>)> {
        let id = self.inode_of(path)?;
        let private = self.volume.inode(InodeId(id)).map_err(err)?.private_id;
        let mut key = key_header(private, TYPE_FILE_EXTENT).to_vec();
        key.extend_from_slice(&0u64.to_le_bytes());
        let (leaf, _, val) = self.record(&key)?;
        Ok((leaf, val))
    }

    /// The space manager's address, chunk 0's chunk-info block, and chunk 0's entry.
    fn chunk0(&self) -> Result<(u64, u64, ChunkInfo)> {
        let (sm, buf) = self.container.space_manager_object().map_err(err)?;
        let head = parse::<SpacemanHead>(&buf, "space manager", sm).map_err(err)?;
        let at = head.devices[0].addr_offset.get() as usize;
        let cib = u64::from_le_bytes(buf[at..at + 8].try_into().map_err(err)?);
        let block = self.block(cib)?;
        let info = ChunkInfo::read_from_prefix(&block[size_of::<ChunkInfoBlock>()..])
            .map_err(|_| "chunk info")?
            .0;
        Ok((sm, cib, info))
    }

    /// Adds `delta` to chunk 0's free count and, when `total`, the space manager's.
    fn shift_free(&mut self, delta: i64, total: bool) -> Result<()> {
        let (sm, cib, _) = self.chunk0()?;
        let free_at = size_of::<ChunkInfoBlock>() + 20;
        let block = self.block_mut(cib)?;
        add_u32(&mut block[free_at..free_at + 4], delta);
        self.fix(cib)?;
        if total {
            let at = std::mem::offset_of!(SpacemanHead, devices)
                + std::mem::offset_of!(SpacemanDevice, free_count);
            let block = self.block_mut(sm)?;
            add_u64(&mut block[at..at + 8], delta);
            self.fix(sm)?;
        }
        Ok(())
    }

    /// Sets or clears the bit of `block` in chunk 0's bitmap.
    fn set_bit(&mut self, target: u64, on: bool) -> Result<()> {
        let (_, _, info) = self.chunk0()?;
        let bitmap = self.block_mut(info.bitmap_addr.get())?;
        let i = (target - info.addr.get()) as usize;
        if on {
            bitmap[i / 8] |= 1 << (i % 8);
        } else {
            bitmap[i / 8] &= !(1 << (i % 8));
        }
        Ok(())
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn add_u32(bytes: &mut [u8], delta: i64) {
    let v = u32::from_le_bytes(bytes[..4].try_into().unwrap_or_default());
    bytes[..4].copy_from_slice(&((i64::from(v) + delta) as u32).to_le_bytes());
}

fn add_u64(bytes: &mut [u8], delta: i64) {
    let v = u64::from_le_bytes(bytes[..8].try_into().unwrap_or_default());
    bytes[..8].copy_from_slice(&((v as i64 + delta) as u64).to_le_bytes());
}

/// A copy of `image` with `fault` applied.
pub fn damage(image: &[u8], fault: Fault) -> Result<Vec<u8>> {
    let mut img = Image::open(image.to_vec())?;
    match fault {
        Fault::FutureXid => {
            let (leaf, _, _) = img.inode_record("files/size-1")?;
            let xid = img.container.xid() + 5;
            img.block_mut(leaf)?[16..24].copy_from_slice(&xid.to_le_bytes());
            img.fix(leaf)?;
        }
        Fault::LeakedBlock => {
            let (_, _, info) = img.chunk0()?;
            let bitmap = img.block(info.bitmap_addr.get())?.to_vec();
            let count = u64::from(info.block_count.get() & 0xfffff);
            let free = (0..count)
                .rev()
                .find(|&i| bitmap[(i / 8) as usize] & (1 << (i % 8)) == 0)
                .ok_or("no free block in chunk 0")?;
            img.set_bit(info.addr.get() + free, true)?;
            img.shift_free(-1, true)?;
        }
        Fault::DoublyReferenced => {
            let (_, target) = img.first_extent("files/size-4097")?;
            let other = u64::from_le_bytes(target[8..16].try_into().map_err(err)?);
            let (leaf, val) = img.first_extent("files/size-1")?;
            img.patch(leaf, &val, |v| {
                v[8..16].copy_from_slice(&other.to_le_bytes())
            })?;
        }
        Fault::WrongCount => img.shift_free(1, false)?,
        Fault::DanglingMapping => {
            let sb = img.volume.superblock();
            let root_oid = sb.root_tree_oid.get();
            let omap = OmapPhys::read_from_prefix(img.block(sb.omap_oid.get())?)
                .map_err(|_| "omap")?
                .0;
            let tree = omap.tree_oid.get();
            let node = Node::decode(tree, aligned(img.block(tree)?), None).map_err(err)?;
            if !node.is_leaf() {
                return Err("the volume object map has more than one node".into());
            }
            let mut leaves = Vec::new();
            for i in 0..node.len() {
                let key = OmapKey::read_from_prefix(node.key(i).unwrap_or_default())
                    .map_err(|_| "key")?
                    .0;
                if key.oid.get() != root_oid {
                    leaves.push(node.value(i).unwrap_or_default().to_vec());
                }
            }
            let [first, second, ..] = leaves.as_slice() else {
                return Err("the catalog has fewer than two leaves".into());
            };
            let paddr = second[8..16].to_vec();
            img.patch(tree, first, |v| v[8..16].copy_from_slice(&paddr))?;
        }
        Fault::SwappedKeys => {
            let (leaf, key, _) = img.inode_record("files/size-1")?;
            let node = Node::decode(leaf, aligned(img.block(leaf)?), None).map_err(err)?;
            let i = (0..node.len())
                .find(|&i| node.key(i) == Some(&key[..]))
                .ok_or("key not in its leaf")?;
            if i + 1 >= node.len() {
                return Err("the record is the last of its leaf".into());
            }
            let header = NodeHeader::read_from_prefix(img.block(leaf)?)
                .map_err(|_| "node header")?
                .0;
            let toc = size_of::<NodeHeader>() + usize::from(header.table_space.off.get());
            let block = img.block_mut(leaf)?;
            let (a, b) = (toc + 8 * i, toc + 8 * (i + 1));
            let first: [u8; 8] = block[a..a + 8].try_into().map_err(err)?;
            block.copy_within(b..b + 8, a);
            block[b..b + 8].copy_from_slice(&first);
            img.fix(leaf)?;
        }
        Fault::WrongHash => {
            let dir = img.inode_of("files")?;
            let prefix = key_header(dir, TYPE_DIR_REC);
            let leaf = img.volume.catalog().seek(&prefix).map_err(err)?.addr();
            // The entry's key: header, the length-and-hash word, then the name and its NUL.
            let name = b"size-1\0";
            let node = Node::decode(leaf, aligned(img.block(leaf)?), None).map_err(err)?;
            let key = (0..node.len())
                .filter_map(|i| node.key(i))
                .find(|k| {
                    k.starts_with(&prefix)
                        && k.ends_with(name)
                        && k.len() == prefix.len() + 4 + name.len()
                })
                .ok_or("entry size-1 not in the first leaf of its directory")?
                .to_vec();
            // Bit 10 of the word, its lowest hash bit, is bit 2 of its second byte.
            img.patch(leaf, &key, |k| k[9] ^= 1 << 2)?;
        }
        Fault::WrongChildCount => {
            let (leaf, _, val) = img.inode_record("files")?;
            // nchildren_or_nlink follows seven u64 fields of the inode value.
            img.patch(leaf, &val, |v| add_u32(&mut v[56..60], 1))?;
        }
        Fault::WrongAllocatedSize => {
            let (leaf, _, val) = img.inode_record("files/size-4097")?;
            let inode = img
                .volume
                .inode(InodeId(img.inode_of("files/size-4097")?))
                .map_err(err)?;
            let mut sizes = inode.size.to_le_bytes().to_vec();
            sizes.extend_from_slice(&inode.allocated.to_le_bytes());
            let at = val
                .windows(16)
                .position(|w| w == sizes)
                .ok_or("the stream field")?;
            let bs = img.bs as i64;
            img.patch(leaf, &val, |v| add_u64(&mut v[at + 8..at + 16], bs))?;
        }
        Fault::QueuedClearBit => {
            let (_, buf) = img.container.space_manager_object().map_err(err)?;
            let head = parse::<SpacemanHead>(&buf, "space manager", 0).map_err(err)?;
            let oid = head.free_queues[SFQ_MAIN].tree_oid.get();
            let root = img
                .container
                .checkpoint_mappings()
                .iter()
                .find(|m| m.oid.get() == oid)
                .map(|m| m.paddr.get())
                .ok_or("main free queue not in the checkpoint")?;
            let node = Node::decode(root, aligned(img.block(root)?), None).map_err(err)?;
            if !node.is_leaf() || node.is_empty() {
                return Err("the main free queue is not one non-empty leaf".into());
            }
            let key = FreeQueueKey::read_from_prefix(node.key(0).unwrap_or_default())
                .map_err(|_| "queue key")?
                .0;
            img.set_bit(key.paddr.get(), false)?;
            img.shift_free(1, true)?;
        }
        Fault::CryptoFlag => {
            let (leaf, val) = img.first_extent("files/size-1")?;
            img.patch(leaf, &val, |v| v[7] |= 0x01)?;
        }
        Fault::IndexKeyBelow => {
            let root = img.catalog_node(img.volume.superblock().root_tree_oid.get())?;
            let (at, node) = root;
            if node.is_leaf() {
                return Err("the catalog has one node".into());
            }
            let cmp = compare_keys(img.volume.name_rule());
            // An entry i whose key K = (oid, type, ...) can drop to (oid, type - 1), which
            // stays above every key of the child before it.
            let (i, lowered) = (1..node.len())
                .find_map(|i| {
                    let key = node.key(i)?;
                    let (oid, kind, _) = split_key(key)?;
                    let lowered = key_header(oid, kind.checked_sub(1)?).to_vec();
                    let (_, prev) = img.catalog_node(node.child(i - 1)?).ok()?;
                    let last = prev.key(prev.len().checked_sub(1)?)?;
                    (cmp(last, &lowered) == std::cmp::Ordering::Less).then_some((i, lowered))
                })
                .ok_or("no index entry can be lowered")?;
            let header = NodeHeader::read_from_prefix(img.block(at)?)
                .map_err(|_| "node header")?
                .0;
            let toc = size_of::<NodeHeader>() + usize::from(header.table_space.off.get());
            let keys = toc + usize::from(header.table_space.len.get());
            let block = img.block_mut(at)?;
            let entry = toc + 8 * i;
            let k_off = usize::from(u16::from_le_bytes([block[entry], block[entry + 1]]));
            block[entry + 2..entry + 4].copy_from_slice(&(lowered.len() as u16).to_le_bytes());
            block[keys + k_off..keys + k_off + lowered.len()].copy_from_slice(&lowered);
            img.fix(at)?;
        }
        Fault::NoRsrcForkFlag => {
            let (leaf, _, val) = img.inode_record("files/size-1")?;
            // internal_flags follows six u64 fields of the inode value.
            img.patch(leaf, &val, |v| v[49] &= !0x80)?;
        }
        Fault::EmptyLeaf => {
            let mut cursor = img
                .volume
                .catalog()
                .seek(&key_header(u64::MAX >> 4, 0xf))
                .map_err(err)?;
            let mut leaf = cursor.addr();
            while cursor.next().map_err(err)?.is_some() {
                leaf = cursor.addr();
            }
            let node = Node::decode(leaf, aligned(img.block(leaf)?), None).map_err(err)?;
            if node.is_root() {
                return Err("the catalog has one node".into());
            }
            let header = NodeHeader::read_from_prefix(img.block(leaf)?)
                .map_err(|_| "node header")?
                .0;
            let keys = size_of::<NodeHeader>()
                + usize::from(header.table_space.off.get())
                + usize::from(header.table_space.len.get());
            let free = img.bs - keys;
            let block = img.block_mut(leaf)?;
            block[36..40].copy_from_slice(&0u32.to_le_bytes());
            // Free space is the whole key and value area; the free lists are empty.
            block[44..46].copy_from_slice(&0u16.to_le_bytes());
            block[46..48].copy_from_slice(&(free as u16).to_le_bytes());
            for at in [48, 52] {
                block[at..at + 2].copy_from_slice(&0xffffu16.to_le_bytes());
                block[at + 2..at + 4].copy_from_slice(&0u16.to_le_bytes());
            }
            img.fix(leaf)?;
        }
    }
    Ok(img.bytes)
}

fn aligned(bytes: &[u8]) -> AlignedBuf {
    let mut buf = AlignedBuf::zeroed(bytes.len());
    buf.copy_from_slice(bytes);
    buf
}
