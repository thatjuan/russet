//! The space manager of the newest checkpoint: devices, chunk-info and address blocks,
//! chunk bitmaps, the internal pool and its bitmap ring, allocation zones, the free-queue
//! trees and the reaper. Offsets are those of `spaceman_phys_t` and its members in the
//! reference's field tables.

use russet_core::btree::{FixedSizes, Node};
use russet_core::checksum;
use russet_core::device::AlignedBuf;
use russet_core::ondisk::object::TYPE_MASK;
use serde_json::{Value, json};

use crate::{Image, Mapping, Result, describe, newest, u16_at, u32_at, u64_at};

const TYPE_SPACEMAN: u32 = 0x05;
const TYPE_REAPER: u32 = 0x11;
const TYPE_REAP_LIST: u32 = 0x12;

/// `spaceman_device_t` is 48 bytes, from offset 48; `spaceman_free_queue_t` 40 bytes,
/// from offset 200; the allocation-zone records (136 bytes each, 2 devices × 8) from 344.
const DEV: usize = 48;
const DEV_LEN: usize = 48;
const FQ: usize = 200;
const FQ_LEN: usize = 40;
const ZONES: usize = 344;
const ZONE_LEN: usize = 136;
const QUEUES: [&str; 3] = ["ip", "main", "tier2"];

