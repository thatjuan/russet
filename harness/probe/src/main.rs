//! `probe` prints, as JSON, the container-level state of a raw APFS image whose container
//! starts at byte 0, for the write experiments in `harness/experiments/`:
//!
//!   probe checkpoints <image>             block 0, both checkpoint rings, every checkpoint in them
//!   probe diff <old> <new>                every block that differs, and what each copy holds there
//!   probe spaceman [--ranges] <image>     the newest checkpoint's space manager, chunks, bitmaps,
//!                                         free queues and reaper; --ranges lists allocated runs
//!   probe trees <image>                   the first volume's catalog, extent-reference tree and
//!                                         object map, node by node, and its object-map mappings
//!
//! It reads only the blocks it needs, so `checkpoints` and `spaceman` work on sparse images of
//! any size; `diff` reads both files whole. Field offsets follow the field tables of Apple's
//! *Apple File System Reference*; the space manager and reaper have no struct in russet-core
//! yet, so they are read here by offset.

mod spaceman;
mod trees;

use std::error::Error;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::process::ExitCode;

use russet_core::checksum;
use russet_core::ondisk::checkpoint::{CheckpointMap, CheckpointMapping, MAP_LAST};
use russet_core::ondisk::object::{TYPE_CHECKPOINT_MAP, TYPE_MASK, TYPE_NX_SUPERBLOCK};
use russet_core::ondisk::superblock::XP_NONCONTIGUOUS;
use russet_core::ondisk::{NxSuperblock, ObjHeader, parse};
use serde_json::{Value, json};
use zerocopy::FromBytes;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = match words.as_slice() {
        ["checkpoints", image] => Image::open(image).and_then(|img| checkpoints(&img)),
        ["diff", old, new] => diff(old, new),
        ["spaceman", image] => Image::open(image).and_then(|img| spaceman::report(&img, false)),
        ["spaceman", "--ranges", image] => {
            Image::open(image).and_then(|img| spaceman::report(&img, true))
        }
        ["trees", image] => trees::report(image),
        _ => Err(
            "usage: probe checkpoints <image> | diff <old> <new> | spaceman [--ranges] <image> | trees <image>"
                .into(),
        ),
    };
    match out {
        Ok(value) => {
            println!("{value:#}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("probe: {e}");
            ExitCode::FAILURE
        }
    }
}

/// A raw image, read block by block.
pub struct Image {
    file: File,
    pub bs: u64,
    pub len: u64,
}

impl Image {
    fn open(path: &str) -> Result<Image> {
        let file = File::open(path).map_err(|e| format!("{path}: {e}"))?;
        let len = file.metadata()?.len();
        let mut img = Image {
            file,
            bs: 4096,
            len,
        };
        let block0 = img.read(0, 4096)?;
        let sb = NxSuperblock::ref_from_prefix(&block0)
            .map_err(|_| "block 0 too short")?
            .0;
        if &sb.magic.get().to_le_bytes() != b"NXSB" {
            return Err(format!("{path}: no NXSB at block 0").into());
        }
        img.bs = u64::from(sb.block_size.get());
        Ok(img)
    }

    /// `len` bytes from the start of `block`; past the end of the file reads as zeros.
    pub fn read(&self, block: u64, len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; len];
        let mut done = 0;
        let start = block * self.bs;
        while done < len {
            let n = self.file.read_at(&mut buf[done..], start + done as u64)?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(buf)
    }

    pub fn block(&self, block: u64) -> Result<Vec<u8>> {
        self.read(block, self.bs as usize)
    }
}

pub fn u16_at(b: &[u8], off: usize) -> u64 {
    b.get(off..off + 2)
        .map_or(0, |s| u64::from(u16::from_le_bytes([s[0], s[1]])))
}
pub fn u32_at(b: &[u8], off: usize) -> u64 {
    b.get(off..off + 4).map_or(0, |s| {
        u64::from(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    })
}
pub fn u64_at(b: &[u8], off: usize) -> u64 {
    b.get(off..off + 8).map_or(0, |s| {
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    })
}

/// The name of an object type (Apple's `OBJECT_TYPE_*`, without the prefix).
pub fn type_name(kind: u32) -> &'static str {
    match kind {
        0x01 => "nx_superblock",
        0x02 => "btree",
        0x03 => "btree_node",
        0x05 => "spaceman",
        0x06 => "spaceman_cab",
        0x07 => "spaceman_cib",
        0x08 => "spaceman_bitmap",
        0x09 => "spaceman_free_queue",
        0x0a => "extent_list_tree",
        0x0b => "omap",
        0x0c => "checkpoint_map",
        0x0d => "fs",
        0x0e => "fstree",
        0x0f => "blockreftree",
        0x10 => "snapmetatree",
        0x11 => "nx_reaper",
        0x12 => "nx_reap_list",
        0x13 => "omap_snapshot",
        0x14 => "efi_jumpstart",
        0x18 => "er_state",
        0x19 => "gbitmap",
        0x1a => "gbitmap_tree",
        0x1b => "gbitmap_block",
        _ => "other",
    }
}

