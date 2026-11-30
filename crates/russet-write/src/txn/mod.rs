//! Stages metadata for one checkpoint over the committed trees. Preparing a
//! transaction assigns blocks and checksums objects. The commit layer writes them.

mod headroom;
mod omap;
mod place;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use russet_core::catalog::{compare_document_ids, compare_keys};
use russet_core::check::WrittenRange;
use russet_core::crypto::Xts;
use russet_core::device::AlignedBuf;
use russet_core::names::NameRule;
use russet_core::ondisk::object::OBJ_STORAGE_MASK;
use russet_core::ondisk::omap::VAL_ENCRYPTED;
use russet_core::ondisk::superblock::XP_NONCONTIGUOUS;
use russet_core::ondisk::volume::{
    FS_ONEKEY, FS_UNENCRYPTED, INCOMPAT_CASE_INSENSITIVE, INCOMPAT_NORMALIZATION_INSENSITIVE,
    INCOMPAT_SEALED_VOLUME, ModifiedBy,
};
use russet_core::ondisk::{ApfsSuperblock, NxSuperblock, parse};
use russet_core::{Container, InodeId, VolumeKey};
use zerocopy::{FromBytes, IntoBytes};

use crate::alloc::{AllocationCounts, Allocator, Extent, Sealed, SessionAllocation};
use crate::btree::{MutTree, NodeId, Storage};

pub use headroom::Headroom;
use omap::ObjectMap;
use place::{Placement, Plan};

