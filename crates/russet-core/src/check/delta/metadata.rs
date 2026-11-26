use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use zerocopy::IntoBytes;

use crate::btree::BTree;
use crate::btree::KeyCmp;
use crate::cache::{SMALL_NODE_BYTES, node_cache};
use crate::catalog::{
    InodeId, compare_document_ids, compare_keys, decode_inode, plain_key, split_key,
};
use crate::container::read_volume_superblock;
use crate::device::Blocks;
use crate::names::NameRule;
use crate::ondisk::catalog::TYPE_INODE;
use crate::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK, TYPE_DOC_ID_TREE, TYPE_OMAP};
use crate::ondisk::omap::{OmapKey, OmapVal, VAL_ENCRYPTED};
use crate::ondisk::volume::{FS_UNENCRYPTED, INCOMPAT_SEALED_VOLUME};
use crate::ondisk::{ApfsSuperblock, ObjHeader, parse};
use crate::{Container, Result, Volume, VolumeKey, corrupt, omap};

use super::allocation::Allocation;
use super::{
    Findings, Invariant, Runs, SessionExpectation, attributes_read_back, count, merge, operations,
};
use crate::check::trees::{DeltaWalk, Storage, Tree};
use crate::check::{intersect, omap_object};

type Record = (Vec<u8>, Vec<u8>);

pub(in crate::check) struct Records<'a> {
    pub old: Vec<&'a Record>,
    pub new: Vec<&'a Record>,
}

impl<'a> Records<'a> {
    fn diff(old: &'a DeltaWalk, new: &'a DeltaWalk) -> Self {
        let old = old.records.iter().collect::<BTreeSet<_>>();
        let new = new.records.iter().collect::<BTreeSet<_>>();
        Self {
            old: old.difference(&new).copied().collect(),
            new: new.difference(&old).copied().collect(),
        }
    }
}

