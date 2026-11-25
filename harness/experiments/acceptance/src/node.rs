//! B-tree nodes as a list of entries, read from and written to a block
//! (`btree_node_phys_t`, from the reference's field tables). Keys and values are kept as
//! bytes; a ghost (an entry without a value) is `None`.

use crate::{Result, le16, le32, le64};

pub const ROOT: u16 = 0x1;
pub const LEAF: u16 = 0x2;
pub const FIXED: u16 = 0x4;
const KV_NONALIGNED: u32 = 0x40;
const HEADER: usize = 56;
const INFO: usize = 40;
const INVALID: u16 = 0xffff;
/// Apple's table-of-contents step (`BTREE_TOC_ENTRY_INCREMENT`).
const TOC_STEP: usize = 8;

/// The tree info at the end of a root node (`btree_info_t`).
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub flags: u32,
    pub node_size: u32,
    pub key_size: u32,
    pub val_size: u32,
    pub longest_key: u32,
    pub longest_val: u32,
    pub key_count: u64,
    pub node_count: u64,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub oid: u64,
    pub xid: u64,
    pub type_and_flags: u32,
    pub subtype: u32,
    pub flags: u16,
    pub level: u16,
    pub entries: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    pub info: Option<Info>,
    /// Key and value sizes of a fixed-size tree's leaves.
    pub fixed: Option<(usize, usize)>,
    /// Keys and values padded to eight bytes.
    pub aligned: bool,
    /// Bytes of table of contents.
    pub toc_len: usize,
}

impl Node {
    pub fn is_leaf(&self) -> bool {
        self.flags & LEAF != 0
    }

    pub fn is_root(&self) -> bool {
        self.flags & ROOT != 0
    }

    /// Reads a node; `tree` carries the fixed sizes and alignment of the tree's root for a
    /// node that has no info of its own.
    pub fn parse(b: &[u8], tree: Option<(Option<(usize, usize)>, bool)>) -> Result<Node> {
        if !russet_core::checksum::verify(b) {
            return Err("node checksum".into());
        }
        let flags = le16(b, 32);
        let level = le16(b, 34);
        let nkeys = le32(b, 36) as usize;
        let (ts_off, ts_len) = (le16(b, 40) as usize, le16(b, 42) as usize);
        let root = flags & ROOT != 0;
        let info = root.then(|| {
            let i = b.len() - INFO;
            Info {
                flags: le32(b, i),
                node_size: le32(b, i + 4),
                key_size: le32(b, i + 8),
                val_size: le32(b, i + 12),
                longest_key: le32(b, i + 16),
                longest_val: le32(b, i + 20),
                key_count: le64(b, i + 24),
                node_count: le64(b, i + 32),
            }
        });
        let (fixed, aligned) = match (info, tree) {
            (Some(i), _) => (
                (flags & FIXED != 0).then_some((i.key_size as usize, i.val_size as usize)),
                i.flags & KV_NONALIGNED == 0,
            ),
            (None, Some(t)) => t,
            (None, None) => return Err("a non-root node needs its tree's sizes".into()),
        };
        let toc = HEADER + ts_off;
        let key_start = toc + ts_len;
        let val_end = b.len() - if root { INFO } else { 0 };
        let leaf = flags & LEAF != 0;
        let mut entries = Vec::with_capacity(nkeys);
        for i in 0..nkeys {
            let (ko, kl, vo, vl) = match fixed {
                Some((k, v)) => {
                    let e = toc + 4 * i;
                    let v = if leaf { v } else { 8 };
                    (le16(b, e) as usize, k, le16(b, e + 2), v)
                }
                None => {
                    let e = toc + 8 * i;
                    (
                        le16(b, e) as usize,
                        le16(b, e + 2) as usize,
                        le16(b, e + 4),
                        le16(b, e + 6) as usize,
                    )
                }
            };
            let key = b
                .get(key_start + ko..key_start + ko + kl)
                .ok_or("key outside node")?
                .to_vec();
            let val = if vo == INVALID {
                None
            } else {
                let s = val_end
                    .checked_sub(vo as usize)
                    .ok_or("value outside node")?;
                Some(b.get(s..s + vl).ok_or("value outside node")?.to_vec())
            };
            entries.push((key, val));
        }
        Ok(Node {
            oid: le64(b, 8),
            xid: le64(b, 16),
            type_and_flags: le32(b, 24),
            subtype: le32(b, 28),
            flags,
            level,
            entries,
            info,
            fixed,
            aligned,
            toc_len: ts_len,
        })
    }