/// The longest key macOS puts in a catalog: a directory entry on a volume that hashes
/// names, whose 8-byte header and 4-byte length-and-hash word precede the name and its
/// NUL. macOS limits a name to 255 UTF-16 code units, which is up to 765 bytes of UTF-8
/// (docs/format/names.md). Names russet creates are at most 255 bytes; this bounds the
/// keys it accepts in a tree it rewrites.
const MAX_CATALOG_KEY: usize = 8 + 4 + 765 + 1;
/// Largest write request the mount accepts and budgets for when projecting headroom.
pub const MAX_WRITE_BYTES: u32 = 1 << 20;
/// The two xid copies beyond the documented volume fields, as seen in the fixtures.
const VOLUME_XID_OFFSETS: [usize; 2] = [1056, 1120];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Read(#[from] russet_core::Error),
    #[error(transparent)]
    Allocation(#[from] crate::alloc::Error),
    #[error(transparent)]
    Tree(#[from] crate::btree::Error),
    #[error("unsupported transaction: {0}")]
    Unsupported(&'static str),
    #[error("invalid transaction: {0}")]
    Corrupt(&'static str),
    #[error("object {0:#x} has no committed mapping")]
    MissingMapping(u64),
    #[error("transaction identifier, extent or counter overflow")]
    Overflow,
    #[error("the transaction has no changes to prepare")]
    Empty,
}

/// The volume's filesystem-record identifier and object counts. The transaction
/// computes the block counters from its allocations and retired extents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeCounters {
    pub next_obj_id: u64,
    pub files: u64,
    pub directories: u64,
    pub symlinks: u64,
    pub other_objects: u64,
}

impl VolumeCounters {
    fn read(sb: &ApfsSuperblock) -> Self {
        Self {
            next_obj_id: sb.next_obj_id.get(),
            files: sb.num_files.get(),
            directories: sb.num_directories.get(),
            symlinks: sb.num_symlinks.get(),
            other_objects: sb.num_other_fsobjects.get(),
        }
    }

    fn store(self, sb: &mut ApfsSuperblock) {
        sb.next_obj_id = self.next_obj_id.into();
        sb.num_files = self.files.into();
        sb.num_directories = self.directories.into();
        sb.num_symlinks = self.symlinks.into();
        sb.num_other_fsobjects = self.other_objects.into();
    }
}

/// One writable mount. Keep the same value across transactions on that mount and
/// advance it only when the checkpoint's superblock has been flushed successfully.
#[derive(Default)]
pub struct MountSession {
    stamped: bool,
}

impl MountSession {
    pub fn mark_durable(&mut self) {
        self.stamped = true;
    }
}

#[derive(Debug)]
pub struct PlacedObject {
    pub block: u64,
    pub bytes: AlignedBuf,
}

/// A candidate awaiting checkpoint placement and the pre-commit check.
#[derive(Debug)]
pub struct Prepared {
    pub xid: u64,
    pub(crate) base_checksum: u64,
    /// Checksummed objects in dependency order, with physical destinations.
    pub objects: Vec<PlacedObject>,
    pub allocation: Sealed,
    pub committed_bitmap: std::sync::Arc<crate::device::Bitmap>,
    /// Data reserved for write-through, which this layer does not write.
    pub data_extents: Vec<Extent>,
    pub(crate) streamed: Vec<Range<u64>>,
    pub(crate) written_ranges: Vec<WrittenRange>,
    pub(crate) file_updates: Vec<russet_core::check::FileUpdate>,
    /// Data and metadata going onto the main free queue under `xid`.
    pub retired_extents: Vec<Extent>,
    pub(crate) deleted: BTreeSet<u64>,
    pub(crate) changes: russet_core::check::MetadataChanges,
    /// The committed file data this transaction retires, which the session may release
    /// once it is two transactions old.
    pub(crate) data_retired: Vec<Extent>,
    /// The candidate's container superblock. Its checkpoint indices and object
    /// count still need placement, and its checksum is zero until then.
    pub container_superblock: AlignedBuf,
}

#[derive(Clone)]
pub struct Txn {
    allocator: Allocator,
    catalog: MutTree,
    extentref: MutTree,
    /// The volume's document-id index, a virtual tree beside the catalog, when it has
    /// one (docs/format/document-ids.md).
    doc_ids: Option<MutTree>,
    name_rule: NameRule,
    volume_omap: ObjectMap,
    container_omap: ObjectMap,
    volume_block: u64,
    volume_oid: u64,
    volume_superblock: AlignedBuf,
    container_superblock: AlignedBuf,
    counters: VolumeCounters,
    original_counters: VolumeCounters,
    next_oid: u64,
    data_extents: Vec<Extent>,
    data_retired: Vec<Extent>,
    pub(crate) deleted: BTreeSet<u64>,
    /// Renames, links and attribute changes of objects from before the mount.
    pub(crate) changes: russet_core::check::MetadataChanges,
    pub(crate) files: BTreeMap<InodeId, crate::ops::file::FileData>,
    pub(crate) streamed: Vec<Range<u64>>,
    block_size: u64,
    /// The volume key of an encrypted volume, `None` on a plain one.
    key: Option<Arc<VolumeKey>>,
}

fn subtract(range: Range<u64>, cut: &Range<u64>) -> impl Iterator<Item = Range<u64>> {
    [
        range.start..range.end.min(cut.start),
        range.start.max(cut.end)..range.end,
    ]
    .into_iter()
    .filter(|r| !r.is_empty())
}

impl Txn {
    /// Opens the stage A transaction views on a single plain volume. Call after
    /// admission to a writable mount and while holding the container's writer lock.
    pub fn begin(committed: &Container) -> Result<Self, Error> {
        Self::begin_keyed(committed, None, None)
    }

    /// Uses an explicit free-space floor in blocks, for example on a small test image.
    pub fn begin_with_floor(committed: &Container, floor: u64) -> Result<Self, Error> {
        Self::begin_keyed(committed, Some(floor), None)
    }

    /// `begin`, or `begin_with_floor` when `floor` is given, on a plain volume or, with
    /// its volume key, a one-key software-encrypted one (step B).
    pub fn begin_keyed(
        committed: &Container,
        floor: Option<u64>,
        key: Option<Arc<VolumeKey>>,
    ) -> Result<Self, Error> {
        let allocator = match floor {
            Some(floor) => Allocator::load_with_floor(committed, floor)?,
            None => Allocator::load(committed)?,
        };
        Self::load(committed, allocator, key)
    }

    pub(crate) fn begin_for_session(
        committed: &Container,
        floor: u64,
        session: Option<Arc<SessionAllocation>>,
        key: Option<Arc<VolumeKey>>,
    ) -> Result<Self, Error> {
        Self::load(
            committed,
            Allocator::load_for_session(committed, floor, session)?,
            key,
        )
    }

    fn load(
        committed: &Container,
        allocator: Allocator,
        key: Option<Arc<VolumeKey>>,
    ) -> Result<Self, Error> {
        let volumes = committed.volume_superblocks()?;
        let [(index, volume)] = volumes.as_slice() else {
            return Err(Error::Unsupported("expected a single volume"));
        };
        let nx = committed.superblock();
        let volume_oid = nx
            .fs_oid
            .get(*index)
            .map(|oid| oid.get())
            .ok_or(Error::Corrupt("volume identifier slot"))?;
        let flags = volume.incompatible_features.get();
        let encrypted = volume.fs_flags.get() & FS_UNENCRYPTED == 0;
        // Step B writes one-key software encryption only, with the volume's key.
        let key = match key {
            Some(key) if encrypted => Some(key),
            None if !encrypted => None,
            Some(_) => return Err(Error::Unsupported("a volume key for a plain volume")),
            None => return Err(Error::Unsupported("an encrypted volume without its key")),
        };
        if (encrypted && volume.fs_flags.get() & FS_ONEKEY == 0)
            || flags & INCOMPAT_SEALED_VOLUME != 0
            || volume.num_snapshots.get() != 0
            || volume.revert_to_xid.get() != 0
            || volume.revert_to_sblock_oid.get() != 0
            || volume.er_state_oid.get() != 0
        {
            return Err(Error::Unsupported(
                "expected a plain or one-key volume, unsealed, with no snapshots, pending revert or encryption transition",
            ));
        }
        let container_omap = ObjectMap::load(committed, nx.omap_oid.get(), true, 0)?;
        let (mapping, volume_block) = container_omap
            .original(volume_oid)
            .ok_or(Error::MissingMapping(volume_oid))?;
        if volume.header.oid.get() != volume_oid
            || volume.header.xid != mapping.xid
            || volume.header.type_and_flags.get() & OBJ_STORAGE_MASK != 0
        {
            return Err(Error::Corrupt("volume superblock mapping"));
        }
        // Every catalog node of an encrypted volume is encrypted, and so mapped.
        let value_flags = if encrypted { VAL_ENCRYPTED } else { 0 };
        let volume_omap = ObjectMap::load(committed, volume.omap_oid.get(), false, value_flags)?;
        let blocks = committed.blocks();
        let catalog_blocks = match &key {
            Some(key) => blocks.decrypted(key.xts()),
            None => blocks.clone(),
        };
        let name_rule = if flags & INCOMPAT_CASE_INSENSITIVE != 0 {
            NameRule::CaseInsensitive
        } else if flags & INCOMPAT_NORMALIZATION_INSENSITIVE != 0 {
            NameRule::NormalizationInsensitive
        } else {
            NameRule::Exact
        };
        let catalog = MutTree::load(
            &catalog_blocks,
            volume.root_tree_oid.get(),
            MAX_CATALOG_KEY,
            compare_keys(name_rule),
            |oid| {
                volume_omap
                    .original(oid)
                    .map(|(_, block)| block)
                    .ok_or(russet_core::Error::NotFound)
            },
        )?;
        let extentref = MutTree::load(
            blocks,
            volume.extentref_tree_oid.get(),
            size_of::<u64>(),
            compare_keys(NameRule::Exact),
            Ok,
        )?;
        if catalog.storage() != Storage::Virtual || extentref.storage() != Storage::Physical {
            return Err(Error::Corrupt("catalog or extent-reference storage type"));
        }
        // Encrypted as the catalog is on an encrypted volume (docs/format/document-ids.md).
        let doc_ids = match volume.doc_id_tree_oid.get() {
            0 => None,
            root => {
                let tree = MutTree::load(
                    &catalog_blocks,
                    root,
                    size_of::<u32>(),
                    compare_document_ids,
                    |oid| {
                        volume_omap
                            .original(oid)
                            .map(|(_, block)| block)
                            .ok_or(russet_core::Error::NotFound)
                    },
                )?;
                if tree.storage() != Storage::Virtual {
                    return Err(Error::Corrupt("document-id index storage type"));
                }
                Some(tree)
            }
        };
        let next_oid = nx.next_oid.get();
        let highest_oid = committed
            .checkpoint_mappings()
            .iter()
            .map(|map| map.oid.get())
            .chain([container_omap.highest_oid(), volume_omap.highest_oid()])
            .max()
            .unwrap_or(0);
        if next_oid < 1024 || next_oid <= highest_oid {
            return Err(Error::Corrupt(
                "next object identifier overlaps committed objects",
            ));
        }
        let counters = VolumeCounters::read(volume);
        Ok(Self {
            allocator,
            catalog,
            extentref,
            doc_ids,
            name_rule,
            volume_omap,
            container_omap,
            volume_block,
            volume_oid,
            volume_superblock: blocks.read_object(volume_block, "writable volume superblock")?,
            container_superblock: committed_superblock(committed)?,
            counters,
            original_counters: counters,
            next_oid,
            data_extents: Vec::new(),
            data_retired: Vec::new(),
            deleted: BTreeSet::new(),
            changes: russet_core::check::MetadataChanges::default(),
            files: BTreeMap::new(),
            streamed: Vec::new(),
            block_size: u64::from(committed.block_size()),
            key,
        })
    }

    /// The volume key's cipher on an encrypted volume: what file data and catalog
    /// nodes are written with.
    pub(crate) fn xts(&self) -> Option<Xts> {
        self.key.as_ref().map(|key| key.xts())
    }

    /// Whether the volume is encrypted, so its extents carry `crypto_id` and flag 0x01.
    pub fn encrypted(&self) -> bool {
        self.key.is_some()
    }

    pub fn xid(&self) -> u64 {
        self.allocator.xid()
    }
    pub(crate) fn block_size(&self) -> u64 {
        self.block_size
    }
    pub fn name_rule(&self) -> NameRule {
        self.name_rule
    }
    pub fn available(&self) -> u64 {
        self.allocator.available()
    }
    pub fn catalog(&self) -> &MutTree {
        &self.catalog
    }
    pub fn catalog_mut(&mut self) -> &mut MutTree {
        &mut self.catalog
    }
    pub fn extentref(&self) -> &MutTree {
        &self.extentref
    }
    pub fn extentref_mut(&mut self) -> &mut MutTree {
        &mut self.extentref
    }
    /// The document-id index, for the edits that move or drop an inode's document id.
    /// A volume without one has no inode carrying an id, so asking is corruption.
    pub(crate) fn document_ids_mut(&mut self) -> Result<&mut MutTree, Error> {
        self.doc_ids
            .as_mut()
            .ok_or(Error::Corrupt("a document id without a document-id index"))
    }
    pub fn volume_counters(&self) -> &VolumeCounters {
        &self.counters
    }
    pub fn volume_counters_mut(&mut self) -> &mut VolumeCounters {
        &mut self.counters
    }

    /// Groups the tree and counter changes belonging to one catalog operation.
    pub(crate) fn edit<R, E>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<R, E>,
    ) -> Result<R, E> {
        self.catalog.begin_edits();
        self.extentref.begin_edits();
        if let Some(tree) = &mut self.doc_ids {
            tree.begin_edits();
        }
        let counters = self.counters;
        let result = operation(self);
        self.catalog.finish_edits(result.is_ok());
        self.extentref.finish_edits(result.is_ok());
        if let Some(tree) = &mut self.doc_ids {
            tree.finish_edits(result.is_ok());
        }
        if result.is_err() {
            self.counters = counters;
        }
        result
    }

    /// The data blocks this transaction has reserved so far.
    #[cfg(test)]
    pub(crate) fn data_extents(&self) -> &[Extent] {
        &self.data_extents
    }

    pub fn is_empty(&self) -> bool {
        self.catalog.changed_nodes().next().is_none()
            && self.extentref.changed_nodes().next().is_none()
            && self
                .doc_ids
                .as_ref()
                .is_none_or(|t| t.changed_nodes().next().is_none())
            && self.counters == self.original_counters
            && self.data_extents.is_empty()
            && self.data_retired.is_empty()
            && self.files.is_empty()
    }

    /// Reserves blocks for file data. The caller writes their contents and stages
    /// the corresponding catalog and extent-reference records.
    pub fn reserve_data(&mut self, blocks: u64, hint: Option<u64>) -> Result<Extent, Error> {
        let extent = self.allocator.alloc(blocks, hint)?;
        self.data_extents.push(extent);
        Ok(extent)
    }

    pub(crate) fn owns_data(&self, range: &std::ops::Range<u64>) -> bool {
        // A coalesced file extent can span adjacent reservations from several writes.
        self.allocator.owns_pending(range)
    }

    /// Queues committed file data whose references the caller has removed.
    pub fn retire_data(&mut self, extent: Extent) -> Result<(), Error> {
        self.update_file_extents(&[], &[extent])
    }

    pub(crate) fn update_file_extents(
        &mut self,
        release: &[Extent],
        retire: &[Extent],
    ) -> Result<(), Error> {
        for &extent in retire {
            let range = extent
                .range()
                .filter(|r| r.end <= self.allocator.committed_bitmap().len())
                .ok_or(Error::Overflow)?;
            if range
                .into_iter()
                .any(|block| !self.allocator.committed_bitmap().get(block))
            {
                return Err(Error::Corrupt("retiring data that was never committed"));
            }
        }
        self.allocator.update_file_extents(release, retire)?;
        for cut in release.iter().filter_map(|e| e.range()) {
            self.data_extents = self
                .data_extents
                .iter()
                .filter_map(|e| e.range())
                .flat_map(|range| subtract(range, &cut))
                .map(|r| Extent {
                    start: r.start,
                    blocks: r.end.saturating_sub(r.start),
                })
                .collect();
            self.streamed = std::mem::take(&mut self.streamed)
                .into_iter()
                .flat_map(|range| subtract(range, &cut))
                .collect();
        }
        self.data_retired.extend_from_slice(retire);
        Ok(())
    }

    pub fn abandon(self) {
        drop(self);
    }

    /// Consumes the transaction and returns a fully placed ordinary-object batch and
    /// the inputs for checkpoint placement, without writing the device. A failed
    /// prepare does not advance the mount's first-commit stamp.
    pub fn prepare(mut self, modified_at_ns: u64, mount: &MountSession) -> Result<Prepared, Error> {
        if self.is_empty() {
            return Err(Error::Empty);
        }
        if self.counters.next_obj_id < self.original_counters.next_obj_id {
            return Err(Error::Corrupt(
                "volume's next object identifier moved backwards",
            ));
        }
        let mut written_ranges = Vec::new();
        let mut file_updates = Vec::new();
        let block_size = self.block_size;
        let mut broke_clone = false;
        for (inode, file) in std::mem::take(&mut self.files) {
            broke_clone |= file.broke_clone();
            file_updates.push(file.expectation(inode, block_size));
            file.written_ranges(inode, block_size, &mut written_ranges)?;
        }
        let xid = self.xid();
        let ids = stage_mappings(
            &self.catalog,
            &mut self.volume_omap,
            &mut self.next_oid,
            xid,
        )?;
        let doc_ids = match &self.doc_ids {
            Some(tree) => stage_mappings(tree, &mut self.volume_omap, &mut self.next_oid, xid)?,
            None => BTreeMap::new(),
        };
        self.container_omap.stage(self.volume_oid, xid)?;
        let data_added = blocks(&self.data_extents)?;
        let data_retired = blocks(&self.data_retired)?;
        let retired_data = self.data_retired.clone();
        let mut plan = Plan {
            retired: std::mem::take(&mut self.data_retired),
            ..Plan::default()
        };
        let (catalog, old_catalog) = plan.tree(&self.catalog, &mut self.allocator)?;
        let (extents, old_extents) = plan.tree(&self.extentref, &mut self.allocator)?;
        let (indexed, old_indexed) = match &self.doc_ids {
            Some(tree) => plan.tree(tree, &mut self.allocator)?,
            None => (0, 0),
        };
        let (omap, old_omap) = plan.omap(&self.volume_omap, &mut self.allocator)?;
        plan.copy_object(self.volume_block, &mut self.allocator)?;
        plan.omap(&self.container_omap, &mut self.allocator)?;
        let volume_added = [data_added, catalog, extents, indexed, omap]
            .into_iter()
            .try_fold(0, add)?;
        let volume_retired = [
            data_retired,
            old_catalog,
            old_extents,
            old_indexed,
            old_omap,
        ]
        .into_iter()
        .try_fold(0, add)?;
        let committed = self.allocator.committed_counts();
        let volume_blocks = add(
            committed
                .volume_blocks
                .checked_sub(volume_retired)
                .ok_or(Error::Overflow)?,
            volume_added,
        )?;
        let omap_blocks = add(self.container_omap.tree.info().node_count.get(), 1)?;
        let counts = AllocationCounts {
            volume_blocks,
            container_omap_blocks: omap_blocks,
        };
        let mut placement = Placement::new(&mut self.allocator, plan.blocks, xid)?;
        let xts = self.xts();
        placement.catalog(&self.catalog, &ids, &mut self.volume_omap, xts.as_ref())?;
        if let Some(tree) = &self.doc_ids {
            placement.catalog(tree, &doc_ids, &mut self.volume_omap, xts.as_ref())?;
        }
        let extent_root = placement.physical_tree(&self.extentref)?;
        let volume_map = placement.omap(self.volume_omap)?;
        let volume_block = placement.next_block()?;
        let mut volume_bytes = self.volume_superblock;
        volume_header(
            &mut volume_bytes,
            xid,
            modified_at_ns,
            !mount.stamped,
            self.counters,
            VolumePlacement {
                broke_clone,
                extent_root,
                volume_map,
                volume_blocks,
                data_added,
                data_retired,
            },
        )?;
        placement.push(volume_block, volume_bytes)?;
        self.container_omap
            .set_address(self.volume_oid, xid, volume_block)?;
        let map = placement.omap(self.container_omap)?;
        let objects = placement.finish()?;
        let committed_bitmap = self.allocator.shared_committed_bitmap();
        let allocation = self.allocator.seal(counts, self.next_oid)?;
        let mut container_superblock = self.container_superblock;
        let (nx, _) = NxSuperblock::mut_from_prefix(&mut container_superblock)
            .map_err(|_| Error::Corrupt("container superblock"))?;
        let base_checksum = nx.header.checksum.get();
        nx.header.checksum = 0.into();
        nx.header.xid = xid.into();
        nx.next_xid = add(xid, 1)?.into();
        nx.next_oid = allocation.next_oid.into();
        nx.omap_oid = map.into();
        Ok(Prepared {
            xid,
            base_checksum,
            objects,
            allocation,
            committed_bitmap,
            data_extents: self.data_extents,
            streamed: self.streamed,
            written_ranges,
            file_updates,
            retired_extents: plan.retired,
            deleted: self.deleted,
            changes: self.changes,
            data_retired: retired_data,
            container_superblock,
        })
    }
}

/// Stages the volume object map for a virtual tree's edits, the catalog's or the
/// document-id index's: removed nodes lose their mappings, and changed ones are mapped
/// at `xid`, a new node taking the next object identifier. Returns each changed node's
/// identifier.
fn stage_mappings(
    tree: &MutTree,
    omap: &mut ObjectMap,
    next_oid: &mut u64,
    xid: u64,
) -> Result<BTreeMap<NodeId, u64>, Error> {
    for removed in tree.removed_nodes() {
        if omap.original(removed.oid).map(|(_, block)| block) != Some(removed.block) {
            return Err(Error::Corrupt(
                "removed virtual-tree mapping disagrees with the original block",
            ));
        }
        omap.detach(removed.oid)?;
    }
    let mut ids = BTreeMap::new();
    for node in tree.changed_nodes() {
        let oid = match node.id() {
            NodeId::Existing(oid) => oid,
            NodeId::New(_) => {
                let oid = *next_oid;
                *next_oid = add(oid, 1)?;
                oid
            }
        };
        let old = omap.original(oid).map(|(_, block)| block);
        if old != node.original().map(|original| original.block) {
            return Err(Error::Corrupt(
                "changed virtual-tree mapping disagrees with the original block",
            ));
        }
        omap.stage(oid, xid)?;
        ids.insert(node.id(), oid);
    }
    Ok(ids)
}

struct VolumePlacement {
    broke_clone: bool,
    extent_root: u64,
    volume_map: u64,
    volume_blocks: u64,
    data_added: u64,
    data_retired: u64,
}

fn volume_header(
    bytes: &mut [u8],
    xid: u64,
    now: u64,
    stamp: bool,
    counters: VolumeCounters,
    placed: VolumePlacement,
) -> Result<(), Error> {
    let (v, _) =
        ApfsSuperblock::mut_from_prefix(bytes).map_err(|_| Error::Corrupt("volume superblock"))?;
    v.header.xid = xid.into();
    v.omap_oid = placed.volume_map.into();
    v.extentref_tree_oid = placed.extent_root.into();
    v.alloc_count = placed.volume_blocks.into();
    v.total_blocks_alloced = add(v.total_blocks_alloced.get(), placed.data_added)?.into();
    v.total_blocks_freed = add(v.total_blocks_freed.get(), placed.data_retired)?.into();
    v.last_mod_time = now.into();
    if placed.broke_clone {
        v.cloneinfo_xid = xid.into();
    }
    counters.store(v);
    if stamp {
        let mut id = [0; 32];
        let name = concat!("russet (", env!("CARGO_PKG_VERSION"), ")").as_bytes();
        id.get_mut(..name.len())
            .ok_or(Error::Corrupt("writer identity is too long"))?
            .copy_from_slice(name);
        let mut previous = ModifiedBy {
            id,
            timestamp: now.into(),
            last_xid: xid.into(),
        };
        for entry in &mut v.modified_by {
            std::mem::swap(entry, &mut previous);
        }
    }
    for offset in VOLUME_XID_OFFSETS {
        let end = offset
            .checked_add(size_of::<u64>())
            .ok_or(Error::Overflow)?;
        bytes
            .get_mut(offset..end)
            .ok_or(Error::Corrupt("volume superblock's xid copies"))?
            .copy_from_slice(&xid.to_le_bytes());
    }
    Ok(())
}

/// Preserve the full selected superblock, including bytes beyond the parsed fields.
fn committed_superblock(container: &Container) -> Result<AlignedBuf, Error> {
    let nx = container.superblock();
    let slots = nx.xp_desc_blocks.get();
    let index = nx.xp_desc_index.get();
    let len = nx.xp_desc_len.get();
    if slots == 0 || slots & XP_NONCONTIGUOUS != 0 || index >= slots || len == 0 || len > slots {
        return Err(Error::Corrupt("checkpoint superblock position"));
    }
    let last = add(u64::from(index), u64::from(len))?
        .checked_sub(1)
        .ok_or(Error::Overflow)?;
    let slot = last.checked_rem(u64::from(slots)).ok_or(Error::Overflow)?;
    let addr = add(nx.xp_desc_base.get(), slot)?;
    let bytes = container
        .blocks()
        .read_object(addr, "committed container superblock")?;
    let selected = parse::<NxSuperblock>(&bytes, "committed container superblock", addr)?;
    if selected.as_bytes() != nx.as_bytes() {
        return Err(Error::Corrupt(
            "descriptor slot differs from the selected checkpoint",
        ));
    }
    Ok(bytes)
}

fn blocks(extents: &[Extent]) -> Result<u64, Error> {
    extents.iter().map(|e| e.blocks).try_fold(0, add)
}

fn add(a: u64, b: u64) -> Result<u64, Error> {
    a.checked_add(b).ok_or(Error::Overflow)
}

#[cfg(test)]
mod tests;
