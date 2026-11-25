//! One transaction on a raw image held in memory: the state of its newest checkpoint,
//! the trees it changes, the allocation it makes, and the blocks of the commit in the
//! order the design writes them. Assumes what `plain-ci` has: one volume, one chunk, one
//! chunk-info block, a one-block internal-pool bitmap, contiguous checkpoint areas.

use std::cell::RefCell;

use russet_core::catalog::compare_keys;
use russet_core::names::NameRule;
use russet_core::ondisk::object::TYPE_MASK;
use russet_core::ondisk::snapshot::{SFQ_MAIN, SpacemanHead};
use russet_core::ondisk::spaceman::{
    ChunkInfo, ChunkInfoBlock, SFQ_IP, SPACEMAN_TAIL_OFFSET, SpacemanTail,
};
use russet_core::ondisk::volume::INCOMPAT_CASE_INSENSITIVE;
use russet_core::ondisk::{ApfsSuperblock, NxSuperblock, OmapPhys};
use zerocopy::FromBytes;

use crate::node::{Node, put16, put64, seal};
use crate::tree::{Storage, Tree, child};
use crate::{Result, le16, le32, le64};

const TYPE_NX_SUPERBLOCK: u32 = 0x01;
const TYPE_CHECKPOINT_MAP: u32 = 0x0c;
const EPHEMERAL_NODE: u32 = 0x8000_0003;
const FQ_SUBTYPE: u32 = 0x09;
const MAP_LAST: u32 = 1;

pub struct Img {
    pub b: Vec<u8>,
    pub bs: usize,
}

impl Img {
    pub fn block(&self, n: u64) -> &[u8] {
        let s = n as usize * self.bs;
        &self.b[s..s + self.bs]
    }
    pub fn set(&mut self, n: u64, data: &[u8]) {
        let s = n as usize * self.bs;
        self.b[s..s + self.bs].copy_from_slice(data);
    }
}

#[derive(Clone, Debug)]
pub struct Mapping {
    pub type_and_flags: u32,
    pub subtype: u32,
    pub oid: u64,
    pub paddr: u64,
}

/// The newest checkpoint: its superblock and the ephemeral objects its map names.
pub struct Checkpoint {
    pub sb: Vec<u8>,
    pub maps: Vec<Mapping>,
}

pub fn newest(img: &Img) -> Result<Checkpoint> {
    let b0 = NxSuperblock::read_from_prefix(img.block(0))
        .map_err(|_| "block 0")?
        .0;
    let (base, n) = (b0.xp_desc_base.get(), u64::from(b0.xp_desc_blocks.get()));
    let mut best: Option<(u64, u64)> = None;
    for s in 0..n {
        let b = img.block(base + s);
        if russet_core::checksum::verify(b) && le32(b, 24) & TYPE_MASK == TYPE_NX_SUPERBLOCK {
            let xid = le64(b, 16);
            if best.is_none_or(|(x, _)| xid > x) {
                best = Some((xid, s));
            }
        }
    }
    let (_, slot) = best.ok_or("no superblock in the descriptor ring")?;
    let sb = img.block(base + slot).to_vec();
    let nx = NxSuperblock::read_from_prefix(&sb)
        .map_err(|_| "superblock")?
        .0;
    let map = img.block(base + u64::from(nx.xp_desc_index.get()) % n);
    if le32(map, 24) & TYPE_MASK != TYPE_CHECKPOINT_MAP || le32(map, 32) & MAP_LAST == 0 {
        return Err("checkpoint map is not one block".into());
    }
    let maps = (0..le32(map, 36) as usize)
        .map(|i| {
            let o = 40 + 40 * i;
            Mapping {
                type_and_flags: le32(map, o),
                subtype: le32(map, o + 4),
                oid: le64(map, o + 24),
                paddr: le64(map, o + 32),
            }
        })
        .collect();
    Ok(Checkpoint { sb, maps })
}