pub(super) fn check(
    old: &Container,
    new: &Arc<Container>,
    allocation: &Allocation,
    session: &SessionExpectation<'_>,
    findings: &mut Findings,
) -> Result<()> {
    let mut check = Check {
        old,
        new,
        allocation,
        findings,
        removed: Vec::new(),
        added: Vec::new(),
    };
    let mut volumes = new
        .superblock()
        .fs_oid
        .iter()
        .enumerate()
        .filter(|(_, oid)| oid.get() != 0);
    let (index, oid) = volumes
        .next()
        .ok_or(corrupt("candidate has no volume", 0))?;
    let oid = oid.get();
    if volumes.next().is_some() {
        return Err(corrupt("delta check requires one volume", 0));
    }
    let (container_old, container_new) = check.object_maps(
        old.superblock().omap_oid.get(),
        new.superblock().omap_oid.get(),
        None,
    )?;
    let maps = Records::diff(&container_old, &container_new);
    let key = session
        .operations
        .keys
        .iter()
        .find(|(i, _)| *i == index)
        .map(|(_, key)| key);
    let (from, to) = match (lookup_volume(old, oid)?, lookup_volume(new, oid)?) {
        (from, to) if from != to => (from, to),
        _ => return Err(corrupt("candidate did not remap volume superblock", oid)),
    };
    let changed = check.map_changes(&maps, new.block_size(), 0);
    if changed.len() != 1 || !changed.contains(&oid) {
        check.findings.add(
            Invariant::Mappings,
            Some(to),
            Some(oid),
            "container object map changed more or less than the volume mapping".into(),
        );
    }
    let old_container_blocks = check.removed.len();
    let new_container_blocks = check.added.len();
    check.placed(from, to, oid, "volume superblock")?;
    let old_sb = read_volume_superblock(old.blocks(), from)?;
    let new_sb = read_volume_superblock(new.blocks(), to)?;
    if old_sb.header.oid.get() != oid
        || new_sb.header.oid.get() != oid
        || old_sb.header.xid.get() > old.xid()
        || new_sb.header.xid.get() != new.xid()
        // An encrypted volume is checked only with its key.
        || (old_sb.fs_flags.get() & FS_UNENCRYPTED == 0 && key.is_none())
        || old_sb.num_snapshots.get() != 0
        || new_sb.incompatible_features.get() & INCOMPAT_SEALED_VOLUME != 0
        || new_sb.extentref_tree_type.get() & OBJ_STORAGE_MASK != OBJ_PHYSICAL
        || new_sb.root_tree_type.get() & OBJ_STORAGE_MASK != 0
        || !same_volume(
            &old_sb, &new_sb, session.file_updates.iter().any(|f| f.broke_clone),
        )
    {
        return Err(corrupt(
            "candidate volume identity, storage or feature flags",
            to,
        ));
    }
    let (omap_old, omap_new) =
        check.object_maps(old_sb.omap_oid.get(), new_sb.omap_oid.get(), Some(index))?;
    let changed_records = Records::diff(&omap_old, &omap_new);
    // Every catalog node of an encrypted volume is encrypted, so mapped with the flag.
    let encrypted = old_sb.fs_flags.get() & FS_UNENCRYPTED == 0;
    let value_flags = if encrypted { VAL_ENCRYPTED } else { 0 };
    let changed = check.map_changes(&changed_records, new.block_size(), value_flags);
    let new_mappings = mapping_addresses(&changed_records.new);
    let old_mappings = mapping_addresses(&changed_records.old);

    let info = new.find_volume(&crate::VolumeSelector::Index(index))?;
    let copy = |key: &VolumeKey| VolumeKey::from_bytes(*key.bytes());
    let volume = Volume::open(new.clone(), &info, key.map(copy), None)?;
    // Catalog nodes are read through the volume key, and each must decrypt to a node
    // whose checksum verifies.
    let (old_blocks, new_blocks) = match key {
        Some(key) => (
            old.blocks().decrypted(key.xts()),
            new.blocks().decrypted(key.xts()),
        ),
        None => (old.blocks().clone(), new.blocks().clone()),
    };
    // With a document-id index, its changed nodes go to that tree.
    let doc_root = new_sb.doc_id_tree_oid.get();
    let (old_mappings, old_indexed) = split_index(&old_blocks, old_mappings, doc_root)?;
    let (new_mappings, new_indexed) = split_index(&new_blocks, new_mappings, doc_root)?;
    let cmp = compare_keys(volume.name_rule());
    let old_omap = omap::Omap::open(
        old.blocks().clone(),
        old_sb.omap_oid.get(),
        node_cache(SMALL_NODE_BYTES),
        1024,
    )?;
    let old_resolve = |oid| {
        old_omap
            .lookup(oid, old.xid())
            .ok()
            .flatten()
            .map(|m| m.paddr)
    };
    let new_resolve = |oid| {
        volume
            .omap()
            .lookup(oid, new.xid())
            .ok()
            .flatten()
            .map(|m| m.paddr)
    };
    let old_tree = tree_in(
        old,
        &old_blocks,
        "catalog",
        &old_resolve,
        &cmp,
        Storage::Virtual,
        0x0e,
    );
    let new_tree = tree_in(
        new,
        &new_blocks,
        "catalog",
        &new_resolve,
        &cmp,
        Storage::Virtual,
        0x0e,
    );
    let (old_root, new_root) = (old_sb.root_tree_oid.get(), new_sb.root_tree_oid.get());
    let mut bridges = old_tree.virtual_paths(old_root, &old_mappings, check.findings);
    bridges.extend(new_tree.virtual_paths(new_root, &new_mappings, check.findings));
    let old_cat = old_tree.walk_delta(
        old_root,
        |oid| changed.contains(&oid),
        &bridges,
        false,
        check.findings,
    );
    let new_cat = new_tree.walk_delta(
        new_root,
        |oid| changed.contains(&oid),
        &bridges,
        true,
        check.findings,
    );
    new_cat.compare(&old_cat, &new_tree, check.findings);
    check.push_nodes(&old_cat, &new_cat);
    for (mappings, walked) in [(&old_mappings, &old_cat), (&new_mappings, &new_cat)] {
        for (&oid, &addr) in mappings {
            if !walked.nodes.contains(&(oid, addr)) {
                check.findings.add(
                    Invariant::Mappings,
                    Some(addr),
                    Some(oid),
                    "changed catalog mapping is unreachable".into(),
                );
            }
        }
    }
    if doc_root != 0 {
        let trees = [
            tree_in(
                old,
                &old_blocks,
                "document-id index",
                &old_resolve,
                &compare_document_ids,
                Storage::Virtual,
                TYPE_DOC_ID_TREE,
            ),
            tree_in(
                new,
                &new_blocks,
                "document-id index",
                &new_resolve,
                &compare_document_ids,
                Storage::Virtual,
                TYPE_DOC_ID_TREE,
            ),
        ];
        let [old_tree, new_tree] = &trees;
        let mut bridges = old_tree.virtual_paths(doc_root, &old_indexed, check.findings);
        bridges.extend(new_tree.virtual_paths(doc_root, &new_indexed, check.findings));
        let was = old_tree.walk_delta(
            doc_root,
            |oid| changed.contains(&oid),
            &bridges,
            false,
            check.findings,
        );
        let now = new_tree.walk_delta(
            doc_root,
            |oid| changed.contains(&oid),
            &bridges,
            true,
            check.findings,
        );
        now.compare(&was, new_tree, check.findings);
        check.push_nodes(&was, &now);
        for (mappings, walked) in [(&old_indexed, &was), (&new_indexed, &now)] {
            for (&oid, &addr) in mappings {
                if !walked.nodes.contains(&(oid, addr)) {
                    check.findings.add(
                        Invariant::Mappings,
                        Some(addr),
                        Some(oid),
                        "changed document-id index mapping is unreachable".into(),
                    );
                }
            }
        }
        let index = volume
            .document_ids()?
            .ok_or(corrupt("candidate's document-id index", doc_root))?;
        let catalog = Records::diff(&old_cat, &new_cat);
        document_ids(
            &catalog,
            &Records::diff(&was, &now),
            &index,
            &volume,
            new_sb.next_doc_id.get(),
            check.findings,
        )?;
    }
    let cmp = compare_keys(NameRule::Exact);
    let (old_ext, new_ext) = check.physical_tree(
        "extent-reference tree",
        old_sb.extentref_tree_oid.get(),
        new_sb.extentref_tree_oid.get(),
        &cmp,
        0x0f,
    );
    let catalog = Records::diff(&old_cat, &new_cat);
    let extents = Records::diff(&old_ext, &new_ext);
    let (old_data, new_data) = crate::check::volume::delta::check(
        &catalog,
        &extents,
        &volume,
        &old_sb,
        session,
        new.block_size(),
        check.findings,
    )?;
    if old_sb
        .total_blocks_alloced
        .get()
        .checked_add(count(&new_data))
        != Some(new_sb.total_blocks_alloced.get())
        || old_sb
            .total_blocks_freed
            .get()
            .checked_add(count(&old_data))
            != Some(new_sb.total_blocks_freed.get())
    {
        check.findings.add(
            Invariant::Counts,
            Some(to),
            Some(oid),
            "volume data block history disagrees with the data extent delta".into(),
        );
    }
    check.removed.extend(old_data);
    check.added.extend(new_data);
    let was = count(&check.removed).saturating_sub((old_container_blocks as u64).saturating_add(1));
    let now = count(&check.added).saturating_sub((new_container_blocks as u64).saturating_add(1));
    if old_sb
        .alloc_count
        .get()
        .checked_sub(was)
        .and_then(|n| n.checked_add(now))
        != Some(new_sb.alloc_count.get())
    {
        check.findings.add(
            Invariant::Counts,
            Some(to),
            Some(oid),
            "volume allocation count disagrees with the changed trees and data".into(),
        );
    }
    check.reconcile();
    operations(&volume, session.operations, check.findings);
    attributes_read_back(&volume, session.changes, check.findings);
    Ok(())
}

