use std::collections::BTreeMap;

use russet_core::crypto::Xts;
use russet_core::crypto::xts::first_unit;
use russet_core::device::AlignedBuf;

use crate::alloc::{Allocator, Extent};
use crate::btree::{MutTree, NodeId};

use super::omap::ObjectMap;
use super::{Error, PlacedObject, add};

#[derive(Default)]
pub(super) struct Plan {
    pub blocks: u64,
    pub retired: Vec<Extent>,
}

impl Plan {
    /// Retires the old copies of affected nodes and returns (new blocks, retired blocks).
    pub fn tree(&mut self, tree: &MutTree, allocator: &mut Allocator) -> Result<(u64, u64), Error> {
        let mut copied = 0;
        let mut retired = 0;
        for node in tree.changed_nodes() {
            copied = add(copied, 1)?;
            if let Some(original) = node.original() {
                self.retire(original.block, allocator)?;
                retired = add(retired, 1)?;
            }
        }
        for original in tree.removed_nodes() {
            self.retire(original.block, allocator)?;
            retired = add(retired, 1)?;
        }
        self.blocks = add(self.blocks, copied)?;
        Ok((copied, retired))
    }

    pub fn omap(
        &mut self,
        omap: &ObjectMap,
        allocator: &mut Allocator,
    ) -> Result<(u64, u64), Error> {
        let (mut copied, mut retired) = self.tree(&omap.tree, allocator)?;
        if copied != 0 {
            self.copy_object(omap.block, allocator)?;
            copied = add(copied, 1)?;
            retired = add(retired, 1)?;
        }
        Ok((copied, retired))
    }

    pub fn copy_object(&mut self, old: u64, allocator: &mut Allocator) -> Result<(), Error> {
        self.retire(old, allocator)?;
        self.blocks = add(self.blocks, 1)?;
        Ok(())
    }

    fn retire(&mut self, block: u64, allocator: &mut Allocator) -> Result<(), Error> {
        let extent = Extent {
            start: block,
            blocks: 1,
        };
        allocator.free_later(extent)?;
        self.retired.push(extent);
        Ok(())
    }
}

pub(super) struct Placement {
    xid: u64,
    blocks: std::vec::IntoIter<u64>,
    objects: Vec<PlacedObject>,
}

impl Placement {
    pub fn new(allocator: &mut Allocator, blocks: u64, xid: u64) -> Result<Self, Error> {
        let capacity = usize::try_from(blocks).map_err(|_| Error::Overflow)?;
        let mut addresses = Vec::with_capacity(capacity);
        match allocator.alloc(blocks, None) {
            Ok(extent) => addresses.extend(extent.range().ok_or(Error::Overflow)?),
            Err(crate::alloc::Error::NoSpace { .. }) if allocator.free_blocks() >= blocks => {
                for _ in 0..blocks {
                    addresses.push(allocator.alloc(1, None)?.start);
                }
            }
            Err(err) => return Err(err.into()),
        }
        Ok(Self {
            xid,
            blocks: addresses.into_iter(),
            objects: Vec::with_capacity(capacity),
        })
    }

    pub fn next_block(&mut self) -> Result<u64, Error> {
        self.blocks
            .next()
            .ok_or(Error::Corrupt("metadata needed more blocks than staged"))
    }

    pub fn push(&mut self, block: u64, mut bytes: AlignedBuf) -> Result<(), Error> {
        stamp(&mut bytes)?;
        self.objects.push(PlacedObject { block, bytes });
        Ok(())
    }

    /// Places the catalog's changed nodes and maps them. On an encrypted volume each
    /// node is checksummed in plaintext, then encrypted with its own block as the tweak,
    /// as macOS writes them; its mapping carries the map's encrypted flag.
    pub fn catalog(
        &mut self,
        tree: &MutTree,
        ids: &BTreeMap<NodeId, u64>,
        omap: &mut ObjectMap,
        xts: Option<&Xts>,
    ) -> Result<(), Error> {
        let mut placed = BTreeMap::new();
        for node in tree.changed_nodes() {
            let block = self.next_block()?;
            let oid = ids
                .get(&node.id())
                .copied()
                .ok_or(Error::Corrupt("catalog node has no staged identifier"))?;
            let mut bytes = node.encode(oid, self.xid, |child| resolve(&placed, child))?;
            stamp(&mut bytes)?;
            if let Some(xts) = xts {
                let size = u32::try_from(bytes.len()).map_err(|_| Error::Overflow)?;
                xts.encrypt_units(first_unit(block, size), &mut bytes);
            }
            self.objects.push(PlacedObject { block, bytes });
            placed.insert(node.id(), oid);
            omap.set_address(oid, self.xid, block)?;
        }
        Ok(())
    }

    pub fn physical_tree(&mut self, tree: &MutTree) -> Result<u64, Error> {
        let mut placed = BTreeMap::new();
        for node in tree.changed_nodes() {
            let block = self.next_block()?;
            let bytes = node.encode(block, self.xid, |child| resolve(&placed, child))?;
            self.push(block, bytes)?;
            placed.insert(node.id(), block);
        }
        Ok(resolve(&placed, tree.root())?)
    }

    pub fn omap(&mut self, omap: ObjectMap) -> Result<u64, Error> {
        if omap.tree.changed_nodes().next().is_none() {
            return Ok(omap.block);
        }
        let root = self.physical_tree(&omap.tree)?;
        let block = self.next_block()?;
        self.push(block, omap.with_root(block, self.xid, root)?)?;
        Ok(block)
    }

    pub fn finish(self) -> Result<Vec<PlacedObject>, Error> {
        if !self.blocks.as_slice().is_empty() {
            return Err(Error::Corrupt("unused staged metadata blocks"));
        }
        Ok(self.objects)
    }
}

fn resolve(placed: &BTreeMap<NodeId, u64>, child: NodeId) -> Result<u64, crate::btree::Error> {
    if let Some(&id) = placed.get(&child) {
        return Ok(id);
    }
    match child {
        NodeId::Existing(oid) => Ok(oid),
        NodeId::New(_) => Err(crate::btree::Error::InvalidNode(
            "child not placed before its parent",
        )),
    }
}

fn stamp(bytes: &mut [u8]) -> Result<(), Error> {
    let (head, rest) = bytes
        .split_first_chunk_mut::<8>()
        .ok_or(Error::Corrupt("short object checksum"))?;
    *head = russet_core::checksum::fletcher64(rest).to_le_bytes();
    Ok(())
}
