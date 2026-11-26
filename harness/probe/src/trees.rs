//! `probe trees <image>`: the shape of the first volume's catalog, extent-reference tree
//! and object map, node by node, for the empty-parent capture
//! (`harness/experiments/empty-parent/`). Each node is listed in key order with its
//! identifier, block, level, key count, first key and children, and each tree with the
//! counts its root's footer records, so that two states of a volume show which nodes a
//! delete emptied, removed or collapsed.

use std::sync::Arc;

use russet_core::btree::{FixedSizes, Node};
use russet_core::{Container, FileDevice, Volume};
use serde_json::{Value, json};

use crate::Result;

pub fn report(path: &str) -> Result<Value> {
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(path)?))?);
    let info = container.volumes()?.into_iter().next().ok_or("no volume")?;
    let volume = Volume::open(container.clone(), &info, None, None)?;
    let sb = volume.superblock();
    let xid = sb.header.xid.get();
    let blocks = container.blocks();
    let omap = volume.omap();
    let virtual_addr = |oid: u64| -> Result<u64> {
        Ok(omap
            .lookup(oid, xid)?
            .ok_or_else(|| format!("no mapping for {oid:#x}"))?
            .paddr)
    };
    let mut mappings = Vec::new();
    omap.records(|oid, oxid, entry| {
        mappings.push(json!([oid, oxid, entry.paddr]));
        true
    })?;
    let omap_root = {
        let buf = blocks.read(sb.omap_oid.get(), blocks.block_size() as usize, "omap")?;
        russet_core::ondisk::parse::<russet_core::ondisk::OmapPhys>(&buf, "omap", 0)?
            .tree_oid
            .get()
    };
    Ok(json!({
        "xid": xid,
        "catalog": tree(blocks, sb.root_tree_oid.get(), &virtual_addr, true)?,
        "extentref": tree(blocks, sb.extentref_tree_oid.get(), &|oid| Ok(oid), false)?,
        "omap": tree(blocks, omap_root, &|oid| Ok(oid), false)?,
        "omap_mappings": mappings,
    }))
}

/// Every node below `root`, depth first in key order. `catalog` decodes each first key's
/// object identifier and record type.
fn tree(
    blocks: &russet_core::device::Blocks,
    root: u64,
    resolve: &dyn Fn(u64) -> Result<u64>,
    catalog: bool,
) -> Result<Value> {
    let read = |oid: u64, sizes| -> Result<Node> {
        let addr = resolve(oid)?;
        let bytes = blocks.read(addr, blocks.block_size() as usize, "tree node")?;
        Ok(Node::decode(addr, bytes, sizes)?)
    };
    let root_node = read(root, None)?;
    let info = *root_node.info().ok_or("root without footer")?;
    let (key, val) = (info.key_size.get() as usize, info.val_size.get() as usize);
    let sizes = (key != 0 && val != 0).then_some(FixedSizes { key, val });
    let height = u64::from(root_node.level()) + 1;
    let mut nodes = Vec::new();
    let mut pending = vec![(root, Some(root_node))];
    while let Some((oid, node)) = pending.pop() {
        let node = match node {
            Some(node) => node,
            None => read(oid, sizes)?,
        };
        let children: Vec<u64> = if node.is_leaf() {
            Vec::new()
        } else {
            (0..node.len()).filter_map(|i| node.child(i)).collect()
        };
        for &child in children.iter().rev() {
            pending.push((child, None));
        }
        let first = node.key(0).map(|k| describe(k, catalog));
        nodes.push(json!({
            "oid": oid,
            "addr": node.addr(),
            "level": node.level(),
            "keys": node.len(),
            "first": first,
            "children": children,
        }));
    }
    Ok(json!({
        "height": height,
        "key_count": info.key_count.get(),
        "node_count": info.node_count.get(),
        "nodes": nodes,
    }))
}

/// A key as hex, with a catalog key's object identifier and record type in front.
fn describe(key: &[u8], catalog: bool) -> String {
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    match key.first_chunk::<8>() {
        Some(head) if catalog => {
            let v = u64::from_le_bytes(*head);
            format!("{:#x}/{} {hex}", v & 0x0fff_ffff_ffff_ffff, v >> 60)
        }
        _ => hex,
    }
}