/// Splits a volume object map's changed mappings into the catalog's and, when the
/// volume has a document-id index at `root`, the index's, told apart by their nodes'
/// subtype as read through `blocks`, the volume key's view on an encrypted volume.
fn split_index(
    blocks: &Blocks,
    mappings: BTreeMap<u64, u64>,
    root: u64,
) -> Result<(BTreeMap<u64, u64>, BTreeMap<u64, u64>)> {
    if root == 0 {
        return Ok((mappings, BTreeMap::new()));
    }
    let mut indexed = BTreeMap::new();
    let mut catalog = BTreeMap::new();
    for (oid, addr) in mappings {
        let block = blocks.read(addr, blocks.block_size() as usize, "changed virtual node")?;
        let header = parse::<ObjHeader>(&block, "changed virtual node", addr)?;
        if header.subtype.get() == TYPE_DOC_ID_TREE {
            indexed.insert(oid, addr);
        } else {
            catalog.insert(oid, addr);
        }
    }
    Ok((catalog, indexed))
}

/// Checks the document-id index against the catalog's changes
/// (docs/format/document-ids.md). Each changed inode carrying an id is indexed by it;
/// an inode that gave up or took its id with it leaves no entry naming it; and each
/// changed entry names an inode carrying its id, below `next_doc_id`, while a removed
/// one names an inode that no longer does.
fn document_ids(
    catalog: &Records<'_>,
    index: &Records<'_>,
    tree: &BTree,
    volume: &Volume,
    next_doc_id: u32,
    findings: &mut Findings,
) -> Result<()> {
    let carried = |id: u64| -> Result<Option<u32>> {
        match volume.catalog().get(&plain_key(id, TYPE_INODE))? {
            Some(value) => Ok(decode_inode(InodeId(id), &value, 0)?.document_id),
            None => Ok(None),
        }
    };
    let indexed = |doc: u32| -> Result<Option<u64>> {
        Ok(tree
            .get(&doc.to_le_bytes())?
            .and_then(|v| v.first_chunk::<8>().map(|b| u64::from_le_bytes(*b))))
    };
    let mut bad = |id: u64, msg: &str| {
        findings.add(Invariant::Objects, None, Some(id), msg.into());
    };
    let inodes = |records: &[&Record]| -> Vec<(u64, u32)> {
        records
            .iter()
            .filter_map(|(key, value)| match split_key(key) {
                Some((id, TYPE_INODE, _)) => decode_inode(InodeId(id), value, 0)
                    .ok()?
                    .document_id
                    .map(|doc| (id, doc)),
                _ => None,
            })
            .collect()
    };
    for (id, doc) in inodes(&catalog.new) {
        if indexed(doc)? != Some(id) {
            bad(id, "changed inode's document id is not indexed to it");
        }
    }
    for (id, doc) in inodes(&catalog.old) {
        if carried(id)? != Some(doc) && indexed(doc)? == Some(id) {
            bad(id, "document-id index names an inode that gave up the id");
        }
    }
    let entry = |(key, value): &&Record| {
        Some((
            u32::from_le_bytes(*key.first_chunk::<4>()?),
            u64::from_le_bytes(*value.first_chunk::<8>()?),
        ))
    };
    for (doc, id) in index.new.iter().filter_map(entry) {
        if doc >= next_doc_id || carried(id)? != Some(doc) {
            bad(
                id,
                "changed document-id entry names an inode without its id",
            );
        }
    }
    for (doc, id) in index.old.iter().filter_map(entry) {
        if indexed(doc)?.is_none() && carried(id)? == Some(doc) {
            bad(id, "document-id entry removed while its inode keeps the id");
        }
    }
    Ok(())
}

