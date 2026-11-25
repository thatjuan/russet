//! Object maps: virtual object identifier and xid to physical address.

use std::cmp::Ordering;

use crate::btree::BTree;
use crate::cache::{Cache, CacheStats, NodeCache, Weight};
use crate::device::Blocks;
use crate::ondisk::object::TYPE_OMAP;
use crate::ondisk::omap::VAL_DELETED;
use crate::ondisk::{OmapKey, OmapPhys, OmapVal, parse};
use crate::{Result, corrupt};

const KEY_LEN: usize = size_of::<OmapKey>();
const VAL_LEN: usize = size_of::<OmapVal>();

/// Where one version of a virtual object is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OmapEntry {
    pub paddr: u64,
    /// `ondisk::omap::VAL_*` bits; `VAL_ENCRYPTED` marks objects under the volume key.
    pub flags: u32,
    pub size: u32,
}

/// An object map, read through its physical B-tree. Lookups are cached by identifier
/// and xid, since a mounted volume never changes.
pub struct Omap {
    tree: BTree,
    flags: u32,
    translations: Cache<(u64, u64), Option<OmapEntry>>,
}

impl Weight for Option<OmapEntry> {
    fn weight(&self) -> u64 {
        1
    }
}

impl Omap {
    /// Opens the object map object at physical block `addr`, keeping its tree's nodes in
    /// `nodes` and up to `translations` lookups.
    pub fn open(blocks: Blocks, addr: u64, nodes: NodeCache, translations: u64) -> Result<Omap> {
        let buf = blocks.read_object(addr, "object map")?;
        let omap: &OmapPhys = parse(&buf, "object map", addr)?;
        if omap.header.kind() != TYPE_OMAP {
            return Err(corrupt("object map type", addr));
        }
        // Object-map trees are physical: child identifiers are block addresses.
        let tree = BTree::open(blocks, nodes, omap.tree_oid.get(), compare_keys, Ok)?;
        let fixed = tree
            .root()
            .info()
            .map(|i| (i.key_size.get(), i.val_size.get()));
        if fixed != Some((KEY_LEN as u32, VAL_LEN as u32)) {
            return Err(corrupt("object map tree info", tree.root().addr()));
        }
        Ok(Omap {
            tree,
            flags: omap.flags.get(),
            translations: Cache::new(translations, 1, None),
        })
    }

    /// The tree, keyed by `OmapKey`.
    pub(crate) fn tree(&self) -> &BTree {
        &self.tree
    }

    /// `om_flags` (`ondisk::omap::OMAP_*`).
    pub fn flags(&self) -> u32 {
        self.flags
    }

    /// The entry for `oid` with the greatest xid not above `xid`, or `None` when there is
    /// none or that entry records a deletion.
    pub fn lookup(&self, oid: u64, xid: u64) -> Result<Option<OmapEntry>> {
        self.translations
            .get_or_load(&(oid, xid), || self.search(oid, xid))
    }

    /// Calls `f` with every record in key order, deleted ones included, until it returns
    /// false.
    pub fn records(&self, mut f: impl FnMut(u64, u64, OmapEntry) -> bool) -> Result<()> {
        let first = OmapKey {
            oid: 0.into(),
            xid: 0.into(),
        };
        let at = self.tree.root().addr();
        self.tree
            .scan(zerocopy::IntoBytes::as_bytes(&first), |key, val, _| {
                let key: &OmapKey = parse(key, "object map key", at)?;
                let val: &OmapVal = parse(val, "object map value", at)?;
                let entry = OmapEntry {
                    paddr: val.paddr.get(),
                    flags: val.flags.get(),
                    size: val.size.get(),
                };
                Ok(f(key.oid.get(), key.xid.get(), entry))
            })
    }

    /// The translation cache's counters.
    pub fn stats(&self) -> CacheStats {
        self.translations.stats()
    }

