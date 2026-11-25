use std::collections::BTreeMap;

use russet_core::Container;
use russet_core::device::AlignedBuf;
use russet_core::omap;
use russet_core::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK, TYPE_OMAP};
use russet_core::ondisk::{OmapKey, OmapPhys, OmapVal, parse};
use zerocopy::{FromBytes, IntoBytes};

use crate::btree::{MutTree, Storage};

use super::Error;

const MANUALLY_MANAGED: u32 = 1;

#[derive(Clone)]
pub(super) struct ObjectMap {
    pub block: u64,
    bytes: AlignedBuf,
    pub tree: MutTree,
    size: u32,
    /// The flags every mapping carries: `VAL_ENCRYPTED` in an encrypted volume's
    /// map, whose objects are all encrypted, else none.
    value_flags: u32,
    original: BTreeMap<u64, (OmapKey, u64)>,
}

impl ObjectMap {
    /// Loads the object map at `block`. Every mapping must carry `value_flags`, which
    /// new mappings get too.
    pub fn load(
        container: &Container,
        block: u64,
        is_container_map: bool,
        value_flags: u32,
    ) -> Result<Self, Error> {
        let blocks = container.blocks();
        let bytes = blocks.read_object(block, "writable object map")?;
        let map = parse::<OmapPhys>(&bytes, "writable object map", block)?;
        let header = &map.header;
        if header.oid.get() != block
            || header.kind() != TYPE_OMAP
            || header.type_and_flags.get() & OBJ_STORAGE_MASK != OBJ_PHYSICAL
            || header.xid.get() == 0
            || header.xid.get() > container.xid()
        {
            return Err(Error::Corrupt("object-map header"));
        }
        let flags = if is_container_map {
            MANUALLY_MANAGED
        } else {
            0
        };
        if map.flags.get() != flags
            || map.snap_count.get() != 0
            || map.snapshot_tree_oid.get() != 0
            || map.most_recent_snap.get() != 0
            || map.pending_revert_min.get() != 0
            || map.pending_revert_max.get() != 0
        {
            return Err(Error::Unsupported(
                "object map with snapshots, a revert or unsupported flags",
            ));
        }
        let tree = MutTree::load(
            blocks,
            map.tree_oid.get(),
            size_of::<OmapKey>(),
            omap::compare_keys,
            Ok,
        )?;
        if tree.storage() != Storage::Physical
            || tree.info().key_size.get() as usize != size_of::<OmapKey>()
            || tree.info().val_size.get() as usize != size_of::<OmapVal>()
        {
            return Err(Error::Corrupt("object-map tree format"));
        }
        let size = container.block_size();
        let mut original = BTreeMap::new();
        for entry in tree.records()? {
            let key = *parse::<OmapKey>(&entry.key, "object-map key", block)?;
            let raw = entry
                .value
                .as_deref()
                .ok_or(Error::Corrupt("ghost object-map entry"))?;
            let value = parse::<OmapVal>(raw, "object-map value", block)?;
            let oid = key.oid.get();
            let at = value.paddr.get();
            if oid == 0
                || key.xid.get() == 0
                || key.xid.get() > container.xid()
                || value.flags.get() != value_flags
                || value.size.get() != size
                || at == 0
                || at >= container.block_count()
                || original.insert(oid, (key, at)).is_some()
            {
                return Err(Error::Corrupt(
                    "object map needs one live block per identifier, all with the same flags",
                ));
            }
        }
        Ok(Self {
            block,
            bytes,
            tree,
            size,
            value_flags,
            original,
        })
    }

    pub fn original(&self, oid: u64) -> Option<(OmapKey, u64)> {
        self.original.get(&oid).copied()
    }

    pub fn highest_oid(&self) -> u64 {
        self.original.last_key_value().map_or(0, |(&oid, _)| oid)
    }

    /// Installs the candidate key and reserves a fixed-width value. Its address is
    /// filled once all of the dirty paths are known and the batch has been allocated.
    pub fn stage(&mut self, oid: u64, xid: u64) -> Result<(), Error> {
        let key = OmapKey {
            oid: oid.into(),
            xid: xid.into(),
        };
        let value = self.value(0);
        if let Some((old, _)) = self.original(oid) {
            // These trees have no snapshots. The previous checkpoint still has its
            // original map; the candidate keeps exactly one mapping per identifier.
            match self.tree.remove(old.as_bytes()) {
                Ok(()) => {}
                // Keep the sole child in place while changing its key. The extra
                // fixed-size entry fits its one-record leaf.
                Err(crate::btree::Error::EmptyParent) => {
                    self.tree.insert(key.as_bytes(), Some(value))?;
                    self.tree.remove(old.as_bytes())?;
                    return Ok(());
                }
                Err(err) => return Err(err.into()),
            }
        }
        self.tree.insert(key.as_bytes(), Some(value))?;
        Ok(())
    }

    pub fn detach(&mut self, oid: u64) -> Result<(), Error> {
        let (old, _) = self.original(oid).ok_or(Error::MissingMapping(oid))?;
        self.tree.remove(old.as_bytes())?;
        Ok(())
    }

    pub fn set_address(&mut self, oid: u64, xid: u64, block: u64) -> Result<(), Error> {
        let key = OmapKey {
            oid: oid.into(),
            xid: xid.into(),
        };
        let value = self.value(block);
        self.tree.replace(key.as_bytes(), Some(value))?;
        Ok(())
    }

    pub fn with_root(mut self, oid: u64, xid: u64, root: u64) -> Result<AlignedBuf, Error> {
        let (map, _) = OmapPhys::mut_from_prefix(&mut self.bytes)
            .map_err(|_| Error::Corrupt("object-map header"))?;
        map.header.oid = oid.into();
        map.header.xid = xid.into();
        map.tree_oid = root.into();
        Ok(self.bytes)
    }

    fn value(&self, block: u64) -> Vec<u8> {
        OmapVal {
            flags: self.value_flags.into(),
            size: self.size.into(),
            paddr: block.into(),
        }
        .as_bytes()
        .to_vec()
    }
}