pub fn report(img: &Image, ranges: bool) -> Result<Value> {
    let (_areas, cp) = newest(img)?;
    let find = |kind: u32| {
        cp.mappings
            .iter()
            .find(|m| m.type_and_flags & TYPE_MASK == kind)
            .cloned()
    };
    let sm_map = find(TYPE_SPACEMAN).ok_or("no space manager in the checkpoint")?;
    let sm = img.read(sm_map.paddr, sm_map.size as usize)?;
    if !checksum::verify(&sm) {
        return Err("space manager checksum".into());
    }

    let devices: Vec<Value> = (0..2)
        .map(|d| {
            let o = DEV + d * DEV_LEN;
            json!({
                "block_count": u64_at(&sm, o),
                "chunk_count": u64_at(&sm, o + 8),
                "cib_count": u32_at(&sm, o + 16),
                "cab_count": u32_at(&sm, o + 20),
                "free_count": u64_at(&sm, o + 24),
                "addr_offset": u32_at(&sm, o + 32),
            })
        })
        .collect();

    let ip_block_count = u64_at(&sm, 152);
    let ip_bm_size = u32_at(&sm, 160);
    let ip_bm_block_count = u32_at(&sm, 164);
    let ip_bm_base = u64_at(&sm, 168);
    let ip_base = u64_at(&sm, 176);
    let xid_offset = u32_at(&sm, 324) as usize;
    let bitmap_offset = u32_at(&sm, 328) as usize;
    let free_next_offset = u32_at(&sm, 332) as usize;

    let zones: Vec<Value> = (0..16)
        .filter_map(|i| {
            let o = ZONES + i * ZONE_LEN;
            let rec = sm.get(o..o + ZONE_LEN)?;
            if rec.iter().all(|&b| b == 0) {
                return None;
            }
            let previous: Vec<[u64; 2]> = (0..7)
                .map(|p| [u64_at(rec, 16 + p * 16), u64_at(rec, 24 + p * 16)])
                .collect();
            Some(json!({
                "device": i / 8,
                "index": i % 8,
                "current": [u64_at(rec, 0), u64_at(rec, 8)],
                "previous": previous,
                "zone_id": u16_at(rec, 128),
                "previous_index": u16_at(rec, 130),
            }))
        })
        .collect();

    // Chunk-info blocks of the main device, directly or through address blocks.
    let main_cibs = cib_addresses(img, &sm, 0)?;
    let mut cibs = Vec::new();
    let (mut bits_set, mut chunk_free_sum) = (0u64, 0u64);
    let mut runs: Vec<[u64; 2]> = Vec::new();
    for (cab, addr) in &main_cibs {
        let b = img.block(*addr)?;
        let count = u32_at(&b, 36) as usize;
        let mut chunks = Vec::new();
        for i in 0..count {
            let o = 40 + i * 32;
            let (xid, start) = (u64_at(&b, o), u64_at(&b, o + 8));
            let block_count = u32_at(&b, o + 16) & 0xfffff;
            let free_count = u32_at(&b, o + 20) & 0xfffff;
            let bitmap = u64_at(&b, o + 24);
            let set = if bitmap == 0 {
                0
            } else {
                let bm = img.block(bitmap)?;
                if ranges {
                    collect_runs(&bm, block_count, start, &mut runs);
                }
                count_bits(&bm, block_count)
            };
            bits_set += set;
            chunk_free_sum += free_count;
            chunks.push(json!({
                "xid": xid, "addr": start, "block_count": block_count,
                "free_count": free_count, "bitmap_addr": bitmap, "bits_set": set,
                "consistent": bitmap == 0 && free_count == block_count
                    || set + free_count == block_count,
            }));
        }
        cibs.push(json!({
            "addr": addr, "cab": cab, "header": describe(&b),
            "index": u32_at(&b, 32), "chunk_count": count, "chunks": chunks,
        }));
    }
    let cabs: Vec<Value> = {
        let mut v: Vec<u64> = main_cibs.iter().filter_map(|(cab, _)| *cab).collect();
        v.dedup();
        v.into_iter()
            .map(|addr| {
                let b = img.block(addr)?;
                Ok(json!({
                    "addr": addr, "header": describe(&b),
                    "index": u32_at(&b, 32), "cib_count": u32_at(&b, 36),
                }))
            })
            .collect::<Result<_>>()?
    };

    let ip_slots: Vec<_> = (0..ip_bm_size as usize)
        .map(|i| u16_at(&sm, bitmap_offset + 2 * i))
        .collect();
    let ip_xids: Vec<_> = (0..ip_bm_size as usize)
        .map(|i| u64_at(&sm, xid_offset + 8 * i))
        .collect();
    let mut ip_used = Vec::new();
    for (i, &slot) in ip_slots.iter().enumerate() {
        let bitmap = img.block(ip_bm_base + slot)?;
        let bits = bitmap.len() as u64 * 8;
        let start = i as u64 * bits;
        ip_used.extend(
            (0..ip_block_count.saturating_sub(start).min(bits))
                .filter(|&i| bit(&bitmap, i))
                .map(|i| ip_base + start + i),
        );
    }
    let free_next: Vec<u64> = (0..ip_bm_block_count as usize)
        .map(|i| u16_at(&sm, free_next_offset + 2 * i))
        .collect();

    let queues: Vec<Value> = (0..3)
        .map(|q| {
            let o = FQ + q * FQ_LEN;
            let tree = u64_at(&sm, o + 8);
            let mut v = json!({
                "name": QUEUES[q],
                "count": u64_at(&sm, o),
                "tree_oid": tree,
                "oldest_xid": u64_at(&sm, o + 16),
                "node_limit": u16_at(&sm, o + 24),
            });
            if tree != 0 {
                match walk_queue(img, &cp.mappings, tree) {
                    Ok(w) => {
                        v["nodes"] = json!(w.nodes);
                        v["blocks"] = json!(w.entries.iter().map(|e| e[2]).sum::<u64>());
                        v["entries"] = json!(w.entries);
                    }
                    Err(e) => v["error"] = json!(e.to_string()),
                }
            }
            v
        })
        .collect();

    let reaper = match find(TYPE_REAPER) {
        Some(m) => {
            let r = img.read(m.paddr, m.size as usize)?;
            json!({
                "next_reap_id": u64_at(&r, 32), "completed_id": u64_at(&r, 40),
                "head": u64_at(&r, 48), "tail": u64_at(&r, 56), "flags": u32_at(&r, 64),
                "rlcount": u32_at(&r, 68), "type": u32_at(&r, 72), "size": u32_at(&r, 76),
                "fs_oid": u64_at(&r, 80), "oid": u64_at(&r, 88), "xid": u64_at(&r, 96),
                "nrle_flags": u32_at(&r, 104), "state_buffer_size": u32_at(&r, 108),
                "state_buffer_nonzero": r.get(112..).is_some_and(|s| s.iter().any(|&b| b != 0)),
            })
        }
        None => Value::Null,
    };
    let reap_lists: Vec<Value> = cp
        .mappings
        .iter()
        .filter(|m| m.type_and_flags & TYPE_MASK == TYPE_REAP_LIST)
        .map(|m| {
            let r = img.read(m.paddr, m.size as usize)?;
            Ok(json!({
                "oid": m.oid, "next": u64_at(&r, 32), "flags": u32_at(&r, 40),
                "max": u32_at(&r, 44), "count": u32_at(&r, 48), "first": u32_at(&r, 52),
                "last": u32_at(&r, 56), "free": u32_at(&r, 60),
            }))
        })
        .collect::<Result<_>>()?;

    let mut out = json!({
        "xid": cp.xid,
        "spaceman": {"paddr": sm_map.paddr, "size": sm_map.size, "oid": sm_map.oid},
        "block_size": u32_at(&sm, 32),
        "blocks_per_chunk": u32_at(&sm, 36),
        "chunks_per_cib": u32_at(&sm, 40),
        "cibs_per_cab": u32_at(&sm, 44),
        "devices": devices,
        "flags": u32_at(&sm, 144),
        "ip_bm_tx_multiplier": u32_at(&sm, 148),
        "ip_block_count": ip_block_count,
        "ip_bm_size_in_blocks": ip_bm_size,
        "ip_bm_block_count": ip_bm_block_count,
        "ip_bm_base": ip_bm_base,
        "ip_base": ip_base,
        "fs_reserve_block_count": u64_at(&sm, 184),
        "fs_reserve_alloc_count": u64_at(&sm, 192),
        "ip_bm_free_head": u16_at(&sm, 320),
        "ip_bm_free_tail": u16_at(&sm, 322),
        "ip_bm_xid": ip_xids.first(),
        "ip_bitmap_slot": ip_slots.first(),
        "ip_bm_xids": ip_xids,
        "ip_bitmap_slots": ip_slots,
        "ip_bm_free_next": free_next,
        "ip_used": ip_used,
        "version": u32_at(&sm, 336),
        "struct_size": u32_at(&sm, 340),
        "zones": zones,
        "cabs": cabs,
        "cibs": cibs,
        "bits_set": bits_set,
        "chunk_free_sum": chunk_free_sum,
        "queues": queues,
        "reaper": reaper,
        "reap_lists": reap_lists,
        "ephemeral": cp.mappings.iter().map(|m| json!({
            "type": crate::type_name(m.type_and_flags & TYPE_MASK), "oid": m.oid,
            "paddr": m.paddr, "size": m.size,
        })).collect::<Vec<_>>(),
    });
    if ranges {
        out["allocated_runs"] = json!(runs);
    }
    Ok(out)
}