    /// `lookup` without the cache.
    fn search(&self, oid: u64, xid: u64) -> Result<Option<OmapEntry>> {
        let wanted = OmapKey {
            oid: oid.into(),
            xid: xid.into(),
        };
        let cursor = self.tree.seek(zerocopy::IntoBytes::as_bytes(&wanted))?;
        let Some((key, val)) = cursor.entry() else {
            return Ok(None);
        };
        let at = self.tree.root().addr();
        let key: &OmapKey = parse(key, "object map key", at)?;
        if key.oid.get() != oid {
            return Ok(None);
        }
        let val: &OmapVal = parse(val, "object map value", at)?;
        let flags = val.flags.get();
        if flags & VAL_DELETED != 0 {
            return Ok(None);
        }
        Ok(Some(OmapEntry {
            paddr: val.paddr.get(),
            flags,
            size: val.size.get(),
        }))
    }
}

/// Orders keys by oid, then xid. Keys are 16 bytes; the tree's info guarantees it.
pub fn compare_keys(a: &[u8], b: &[u8]) -> Ordering {
    let fields = |k: &[u8]| {
        let k = parse::<OmapKey>(k, "", 0).ok();
        k.map(|k| (k.oid.get(), k.xid.get()))
    };
    fields(a).cmp(&fields(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::btree::tests::{fixed_leaf, stamp};
    use crate::ondisk::ObjHeader;
    use std::sync::Arc;
    use zerocopy::IntoBytes;

    fn key(oid: u64, xid: u64) -> [u8; 16] {
        let mut k = [0u8; 16];
        k.copy_from_slice(
            OmapKey {
                oid: oid.into(),
                xid: xid.into(),
            }
            .as_bytes(),
        );
        k
    }

    fn val(flags: u32, paddr: u64) -> [u8; 16] {
        let mut v = [0u8; 16];
        v.copy_from_slice(
            OmapVal {
                flags: flags.into(),
                size: 4096.into(),
                paddr: paddr.into(),
            }
            .as_bytes(),
        );
        v
    }

    /// Block 1 holds the omap object, block 2 its tree.
    fn omap(entries: &[([u8; 16], [u8; 16])]) -> Omap {
        let mut phys = vec![0u8; 4096];
        let header = OmapPhys {
            header: ObjHeader {
                checksum: 0.into(),
                oid: 1.into(),
                xid: 1.into(),
                type_and_flags: (TYPE_OMAP | 0x4000_0000).into(),
                subtype: 0.into(),
            },
            flags: 0.into(),
            snap_count: 0.into(),
            tree_type: 0.into(),
            snapshot_tree_type: 0.into(),
            tree_oid: 2.into(),
            snapshot_tree_oid: 0.into(),
            most_recent_snap: 0.into(),
            pending_revert_min: 0.into(),
            pending_revert_max: 0.into(),
        };
        phys[..size_of::<OmapPhys>()].copy_from_slice(header.as_bytes());
        stamp(&mut phys);
        let mut image = vec![0u8; 4096];
        image.extend(phys);
        image.extend(fixed_leaf(entries));
        let blocks = Blocks::new(Arc::new(crate::MemDevice::new(image)), 4096);
        Omap::open(blocks, 1, crate::cache::node_cache(1 << 20), 16).unwrap()
    }

    #[test]
    fn lookup_takes_the_newest_xid_not_above() {
        // The example from the reference: oid 588 at xids 2101, 2202 and 2300.
        let map = omap(&[
            (key(500, 1), val(0, 50)),
            (key(588, 2101), val(0, 200)),
            (key(588, 2202), val(0, 300)),
            (key(588, 2300), val(0, 100)),
            (key(600, 2000), val(VAL_DELETED, 60)),
        ]);
        let paddr = |oid, xid| map.lookup(oid, xid).unwrap().map(|e| e.paddr);
        assert_eq!(paddr(588, 2300), Some(100));
        assert_eq!(paddr(588, 2290), Some(300));
        assert_eq!(paddr(588, 9999), Some(100));
        assert_eq!(paddr(588, 2000), None);
        assert_eq!(paddr(590, 9999), None);
        assert_eq!(paddr(600, 9999), None, "deleted");
        assert_eq!(paddr(1, 9999), None);
    }
}