/// What a block holds: zeros, an object with a valid checksum, or anything else ("raw":
/// bitmaps, file data, encrypted nodes, torn objects).
pub fn describe(bytes: &[u8]) -> Value {
    if bytes.iter().all(|&b| b == 0) {
        return json!({"kind": "zero"});
    }
    if !checksum::verify(bytes) {
        return json!({"kind": "raw"});
    }
    let Ok((h, _)) = ObjHeader::ref_from_prefix(bytes) else {
        return json!({"kind": "raw"});
    };
    let tf = h.type_and_flags.get();
    let mut v = json!({
        "kind": "object",
        "type": type_name(tf & TYPE_MASK),
        "type_and_flags": format!("{tf:#010x}"),
        "subtype": type_name(h.subtype.get()),
        "oid": h.oid.get(),
        "xid": h.xid.get(),
    });
    if tf & TYPE_MASK == TYPE_NX_SUPERBLOCK
        && let Ok(sb) = parse::<NxSuperblock>(bytes, "superblock", 0)
    {
        v["superblock"] = superblock_fields(sb);
    }
    v
}

fn superblock_fields(sb: &NxSuperblock) -> Value {
    json!({
        "xid": sb.header.xid.get(),
        "next_xid": sb.next_xid.get(),
        "desc_index": sb.xp_desc_index.get(),
        "desc_len": sb.xp_desc_len.get(),
        "desc_next": sb.xp_desc_next.get(),
        "data_index": sb.xp_data_index.get(),
        "data_len": sb.xp_data_len.get(),
        "data_next": sb.xp_data_next.get(),
        "omap_oid": sb.omap_oid.get(),
        "next_oid": sb.next_oid.get(),
        "counters_0": sb.counters[0].get(),
        "counters_1": sb.counters[1].get(),
    })
}

/// The checkpoint areas, from a superblock. Non-contiguous areas are refused.
pub struct Areas {
    pub desc_base: u64,
    pub desc_blocks: u64,
    pub data_base: u64,
    pub data_blocks: u64,
}

impl Areas {
    fn of(sb: &NxSuperblock) -> Result<Areas> {
        let (d, x) = (sb.xp_desc_blocks.get(), sb.xp_data_blocks.get());
        if d & XP_NONCONTIGUOUS != 0 || x & XP_NONCONTIGUOUS != 0 {
            return Err("non-contiguous checkpoint area".into());
        }
        Ok(Areas {
            desc_base: sb.xp_desc_base.get(),
            desc_blocks: u64::from(d),
            data_base: sb.xp_data_base.get(),
            data_blocks: u64::from(x),
        })
    }

    pub fn name(&self, block: u64) -> String {
        if block == 0 {
            "block0".into()
        } else if (self.desc_base..self.desc_base + self.desc_blocks).contains(&block) {
            format!("desc[{}]", block - self.desc_base)
        } else if (self.data_base..self.data_base + self.data_blocks).contains(&block) {
            format!("data[{}]", block - self.data_base)
        } else {
            "main".into()
        }
    }
}

/// One ephemeral object named by a checkpoint map.
#[derive(Clone)]
pub struct Mapping {
    pub type_and_flags: u32,
    pub size: u32,
    pub oid: u64,
    pub paddr: u64,
}

/// A checkpoint found in the descriptor ring: its superblock, its maps, and whether every
/// block it names is present with its xid.
pub struct Checkpoint {
    pub slot: u64,
    pub xid: u64,
    pub sb: Vec<u8>,
    pub mappings: Vec<Mapping>,
    pub problems: Vec<String>,
    pub map_blocks: Vec<u64>,
    /// Each map block's `cpm_count` and `cpm_flags`, in the order of `map_blocks`.
    pub map_heads: Vec<(u32, u32)>,
}