/// Why the space manager of checkpoint `cp` cannot be used as it stands: a chunk-info
/// block it names that no longer verifies or carries a newer xid, because a later
/// transaction reused its block. Empty when it is intact.
pub fn stale(img: &Image, cp: &crate::Checkpoint) -> Result<Vec<String>> {
    let Some(m) = cp
        .mappings
        .iter()
        .find(|m| m.type_and_flags & TYPE_MASK == TYPE_SPACEMAN)
    else {
        return Ok(vec!["no space manager".into()]);
    };
    let sm = img.read(m.paddr, m.size as usize)?;
    let mut out = Vec::new();
    for (_, addr) in cib_addresses(img, &sm, 0)? {
        let b = img.block(addr)?;
        let xid = u64_at(&b, 16);
        if !checksum::verify(&b) || u32_at(&b, 24) & TYPE_MASK as u64 != 0x07 || xid > cp.xid {
            out.push(format!("chunk-info block {addr} now holds xid {xid}"));
        }
    }
    Ok(out)
}

/// The chunk-info block addresses of device `dev`, each with the address block it came
/// from (none when the space manager lists chunk-info blocks directly).
fn cib_addresses(img: &Image, sm: &[u8], dev: usize) -> Result<Vec<(Option<u64>, u64)>> {
    let o = DEV + dev * DEV_LEN;
    let (cibs, cabs) = (u32_at(sm, o + 16) as usize, u32_at(sm, o + 20) as usize);
    let at = u32_at(sm, o + 32) as usize;
    if cabs == 0 {
        return Ok((0..cibs).map(|i| (None, u64_at(sm, at + 8 * i))).collect());
    }
    let mut out = Vec::new();
    for i in 0..cabs {
        let cab = u64_at(sm, at + 8 * i);
        let b = img.block(cab)?;
        let n = u32_at(&b, 36) as usize;
        out.extend((0..n).map(|j| (Some(cab), u64_at(&b, 40 + 8 * j))));
    }
    Ok(out)
}

