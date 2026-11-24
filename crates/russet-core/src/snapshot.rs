//! Snapshots: listing a volume's snapshot metadata tree and finding the one to open.
//!
//! The tree holds two records per snapshot: a name record (name to xid), which listing
//! follows, and a metadata record keyed by the xid, which names the volume superblock
//! saved when the snapshot was taken. `Volume::open` reads that superblock and resolves
//! every object at the snapshot's xid.

use std::cmp::Ordering;
use std::sync::Arc;

use zerocopy::FromBytes;

use crate::btree::BTree;
use crate::cache::NodeCache;
use crate::catalog::split_key;
use crate::device::Blocks;
use crate::omap::Omap;
use crate::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK};
use crate::ondisk::omap::VAL_ENCRYPTED;
use crate::ondisk::snapshot::{
    SNAP_META_PENDING_DATALESS, SnapMetaVal, SnapNameVal, TYPE_SNAP_METADATA, TYPE_SNAP_NAME,
};
use crate::ondisk::{ApfsSuperblock, c_string, parse};
use crate::{Error, Result, corrupt};

/// Which snapshot to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotSelector {
    /// The name as stored, compared byte for byte.
    Name(String),
    Xid(u64),
}

/// One snapshot of a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub name: String,
    /// The transaction the snapshot was taken at; objects written later are not in it.
    pub xid: u64,
    /// Nanoseconds since 1970, UTC.
    pub created_ns: u64,
    /// Flagged as being made dataless; such a snapshot is refused.
    pub dataless: bool,
    /// Physical address of the volume superblock saved for the snapshot.
    pub superblock: u64,
}

/// Opens the snapshot metadata tree of `sb`, or `None` when the volume has none. A
/// virtual tree resolves through `omap` at `xid`; its nodes must be plaintext.
pub(crate) fn tree(
    blocks: &Blocks,
    nodes: NodeCache,
    omap: &Arc<Omap>,
    xid: u64,
    sb: &ApfsSuperblock,
) -> Result<Option<BTree>> {
    let root = sb.snap_meta_tree_oid.get();
    if root == 0 {
        return Ok(None);
    }
    let tree = if sb.snap_meta_tree_type.get() & OBJ_STORAGE_MASK == OBJ_PHYSICAL {
        BTree::open(blocks.clone(), nodes, root, compare_keys, Ok)?
    } else {
        let (omap, at) = (Arc::clone(omap), sb.omap_oid.get());
        let resolve = move |oid| {
            let entry = omap
                .lookup(oid, xid)?
                .ok_or(corrupt("snapshot tree mapping", at))?;
            if entry.flags & VAL_ENCRYPTED != 0 {
                return Err(corrupt("snapshot tree node is encrypted", entry.paddr));
            }
            Ok(entry.paddr)
        };
        BTree::open(blocks.clone(), nodes, root, compare_keys, resolve)?
    };
    Ok(Some(tree))
}

/// Every snapshot that has a name record, oldest first.
pub(crate) fn list(tree: Option<&BTree>) -> Result<Vec<SnapshotInfo>> {
    let Some(tree) = tree else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    let mut metadata = Vec::new();
    tree.scan(&[], |key, val, at| {
        let (oid, kind, tail) = split_key(key).ok_or(corrupt("snapshot tree key", at))?;
        match kind {
            TYPE_SNAP_NAME => {
                let name = tail.get(2..).ok_or(corrupt("snapshot name key", at))?;
                let xid = parse::<SnapNameVal>(val, "snapshot name record", at)?;
                names.push((c_string(name), xid.snap_xid.get(), at));
            }
            TYPE_SNAP_METADATA => {
                let meta = SnapMetaVal::read_from_prefix(val)
                    .map_err(|_| corrupt("snapshot metadata record", at))?
                    .0;
                metadata.push((oid, meta));
            }
            _ => {}
        }
        Ok(true)
    })?;
    // Sorted for a binary search, so that a tree of many records is not quadratic.
    metadata.sort_by_key(|(oid, _)| *oid);
    let mut out = names
        .into_iter()
        .map(|(name, xid, at)| {
            let (_, meta) = metadata
                .binary_search_by_key(&xid, |(oid, _)| *oid)
                .ok()
                .and_then(|i| metadata.get(i))
                .ok_or(corrupt("snapshot without metadata", at))?;
            Ok(SnapshotInfo {
                name,
                xid,
                created_ns: meta.create_time.get(),
                dataless: meta.flags.get() & SNAP_META_PENDING_DATALESS != 0,
                superblock: meta.sblock_oid.get(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    out.sort_by_key(|s| s.xid);
    Ok(out)
}

/// The snapshot `selector` names, `NotFound` when there is none.
pub fn find(snapshots: &[SnapshotInfo], selector: &SnapshotSelector) -> Result<SnapshotInfo> {
    snapshots
        .iter()
        .find(|s| match selector {
            SnapshotSelector::Name(name) => &s.name == name,
            SnapshotSelector::Xid(xid) => s.xid == *xid,
        })
        .cloned()
        .ok_or(Error::NotFound)
}

/// Orders keys by identifier, then record type, then the name of a name record. A key
/// too short to have a header sorts first, so an empty key starts a scan.
fn compare_keys(a: &[u8], b: &[u8]) -> Ordering {
    key_fields(a).cmp(&key_fields(b))
}

fn key_fields(key: &[u8]) -> Option<(u64, u8, Option<&[u8]>)> {
    split_key(key).map(|(oid, kind, tail)| (oid, kind, tail.get(2..)))
}