fn same_volume(old: &ApfsSuperblock, new: &ApfsSuperblock, broke_clone: bool) -> bool {
    let mut identity = new.clone();
    if broke_clone {
        if new.cloneinfo_xid != new.header.xid {
            return false;
        }
        identity.cloneinfo_xid = old.cloneinfo_xid;
    }
    identity.header.checksum = old.header.checksum;
    identity.header.xid = old.header.xid;
    identity.xid_copy = old.xid_copy;
    identity.omap_oid = old.omap_oid;
    identity.extentref_tree_oid = old.extentref_tree_oid;
    identity.alloc_count = old.alloc_count;
    identity.total_blocks_alloced = old.total_blocks_alloced;
    identity.total_blocks_freed = old.total_blocks_freed;
    identity.last_mod_time = old.last_mod_time;
    identity.modified_by = old.modified_by;
    identity.next_obj_id = old.next_obj_id;
    identity.num_files = old.num_files;
    identity.num_directories = old.num_directories;
    identity.num_symlinks = old.num_symlinks;
    identity.num_other_fsobjects = old.num_other_fsobjects;
    identity.as_bytes() == old.as_bytes()
}

struct Check<'a> {
    old: &'a Container,
    new: &'a Container,
    allocation: &'a Allocation,
    findings: &'a mut Findings,
    removed: Runs,
    added: Runs,
}