fn bit(bm: &[u8], i: u64) -> bool {
    bm.get((i / 8) as usize)
        .is_some_and(|b| b & (1 << (i % 8)) != 0)
}

fn count_bits(bm: &[u8], n: u64) -> u64 {
    (0..n).filter(|&i| bit(bm, i)).count() as u64
}

fn collect_runs(bm: &[u8], n: u64, base: u64, runs: &mut Vec<[u64; 2]>) {
    let mut i = 0;
    while i < n {
        if bit(bm, i) {
            let s = i;
            while i < n && bit(bm, i) {
                i += 1;
            }
            runs.push([base + s, i - s]);
        } else {
            i += 1;
        }
    }
}

struct Walk {
    nodes: Vec<Value>,
    /// (xid, first block, block count)
    entries: Vec<[u64; 3]>,
}

/// Walks a free-queue tree. Its root is ephemeral; a child is resolved through the
/// checkpoint map when it is listed there and taken as a block address otherwise.
fn walk_queue(img: &Image, mappings: &[Mapping], root: u64) -> Result<Walk> {
    let resolve = |oid: u64| {
        mappings
            .iter()
            .find(|m| m.oid == oid)
            .map_or(oid, |m| m.paddr)
    };
    let load = |addr: u64, sizes: Option<FixedSizes>| -> Result<Node> {
        let raw = img.block(addr)?;
        let mut buf = AlignedBuf::zeroed(raw.len());
        buf.copy_from_slice(&raw);
        Ok(Node::decode(addr, buf, sizes)?)
    };
    let root_node = load(resolve(root), None)?;
    let sizes = root_node.info().map(|i| FixedSizes {
        key: i.key_size.get() as usize,
        val: i.val_size.get() as usize,
    });
    let mut walk = Walk {
        nodes: Vec::new(),
        entries: Vec::new(),
    };
    let mut stack = vec![root_node];
    while let Some(node) = stack.pop() {
        // In a leaf, how many entries carry a value (the rest are one-block ghosts),
        // and the xids of its first and last keys.
        let valued = (0..node.len())
            .filter(|&i| node.is_leaf() && !node.value(i).unwrap_or_default().is_empty())
            .count();
        let xid_at = |i: usize| node.key(i).map(|k| u64_at(k, 0));
        walk.nodes.push(json!({
            "addr": node.addr(), "level": node.level(), "nkeys": node.len(),
            "valued": valued, "first_xid": xid_at(0),
            "last_xid": node.len().checked_sub(1).and_then(xid_at),
        }));
        if node.is_leaf() {
            for i in 0..node.len() {
                let k = node.key(i).unwrap_or_default();
                let v = node.value(i).unwrap_or_default();
                let len = if v.is_empty() { 1 } else { u64_at(v, 0) };
                walk.entries.push([u64_at(k, 0), u64_at(k, 8), len]);
            }
        } else {
            for i in (0..node.len()).rev() {
                let child = node.child(i).ok_or("child pointer")?;
                stack.push(load(resolve(child), sizes)?);
            }
        }
    }
    Ok(walk)
}