impl Checkpoint {
    pub fn complete(&self) -> bool {
        self.problems.is_empty()
    }
}

fn block0_superblock(img: &Image) -> Result<Vec<u8>> {
    img.block(0)
}

/// Every superblock in the descriptor ring with a valid checksum, checked as a checkpoint.
pub fn ring_checkpoints(img: &Image, areas: &Areas) -> Result<Vec<Checkpoint>> {
    let mut out = Vec::new();
    for slot in 0..areas.desc_blocks {
        let bytes = img.block(areas.desc_base + slot)?;
        if !checksum::verify(&bytes) {
            continue;
        }
        let Ok(sb) = parse::<NxSuperblock>(&bytes, "superblock", slot) else {
            continue;
        };
        if sb.header.kind() != TYPE_NX_SUPERBLOCK {
            continue;
        }
        let xid = sb.header.xid.get();
        let (index, len) = (
            u64::from(sb.xp_desc_index.get()),
            u64::from(sb.xp_desc_len.get()),
        );
        let mut problems = Vec::new();
        let mut mappings = Vec::new();
        let mut map_blocks = Vec::new();
        let mut map_heads = Vec::new();
        let mut saw_last = false;
        let mut saw_self = false;
        for i in 0..len {
            let s = (index + i) % areas.desc_blocks.max(1);
            if s == slot {
                saw_self = true;
                continue;
            }
            let b = img.block(areas.desc_base + s)?;
            let ok = checksum::verify(&b);
            let Ok((h, _)) = ObjHeader::ref_from_prefix(&b) else {
                problems.push(format!("desc[{s}] unreadable"));
                continue;
            };
            if !ok || h.kind() != TYPE_CHECKPOINT_MAP || h.xid.get() != xid {
                problems.push(format!(
                    "desc[{s}] is not a map of xid {xid} (checksum {ok}, type {:#x}, xid {})",
                    h.type_and_flags.get(),
                    h.xid.get()
                ));
                continue;
            }
            map_blocks.push(s);
            let (map, rest) = CheckpointMap::ref_from_prefix(&b).map_err(|_| "short map")?;
            if map.flags.get() & MAP_LAST != 0 {
                saw_last = true;
            }
            map_heads.push((map.count.get(), map.flags.get()));
            let count = map.count.get() as usize;
            let entries = <[CheckpointMapping]>::ref_from_prefix_with_elems(rest, count)
                .map_err(|_| format!("desc[{s}] map count {count} too large"))?
                .0;
            mappings.extend(entries.iter().map(|m| Mapping {
                type_and_flags: m.type_and_flags.get(),
                size: m.size.get(),
                oid: m.oid.get(),
                paddr: m.paddr.get(),
            }));
        }
        if !saw_self {
            problems.push("superblock outside its own descriptor range".into());
        }
        if !saw_last {
            problems.push("no map block with CHECKPOINT_MAP_LAST".into());
        }
        for m in &mappings {
            let obj = img.read(m.paddr, m.size as usize)?;
            let ok = checksum::verify(&obj);
            let h = ObjHeader::ref_from_prefix(&obj)
                .map_err(|_| "short object")?
                .0;
            if !ok
                || h.oid.get() != m.oid
                || h.xid.get() != xid
                || h.type_and_flags.get() & TYPE_MASK != m.type_and_flags & TYPE_MASK
            {
                problems.push(format!(
                    "ephemeral oid {} at {} is not of xid {xid} (checksum {ok}, oid {}, xid {})",
                    m.oid,
                    m.paddr,
                    h.oid.get(),
                    h.xid.get()
                ));
            }
        }
        out.push(Checkpoint {
            slot,
            xid,
            sb: bytes,
            mappings,
            problems,
            map_blocks,
            map_heads,
        });
    }
    out.sort_by_key(|c| c.xid);
    Ok(out)
}

/// The newest complete checkpoint, as a mount would choose it.
pub fn newest(img: &Image) -> Result<(Areas, Checkpoint)> {
    let b0 = block0_superblock(img)?;
    let areas = Areas::of(parse::<NxSuperblock>(&b0, "superblock", 0)?)?;
    let newest = ring_checkpoints(img, &areas)?
        .into_iter()
        .filter(Checkpoint::complete)
        .max_by_key(|c| c.xid)
        .ok_or("no complete checkpoint in the descriptor ring")?;
    Ok((areas, newest))
}