impl Check<'_> {
    fn placed(
        &mut self,
        previous: u64,
        candidate: u64,
        oid: u64,
        what: &'static str,
    ) -> Result<()> {
        if previous == candidate {
            return Ok(());
        }
        let object = self.new.blocks().read_object(candidate, what)?;
        let header = parse::<ObjHeader>(&object, what, candidate)?;
        if header.xid.get() != self.new.xid() || header.oid.get() != oid {
            self.findings.add(
                Invariant::Objects,
                Some(candidate),
                Some(oid),
                format!("{what} has the wrong identifier or transaction ID"),
            );
        }
        self.removed.push((previous, 1));
        self.added.push((candidate, 1));
        Ok(())
    }

    fn object_maps(
        &mut self,
        from: u64,
        to: u64,
        volume: Option<usize>,
    ) -> Result<(DeltaWalk, DeltaWalk)> {
        let old = omap_object(self.old, from, volume, self.findings, &mut Vec::new())
            .ok_or(corrupt("committed object map", from))?;
        let new = omap_object(self.new, to, volume, self.findings, &mut Vec::new())
            .ok_or(corrupt("candidate object map", to))?;
        self.placed(from, to, to, "object map")?;
        Ok(self.physical_tree("object map", old, new, &omap::compare_keys, TYPE_OMAP))
    }

    fn physical_tree(
        &mut self,
        what: &str,
        from: u64,
        to: u64,
        cmp: &KeyCmp,
        subtype: u32,
    ) -> (DeltaWalk, DeltaWalk) {
        let identity = Some;
        let old = tree(self.old, what, &identity, cmp, Storage::Physical, subtype);
        let new = tree(self.new, what, &identity, cmp, Storage::Physical, subtype);
        let was = old.walk_delta(
            from,
            |b| contains(&self.allocation.retired, b),
            &Default::default(),
            false,
            self.findings,
        );
        let now = new.walk_delta(
            to,
            |b| contains(&self.allocation.ordinary, b),
            &Default::default(),
            true,
            self.findings,
        );
        now.compare(&was, &new, self.findings);
        self.push_nodes(&was, &now);
        (was, now)
    }

    fn push_nodes(&mut self, old: &DeltaWalk, new: &DeltaWalk) {
        self.removed.extend(old.nodes.iter().map(|&(_, p)| (p, 1)));
        self.added.extend(new.nodes.iter().map(|&(_, p)| (p, 1)));
    }

    /// The identifiers whose mappings changed. Every changed mapping must carry
    /// `flags`: `VAL_ENCRYPTED` in an encrypted volume's map, else none.
    fn map_changes(&mut self, records: &Records<'_>, size: u32, flags: u32) -> BTreeSet<u64> {
        let mut changed = BTreeSet::new();
        for (records, fresh) in [(&records.old, false), (&records.new, true)] {
            let mut seen = BTreeSet::new();
            for (key, value) in records.iter().copied() {
                let key = parse::<OmapKey>(key, "object map key", 0);
                let entry = parse::<OmapVal>(value, "object map value", 0);
                match (key, entry) {
                    (Ok(key), Ok(entry)) => {
                        let id = key.oid.get();
                        changed.insert(id);
                        if !seen.insert(id)
                            || id == 0
                            || entry.paddr.get() == 0
                            || entry.flags.get() != flags
                            || entry.size.get() != size
                            || (fresh && key.xid.get() != self.new.xid())
                        {
                            self.findings.add(
                                Invariant::Mappings,
                                Some(entry.paddr.get()),
                                Some(id),
                                "duplicate mapping or invalid size, flags, address or xid".into(),
                            );
                        }
                    }
                    _ => self.findings.add(
                        Invariant::Mappings,
                        None,
                        None,
                        "malformed changed mapping".into(),
                    ),
                }
            }
        }
        changed
    }

    fn reconcile(&mut self) {
        let allocated = merge(self.added.iter().copied());
        let retired = merge(self.removed.iter().copied());
        if count(&allocated) != count(&self.added)
            || count(&retired) != count(&self.removed)
            || !intersect(&allocated, &retired).is_empty()
            || allocated != self.allocation.ordinary
            || retired != self.allocation.retired
        {
            self.findings.add(
                Invariant::Allocation,
                None,
                None,
                "reachable changes, ordinary writes and main queue additions disagree or overlap"
                    .into(),
            );
        }
    }
}