    fn pad(&self, n: usize) -> usize {
        if self.aligned { n.div_ceil(8) * 8 } else { n }
    }

    fn toc_entry(&self) -> usize {
        if self.fixed.is_some() { 4 } else { 8 }
    }

    /// The table of contents this node needs: its own while the entries fit, else grown
    /// in Apple's steps of eight entries.
    fn toc_needed(&self) -> usize {
        let need = self.entries.len() * self.toc_entry();
        if need <= self.toc_len {
            self.toc_len
        } else {
            self.entries.len().div_ceil(TOC_STEP) * TOC_STEP * self.toc_entry()
        }
    }

    /// The bytes the node takes when written.
    pub fn used(&self) -> usize {
        let kv: usize = self
            .entries
            .iter()
            .map(|(k, v)| self.pad(k.len()) + v.as_ref().map_or(0, |v| self.pad(v.len())))
            .sum();
        HEADER + self.toc_needed() + kv + if self.is_root() { INFO } else { 0 }
    }

    pub fn fits(&self, bs: usize) -> bool {
        self.used() <= bs
    }

    /// Writes the node into a block of `bs` bytes, with its checksum.
    pub fn write(&self, bs: usize) -> Result<Vec<u8>> {
        if !self.fits(bs) {
            return Err(format!("node of {} bytes does not fit", self.used()));
        }
        let mut b = vec![0u8; bs];
        let toc_len = self.toc_needed();
        let key_start = HEADER + toc_len;
        let val_end = bs - if self.is_root() { INFO } else { 0 };
        let (mut koff, mut voff) = (0usize, 0usize);
        for (i, (k, v)) in self.entries.iter().enumerate() {
            b[key_start + koff..key_start + koff + k.len()].copy_from_slice(k);
            let vo = match v {
                Some(v) => {
                    voff += self.pad(v.len());
                    b[val_end - voff..val_end - voff + v.len()].copy_from_slice(v);
                    voff as u16
                }
                None => INVALID,
            };
            match self.fixed {
                Some(_) => {
                    let e = HEADER + 4 * i;
                    put16(&mut b, e, koff as u16);
                    put16(&mut b, e + 2, vo);
                }
                None => {
                    let e = HEADER + 8 * i;
                    put16(&mut b, e, koff as u16);
                    put16(&mut b, e + 2, k.len() as u16);
                    put16(&mut b, e + 4, vo);
                    put16(&mut b, e + 6, v.as_ref().map_or(0, |v| v.len() as u16));
                }
            }
            koff += self.pad(k.len());
        }
        put64(&mut b, 8, self.oid);
        put64(&mut b, 16, self.xid);
        put32(&mut b, 24, self.type_and_flags);
        put32(&mut b, 28, self.subtype);
        put16(&mut b, 32, self.flags);
        put16(&mut b, 34, self.level);
        put32(&mut b, 36, self.entries.len() as u32);
        put16(&mut b, 40, 0);
        put16(&mut b, 42, toc_len as u16);
        put16(&mut b, 44, koff as u16);
        put16(&mut b, 46, (val_end - voff - key_start - koff) as u16);
        for at in [48, 52] {
            put16(&mut b, at, INVALID);
            put16(&mut b, at + 2, 0);
        }
        if let Some(i) = self.info {
            let o = bs - INFO;
            put32(&mut b, o, i.flags);
            put32(&mut b, o + 4, i.node_size);
            put32(&mut b, o + 8, i.key_size);
            put32(&mut b, o + 12, i.val_size);
            put32(&mut b, o + 16, i.longest_key);
            put32(&mut b, o + 20, i.longest_val);
            put64(&mut b, o + 24, i.key_count);
            put64(&mut b, o + 32, i.node_count);
        }
        seal(&mut b);
        Ok(b)
    }
}

/// Sets an object's checksum over the rest of it.
pub fn seal(b: &mut [u8]) {
    let sum = russet_core::checksum::fletcher64(&b[8..]);
    b[..8].copy_from_slice(&sum.to_le_bytes());
}

pub fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
pub fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
pub fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