/// Free-queue entries: (xid, first block, length).
type Entry = (u64, u64, u64);

/// The main allocation of a transaction: blocks taken from the committed bitmap and
/// blocks freed onto the main queue, with the volume's share of each.
struct Alloc {
    bitmap: Vec<u8>,
    blocks: u64,
    cursor: u64,
    taken: Vec<u64>,
    freed: Vec<u64>,
    vol_delta: i64,
}

impl Alloc {
    fn bit(&self, b: u64) -> bool {
        self.bitmap[(b / 8) as usize] & (1 << (b % 8)) != 0
    }
    fn take(&mut self) -> u64 {
        while self.cursor < self.blocks && self.bit(self.cursor) {
            self.cursor += 1;
        }
        let b = self.cursor;
        assert!(b < self.blocks, "container full");
        self.bitmap[(b / 8) as usize] |= 1 << (b % 8);
        self.taken.push(b);
        b
    }
}

/// What a commit writes, in order: everything before the first flush, the superblock,
/// then block 0 when it is rewritten.
pub struct Commit {
    pub xid: u64,
    pub before_flush: Vec<(u64, Vec<u8>)>,
    pub superblock: (u64, Vec<u8>),
    pub block0: Option<Vec<u8>>,
    /// The fixed-area blocks the commit writes, which the guard must let through.
    pub fixed_writes: Vec<u64>,
    /// The committed allocation, for the guard.
    pub committed_bitmap: Vec<u8>,
}

pub struct Options {
    pub block0: bool,
    pub stamp: bool,
}

/// A transaction under construction.
pub struct Tx {
    pub xid: u64,
    pub bs: usize,
    pub cp: Checkpoint,
    pub next_oid: u64,
    pub rule: NameRule,
    pub catalog: Tree,
    pub vsb: Vec<u8>,
    pub now: u64,
    vol_oid: u64,
    vsb_addr: u64,
    vol_omap_addr: u64,
    vol_omap: Tree,
    nx_omap_addr: u64,
    nx_omap: Tree,
    sm: Vec<u8>,
    sm_oid: u64,
}

fn omap_cmp() -> crate::tree::Cmp {
    Box::new(|a: &[u8], b: &[u8]| (le64(a, 0), le64(a, 8)).cmp(&(le64(b, 0), le64(b, 8))))
}

fn omap_tree(img: &Img, phys: u64) -> Result<Tree> {
    let p = OmapPhys::read_from_prefix(img.block(phys))
        .map_err(|_| "omap")?
        .0;
    let fetch = |id: u64| Ok((id, img.block(id).to_vec()));
    Tree::load(
        Storage::Physical,
        p.tree_oid.get(),
        img.bs,
        omap_cmp(),
        &fetch,
    )
}

/// The block an object map gives `oid` at or before `xid`.
fn lookup(t: &Tree, oid: u64, xid: u64) -> Option<u64> {
    let mut k = oid.to_le_bytes().to_vec();
    k.extend_from_slice(&xid.to_le_bytes());
    let (key, val) = t.get_le(&k)?;
    if le64(&key, 0) == oid {
        Some(le64(val.as_deref()?, 8))
    } else {
        None
    }
}

/// Points `oid` at `paddr` under `xid`, replacing its mapping of an older xid.
fn remap(
    t: &mut Tree,
    oid: u64,
    xid: u64,
    paddr: u64,
    size: u32,
    next: &mut dyn FnMut() -> u64,
) -> Result<()> {
    let mut val = vec![0u8; 16];
    val[4..8].copy_from_slice(&size.to_le_bytes());
    val[8..].copy_from_slice(&paddr.to_le_bytes());
    let mut key = oid.to_le_bytes().to_vec();
    key.extend_from_slice(&xid.to_le_bytes());
    match t.get_le(&key) {
        Some((old, _)) if le64(&old, 0) == oid => t.replace(&old, Some(key), Some(val)),
        _ => t.insert(key, Some(val), next),
    }
}