fn tree<'a>(
    container: &'a Container,
    what: &str,
    resolve: &'a dyn Fn(u64) -> Option<u64>,
    cmp: &'a KeyCmp,
    storage: Storage,
    subtype: u32,
) -> Tree<'a> {
    tree_in(
        container,
        container.blocks(),
        what,
        resolve,
        cmp,
        storage,
        subtype,
    )
}

/// `tree` reading its nodes through `blocks`, such as a catalog's decrypting view.
fn tree_in<'a>(
    container: &'a Container,
    blocks: &'a Blocks,
    what: &str,
    resolve: &'a dyn Fn(u64) -> Option<u64>,
    cmp: &'a KeyCmp,
    storage: Storage,
    subtype: u32,
) -> Tree<'a> {
    Tree {
        what: what.to_owned(),
        blocks,
        resolve,
        cmp,
        storage,
        subtype,
        max_xid: container.xid(),
    }
}

fn lookup_volume(container: &Container, oid: u64) -> Result<u64> {
    container
        .omap()
        .lookup(oid, container.xid())?
        .map(|m| m.paddr)
        .ok_or(corrupt("volume superblock mapping", oid))
}

fn mapping_addresses(records: &[&Record]) -> BTreeMap<u64, u64> {
    records
        .iter()
        .filter_map(|(key, value)| {
            let key = parse::<OmapKey>(key, "", 0).ok()?;
            let val = parse::<OmapVal>(value, "", 0).ok()?;
            Some((key.oid.get(), val.paddr.get()))
        })
        .collect()
}

fn contains(runs: &[(u64, u64)], block: u64) -> bool {
    let at = runs.partition_point(|&(start, _)| start <= block);
    at.checked_sub(1)
        .and_then(|i| runs.get(i))
        .is_some_and(|&(start, len)| block < start.saturating_add(len))
}