/// Names the 8-byte words of a superblock at which two copies differ.
fn superblock_differences(a: &[u8], b: &[u8]) -> Vec<String> {
    let counters = std::mem::offset_of!(NxSuperblock, counters);
    let mut out = Vec::new();
    for off in (0..a.len().min(b.len())).step_by(8) {
        if a.get(off..off + 8) != b.get(off..off + 8) {
            let name = match off {
                0 => "o_cksum".to_string(),
                o if (counters..counters + 32 * 8).contains(&o) => {
                    format!("nx_counters[{}]", (o - counters) / 8)
                }
                o => format!("offset {o}"),
            };
            out.push(name);
        }
    }
    out
}

fn checkpoints(img: &Image) -> Result<Value> {
    let b0 = block0_superblock(img)?;
    let sb0 = parse::<NxSuperblock>(&b0, "superblock", 0)?;
    let areas = Areas::of(sb0)?;
    let ring = ring_checkpoints(img, &areas)?;

    let desc: Vec<Value> = (0..areas.desc_blocks)
        .map(|s| {
            let b = img.block(areas.desc_base + s)?;
            let mut v = describe(&b);
            v["slot"] = json!(s);
            Ok(v)
        })
        .collect::<Result<_>>()?;
    let data: Vec<Value> = (0..areas.data_blocks)
        .map(|s| {
            let b = img.block(areas.data_base + s)?;
            let mut v = describe(&b);
            v["slot"] = json!(s);
            Ok(v)
        })
        .collect::<Result<_>>()?;

    let newest = ring.iter().filter(|c| c.complete()).max_by_key(|c| c.xid);
    let block0 = json!({
        "checksum_ok": checksum::verify(&b0),
        "fields": superblock_fields(sb0),
        "differs_from_newest": newest.map(|c| superblock_differences(&b0, &c.sb)),
    });
    let cps: Vec<Value> = ring
        .iter()
        .map(|c| {
            let sb = parse::<NxSuperblock>(&c.sb, "superblock", c.slot)?;
            Ok(json!({
                "slot": c.slot,
                "xid": c.xid,
                "complete": c.complete(),
                "stale_space_manager": spaceman::stale(img, c)?,
                "problems": c.problems,
                "fields": superblock_fields(sb),
                "map_blocks": c.map_blocks,
                "map_heads": c.map_heads.iter().map(|(count, flags)| json!({
                    "count": count, "flags": flags,
                })).collect::<Vec<_>>(),
                "mappings": c.mappings.iter().map(|m| json!({
                    "type": type_name(m.type_and_flags & TYPE_MASK),
                    "oid": m.oid,
                    "paddr": m.paddr,
                    "data_slot": m.paddr.wrapping_sub(areas.data_base),
                    "size": m.size,
                })).collect::<Vec<_>>(),
            }))
        })
        .collect::<Result<_>>()?;
    Ok(json!({
        "block_size": img.bs,
        "block_count": sb0.block_count.get(),
        "desc_base": areas.desc_base,
        "desc_blocks": areas.desc_blocks,
        "data_base": areas.data_base,
        "data_blocks": areas.data_blocks,
        "block0": block0,
        "newest_complete_xid": newest.map(|c| c.xid),
        "checkpoints": cps,
        "desc_ring": desc,
        "data_ring": data,
    }))
}

fn diff(old: &str, new: &str) -> Result<Value> {
    let a = Image::open(old)?;
    let b = Image::open(new)?;
    let b0 = b.block(0)?;
    let areas = Areas::of(parse::<NxSuperblock>(&b0, "superblock", 0)?)?;
    let blocks = a.len.max(b.len) / b.bs;
    let mut changed = Vec::new();
    const RUN: u64 = 256;
    let mut start = 0;
    while start < blocks {
        let n = RUN.min(blocks - start);
        let x = a.read(start, (n * a.bs) as usize)?;
        let y = b.read(start, (n * b.bs) as usize)?;
        for (i, (p, q)) in x
            .chunks(b.bs as usize)
            .zip(y.chunks(b.bs as usize))
            .enumerate()
        {
            if p != q {
                let block = start + i as u64;
                changed.push(json!({
                    "block": block,
                    "area": areas.name(block),
                    "old": describe(p),
                    "new": describe(q),
                }));
            }
        }
        start += n;
    }
    Ok(json!({"changed": changed}))
}