impl Tx {
    pub fn open(img: &Img) -> Result<Tx> {
        let cp = newest(img)?;
        let nx = NxSuperblock::read_from_prefix(&cp.sb)
            .map_err(|_| "superblock")?
            .0;
        let xid = nx.header.xid.get() + 1;
        let nx_omap_addr = nx.omap_oid.get();
        let nx_omap = omap_tree(img, nx_omap_addr)?;
        let vol_oid = nx.fs_oid[0].get();
        let vsb_addr = lookup(&nx_omap, vol_oid, xid).ok_or("volume superblock not mapped")?;
        let vsb = img.block(vsb_addr).to_vec();
        let v = ApfsSuperblock::read_from_prefix(&vsb)
            .map_err(|_| "volume superblock")?
            .0;
        let vol_omap_addr = v.omap_oid.get();
        let vol_omap = omap_tree(img, vol_omap_addr)?;
        let incompat = v.incompatible_features.get();
        let rule = if incompat & INCOMPAT_CASE_INSENSITIVE != 0 {
            NameRule::CaseInsensitive
        } else if incompat & 0x08 != 0 {
            NameRule::NormalizationInsensitive
        } else {
            NameRule::Exact
        };
        let fetch = |oid: u64| {
            let at = lookup(&vol_omap, oid, xid).ok_or("catalog node not mapped")?;
            Ok((at, img.block(at).to_vec()))
        };
        let catalog = Tree::load(
            Storage::Virtual,
            v.root_tree_oid.get(),
            img.bs,
            Box::new(compare_keys(rule)),
            &fetch,
        )?;
        let sm_oid = nx.spaceman_oid.get();
        let sm_map = cp
            .maps
            .iter()
            .find(|m| m.oid == sm_oid)
            .ok_or("no space manager")?;
        let sm = img.block(sm_map.paddr).to_vec();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        Ok(Tx {
            xid,
            bs: img.bs,
            next_oid: nx.next_oid.get(),
            cp,
            rule,
            catalog,
            vsb,
            now,
            vol_oid,
            vsb_addr,
            vol_omap_addr,
            vol_omap,
            nx_omap_addr,
            nx_omap,
            sm,
            sm_oid,
        })
    }

    pub fn volume(&mut self) -> &mut ApfsSuperblock {
        ApfsSuperblock::mut_from_prefix(&mut self.vsb)
            .expect("volume superblock")
            .0
    }

    /// Writes the transaction's blocks into a commit.
    pub fn finish(mut self, img: &Img, opt: &Options) -> Result<Commit> {
        let bs = self.bs;
        let xid = self.xid;
        let head = SpacemanHead::read_from_prefix(&self.sm)
            .map_err(|_| "space manager")?
            .0;
        let dev = head.devices[0];
        if dev.chunk_count.get() != 1
            || dev.cib_count.get() != 1
            || dev.cab_count.get() != 0
            || head.ip_bm_size_in_blocks.get() != 1
        {
            return Err("only a container of one chunk is handled".into());
        }
        let tail = SpacemanTail::read_from_prefix(&self.sm[SPACEMAN_TAIL_OFFSET..])
            .map_err(|_| "tail")?
            .0;
        let cib_addr_at = dev.addr_offset.get() as usize;
        let cib_addr = le64(&self.sm, cib_addr_at);
        let cib = img.block(cib_addr).to_vec();
        let ci = ChunkInfo::read_from_prefix(&cib[size_of::<ChunkInfoBlock>()..])
            .map_err(|_| "chunk info")?
            .0;
        let old_bitmap = ci.bitmap_addr.get();
        let blocks = dev.block_count.get();
        let a = RefCell::new(Alloc {
            bitmap: img.block(old_bitmap).to_vec(),
            blocks,
            cursor: 0,
            taken: Vec::new(),
            freed: Vec::new(),
            vol_delta: 0,
        });
        let committed_bitmap = a.borrow().bitmap.clone();
        let mut writes: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut next_oid = self.next_oid;

        // The catalog: new copies of changed nodes, remapped in the volume's object map.
        let mut maps = Vec::new();
        {
            let (w, _) = self.catalog.commit(
                xid,
                &mut || {
                    let mut a = a.borrow_mut();
                    a.vol_delta += 1;
                    a.take()
                },
                &mut |old| {
                    let mut a = a.borrow_mut();
                    a.vol_delta -= 1;
                    a.freed.push(old);
                },
                &mut |oid, at| maps.push((oid, at)),
            )?;
            writes.extend(w);
        }
        for (oid, at) in maps {
            remap(&mut self.vol_omap, oid, xid, at, bs as u32, &mut || {
                u64::MAX
            })?;
        }
        // Catalog nodes taken out of the tree lose their mapping; their blocks were freed.
        for oid in self.catalog.deleted.clone() {
            let mut key = oid.to_le_bytes().to_vec();
            key.extend_from_slice(&u64::MAX.to_le_bytes());
            match self.vol_omap.get_le(&key) {
                Some((k, _)) if le64(&k, 0) == oid => {
                    self.vol_omap.remove(&k)?;
                }
                _ => return Err("a removed catalog node has no mapping".into()),
            }
        }
        // The volume's object map, its path copied, and its omap_phys.
        let (w, vroot) = self.vol_omap.commit(
            xid,
            &mut || {
                let mut a = a.borrow_mut();
                a.vol_delta += 1;
                a.take()
            },
            &mut |old| {
                let mut a = a.borrow_mut();
                a.vol_delta -= 1;
                a.freed.push(old);
            },
            &mut |_, _| {},
        )?;
        writes.extend(w);
        let vomap_at = {
            let mut a = a.borrow_mut();
            a.freed.push(self.vol_omap_addr);
            a.take()
        };
        let mut vomap = img.block(self.vol_omap_addr).to_vec();
        {
            let p = OmapPhys::mut_from_prefix(&mut vomap).map_err(|_| "omap")?.0;
            p.tree_oid = vroot.into();
            p.header.oid = vomap_at.into();
            p.header.xid = xid.into();
        }
        seal(&mut vomap);
        writes.push((vomap_at, vomap));

        // The volume superblock, a virtual object of the container's map.
        let vsb_at = {
            let mut a = a.borrow_mut();
            a.freed.push(self.vsb_addr);
            a.take()
        };
        {
            let v = ApfsSuperblock::mut_from_prefix(&mut self.vsb)
                .map_err(|_| "volume superblock")?
                .0;
            v.omap_oid = vomap_at.into();
            v.alloc_count = ((v.alloc_count.get() as i64 + a.borrow().vol_delta) as u64).into();
            v.last_mod_time = self.now.into();
            v.header.xid = xid.into();
            if opt.stamp {
                let mut by = v.modified_by;
                by.copy_within(0..7, 1);
                let mut id = [0u8; 32];
                let name = format!("russet ({})", env!("CARGO_PKG_VERSION"));
                id[..name.len()].copy_from_slice(name.as_bytes());
                by[0].id = id;
                by[0].timestamp = self.now.into();
                by[0].last_xid = xid.into();
                v.modified_by = by;
            }
        }
        // Two copies of the superblock's xid past the documented fields (container-layer note, section 8).
        for at in [1056, 1120] {
            put64(&mut self.vsb, at, xid);
        }
        seal(&mut self.vsb);
        writes.push((vsb_at, self.vsb.clone()));
        remap(
            &mut self.nx_omap,
            self.vol_oid,
            xid,
            vsb_at,
            bs as u32,
            &mut || u64::MAX,
        )?;
        let (w, nroot) = self.nx_omap.commit(
            xid,
            &mut || a.borrow_mut().take(),
            &mut |old| a.borrow_mut().freed.push(old),
            &mut |_, _| {},
        )?;
        writes.extend(w);
        let nomap_at = {
            let mut a = a.borrow_mut();
            a.freed.push(self.nx_omap_addr);
            a.take()
        };
        let a = a.into_inner();
        let mut nomap = img.block(self.nx_omap_addr).to_vec();
        {
            let p = OmapPhys::mut_from_prefix(&mut nomap).map_err(|_| "omap")?.0;
            p.tree_oid = nroot.into();
            p.header.oid = nomap_at.into();
            p.header.xid = xid.into();
        }
        seal(&mut nomap);
        writes.push((nomap_at, nomap));

        // The internal pool: a new chunk bitmap and chunk-info block, in pool blocks freed
        // at least two transactions ago.
        let ip_base = head.ip_base.get();
        let ip_count = head.ip_block_count.get();
        let ip_bm_base = head.ip_bm_base.get();
        let slot_at = tail.ip_bitmap_offset.get() as usize;
        let old_slot = le16(&self.sm, slot_at) as u64;
        let mut pool_bm = img.block(ip_bm_base + old_slot).to_vec();
        let pool_bit = |bm: &[u8], b: u64| bm[(b / 8) as usize] & (1 << (b % 8)) != 0;
        let mut ip_entries = self.queue_entries(img, SFQ_IP)?;
        let mut free_pool: Vec<u64> = (0..ip_count).filter(|&i| !pool_bit(&pool_bm, i)).collect();
        while free_pool.len() < 2 {
            let (qx, start, len) = *ip_entries.first().ok_or("internal pool exhausted")?;
            if qx + 2 > xid {
                return Err("no pool entry is two transactions old".into());
            }
            ip_entries.remove(0);
            for b in start..start + len {
                let i = b - ip_base;
                pool_bm[(i / 8) as usize] &= !(1 << (i % 8));
                free_pool.push(i);
            }
            free_pool.sort_unstable();
        }
        let (new_cib, new_bm) = (ip_base + free_pool[0], ip_base + free_pool[1]);
        for i in [free_pool[0], free_pool[1]] {
            pool_bm[(i / 8) as usize] |= 1 << (i % 8);
        }
        push_run(&mut ip_entries, xid, cib_addr);
        push_run(&mut ip_entries, xid, old_bitmap);
        let mut cib = cib;
        {
            let c = ChunkInfo::mut_from_prefix(&mut cib[size_of::<ChunkInfoBlock>()..])
                .map_err(|_| "chunk info")?
                .0;
            c.xid = xid.into();
            c.bitmap_addr = new_bm.into();
            c.free_count = (c.free_count.get() - a.taken.len() as u32).into();
        }
        put64(&mut cib, 8, new_cib);
        put64(&mut cib, 16, xid);
        seal(&mut cib);
        let pool_writes = vec![(new_cib, cib), (new_bm, a.bitmap.clone())];

        // The pool's bitmap ring: the head slot takes the new bitmap, the old slot goes to the tail.
        let next_at = tail.ip_bm_free_next_offset.get() as usize;
        let new_slot = u64::from(tail.ip_bm_free_head.get());
        let link = |sm: &[u8], s: u64| le16(sm, next_at + 2 * s as usize);
        let new_head = link(&self.sm, new_slot);
        put16(&mut self.sm, next_at + 2 * new_slot as usize, 0xffff);
        put16(
            &mut self.sm,
            next_at + 2 * tail.ip_bm_free_tail.get() as usize,
            old_slot as u16,
        );
        put16(&mut self.sm, next_at + 2 * old_slot as usize, 0xffff);
        put16(&mut self.sm, SPACEMAN_TAIL_OFFSET, new_head);
        put16(&mut self.sm, SPACEMAN_TAIL_OFFSET + 2, old_slot as u16);
        put16(&mut self.sm, slot_at, new_slot as u16);
        put64(&mut self.sm, tail.ip_bm_xid_offset.get() as usize, xid);
        put64(&mut self.sm, cib_addr_at, new_cib);

        // The free queues.
        let mut main_entries = self.queue_entries(img, SFQ_MAIN)?;
        let mut freed = a.freed.clone();
        freed.sort_unstable();
        for b in freed {
            push_run(&mut main_entries, xid, b);
        }
        main_entries.sort_unstable();
        ip_entries.sort_unstable();
        {
            let h = SpacemanHead::mut_from_prefix(&mut self.sm)
                .map_err(|_| "space manager")?
                .0;
            h.devices[0].free_count = (h.devices[0].free_count.get() - a.taken.len() as u64).into();
            for (q, e) in [(SFQ_IP, &ip_entries), (SFQ_MAIN, &main_entries)] {
                h.free_queues[q].count = e.iter().map(|x| x.2).sum::<u64>().into();
                h.free_queues[q].oldest_xid = e.first().map_or(0, |x| x.0).into();
            }
            h.header.xid = xid.into();
        }

        // The ephemeral objects: every one of the checkpoint, rewritten with the new xid.
        let mut eph: Vec<(Mapping, Vec<u8>)> = Vec::new();
        for m in self.cp.maps.clone() {
            if m.oid == self.sm_oid {
                continue;
            }
            let is_queue_root = (0..2).any(|q| {
                let fq = SpacemanHead::read_from_prefix(&self.sm)
                    .map(|(h, _)| h.free_queues[q].tree_oid.get())
                    .unwrap_or(0);
                fq == m.oid
            });
            let is_queue_node = m.subtype == FQ_SUBTYPE && m.type_and_flags & TYPE_MASK == 0x03;
            if is_queue_root || is_queue_node {
                continue;
            }
            let mut b = img.block(m.paddr).to_vec();
            put64(&mut b, 16, xid);
            seal(&mut b);
            eph.push((m, b));
        }
        for (q, entries) in [(SFQ_IP, &ip_entries), (SFQ_MAIN, &main_entries)] {
            for (m, b) in self.queue_nodes(img, q, entries, &mut next_oid)? {
                eph.push((m, b));
            }
        }
        let mut sm = self.sm.clone();
        seal(&mut sm);
        let sm_map = self
            .cp
            .maps
            .iter()
            .find(|m| m.oid == self.sm_oid)
            .cloned()
            .ok_or("space manager")?;
        eph.insert(0, (sm_map, sm));

        let nx = NxSuperblock::read_from_prefix(&self.cp.sb)
            .map_err(|_| "superblock")?
            .0;
        let (desc_base, desc_n) = (nx.xp_desc_base.get(), u64::from(nx.xp_desc_blocks.get()));
        let (data_base, data_n) = (nx.xp_data_base.get(), u64::from(nx.xp_data_blocks.get()));
        let data_start = u64::from(nx.xp_data_next.get());
        let desc_start = u64::from(nx.xp_desc_next.get());
        let committed_data: Vec<u64> = (0..u64::from(nx.xp_data_len.get()))
            .map(|i| (u64::from(nx.xp_data_index.get()) + i) % data_n)
            .collect();
        let committed_desc: Vec<u64> = (0..u64::from(nx.xp_desc_len.get()))
            .map(|i| (u64::from(nx.xp_desc_index.get()) + i) % desc_n)
            .collect();
        let mut eph_writes = Vec::new();
        let mut map = vec![0u8; bs];
        put32(&mut map, 32, MAP_LAST);
        put32(&mut map, 36, eph.len() as u32);
        for (i, (m, mut b)) in eph.into_iter().enumerate() {
            let slot = (data_start + i as u64) % data_n;
            if committed_data.contains(&slot) {
                return Err("the data ring would reach the committed checkpoint".into());
            }
            let at = data_base + slot;
            let o = 40 + 40 * i;
            put32(&mut map, o, m.type_and_flags);
            put32(&mut map, o + 4, m.subtype);
            put32(&mut map, o + 8, bs as u32);
            put64(&mut map, o + 24, m.oid);
            put64(&mut map, o + 32, at);
            seal(&mut b);
            eph_writes.push((at, b));
        }
        let data_len = eph_writes.len() as u64;
        let map_slot = desc_start % desc_n;
        let sb_slot = (desc_start + 1) % desc_n;
        if committed_desc.contains(&map_slot) || committed_desc.contains(&sb_slot) {
            return Err("the descriptor ring would reach the committed checkpoint".into());
        }
        let map_at = desc_base + map_slot;
        put64(&mut map, 8, map_at);
        put64(&mut map, 16, xid);
        put32(&mut map, 24, 0x4000_0000 | TYPE_CHECKPOINT_MAP);
        seal(&mut map);

        let mut sb = self.cp.sb.clone();
        let objects = (writes.len() + pool_writes.len() + eph_writes.len() + 2) as u64;
        {
            let s = NxSuperblock::mut_from_prefix(&mut sb)
                .map_err(|_| "superblock")?
                .0;
            s.header.xid = xid.into();
            s.next_xid = (xid + 1).into();
            s.next_oid = next_oid.into();
            s.omap_oid = nomap_at.into();
            s.xp_desc_index = (map_slot as u32).into();
            s.xp_desc_len = 2.into();
            s.xp_desc_next = (((desc_start + 2) % desc_n) as u32).into();
            s.xp_data_index = ((data_start % data_n) as u32).into();
            s.xp_data_len = (data_len as u32).into();
            s.xp_data_next = (((data_start + data_len) % data_n) as u32).into();
            s.counters[0] = (s.counters[0].get() + objects).into();
        }
        seal(&mut sb);

        let mut before = pool_writes;
        before.extend(writes);
        before.extend(eph_writes);
        before.push((map_at, map));
        before.push((ip_bm_base + new_slot, pool_bm));
        let mut fixed_writes: Vec<u64> = vec![
            new_cib,
            new_bm,
            ip_bm_base + new_slot,
            map_at,
            desc_base + sb_slot,
        ];
        fixed_writes.extend((0..data_len).map(|i| data_base + (data_start + i) % data_n));
        Ok(Commit {
            xid,
            before_flush: before,
            superblock: (desc_base + sb_slot, sb.clone()),
            block0: opt.block0.then_some(sb),
            fixed_writes,
            committed_bitmap,
        })
    }

    /// The entries of free queue `q` of the newest checkpoint.
    fn queue_entries(&self, img: &Img, q: usize) -> Result<Vec<Entry>> {
        let h = SpacemanHead::read_from_prefix(&self.sm)
            .map_err(|_| "space manager")?
            .0;
        let root = h.free_queues[q].tree_oid.get();
        if root == 0 {
            return Ok(Vec::new());
        }
        let maps = self.cp.maps.clone();
        let fetch = move |oid: u64| {
            let m = maps
                .iter()
                .find(|m| m.oid == oid)
                .ok_or("queue node not in the checkpoint")?;
            Ok((m.paddr, img.block(m.paddr).to_vec()))
        };
        let t = Tree::load(Storage::Virtual, root, img.bs, omap_cmp(), &fetch)?;
        Ok(t.entries()
            .into_iter()
            .map(|(k, v)| (le64(&k, 0), le64(&k, 8), v.map_or(1, |v| le64(&v, 0))))
            .collect())
    }

    /// Free queue `q` written as ephemeral nodes holding `entries`: one root leaf while
    /// they fit, else an index root over leaves. Reuses the queue's node identifiers.
    fn queue_nodes(
        &self,
        img: &Img,
        q: usize,
        entries: &[Entry],
        next_oid: &mut u64,
    ) -> Result<Vec<(Mapping, Vec<u8>)>> {
        let h = SpacemanHead::read_from_prefix(&self.sm)
            .map_err(|_| "space manager")?
            .0;
        let root_oid = h.free_queues[q].tree_oid.get();
        let root_map = self
            .cp
            .maps
            .iter()
            .find(|m| m.oid == root_oid)
            .cloned()
            .ok_or("queue root")?;
        let template = Node::parse(img.block(root_map.paddr), None)?;
        let mut old_children: Vec<u64> = if template.is_leaf() {
            Vec::new()
        } else {
            template.entries.iter().map(|(_, v)| child(v)).collect()
        };
        old_children.reverse();
        let kv = |&(x, b, n): &Entry| {
            let mut k = x.to_le_bytes().to_vec();
            k.extend_from_slice(&b.to_le_bytes());
            (k, (n != 1).then(|| n.to_le_bytes().to_vec()))
        };
        let items: Vec<_> = entries.iter().map(kv).collect();
        let mut root = template.clone();
        root.xid = self.xid;
        root.entries = items.clone();
        root.flags = crate::node::ROOT | crate::node::LEAF | crate::node::FIXED;
        root.level = 0;
        if let Some(i) = root.info.as_mut() {
            i.key_count = items.len() as u64;
            i.node_count = 1;
        }
        if root.fits(self.bs) {
            return Ok(vec![(root_map, root.write(self.bs)?)]);
        }
        // Leaves of at most what one non-root leaf holds, under an index root.
        let mut leaves: Vec<Node> = Vec::new();
        let mut cur = Node {
            oid: 0,
            xid: self.xid,
            type_and_flags: EPHEMERAL_NODE,
            subtype: FQ_SUBTYPE,
            flags: crate::node::LEAF | crate::node::FIXED,
            level: 0,
            entries: Vec::new(),
            info: None,
            fixed: template.fixed,
            aligned: template.aligned,
            toc_len: template.toc_len,
        };
        for it in items {
            cur.entries.push(it);
            if !cur.fits(self.bs) {
                let last = cur.entries.pop().expect("entry");
                let next = Node {
                    entries: vec![last],
                    ..cur.clone()
                };
                let full = std::mem::replace(&mut cur, next);
                leaves.push(full);
            }
        }
        leaves.push(cur);
        let mut out = Vec::new();
        let mut index = Vec::new();
        for mut l in leaves {
            l.oid = old_children.pop().unwrap_or_else(|| {
                *next_oid += 1;
                *next_oid - 1
            });
            index.push((l.entries[0].0.clone(), Some(l.oid.to_le_bytes().to_vec())));
            out.push((
                Mapping {
                    type_and_flags: EPHEMERAL_NODE,
                    subtype: FQ_SUBTYPE,
                    oid: l.oid,
                    paddr: 0,
                },
                l.write(self.bs)?,
            ));
        }
        root.entries = index;
        root.flags = crate::node::ROOT | crate::node::FIXED;
        root.level = 1;
        if let Some(i) = root.info.as_mut() {
            i.key_count = entries.len() as u64;
            i.node_count = out.len() as u64 + 1;
        }
        if out.len() + 1 > usize::from(h.free_queues[q].tree_node_limit.get()) {
            return Err(format!(
                "queue {q} needs {} nodes, above its limit",
                out.len() + 1
            ));
        }
        out.insert(0, (root_map, root.write(self.bs)?));
        Ok(out)
    }
}

/// Adds block `b` freed in `xid` to `e`, extending the last entry when it is the run just
/// before `b` of the same xid.
fn push_run(e: &mut Vec<Entry>, xid: u64, b: u64) {
    if let Some(last) = e.iter_mut().find(|x| x.0 == xid && x.1 + x.2 == b) {
        last.2 += 1;
    } else {
        e.push((xid, b, 1));
    }
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    crate::node::put32(b, at, v)
}
