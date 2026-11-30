use russet_core::btree::{FixedSizes, MAX_DEPTH};
use russet_core::device::{ALIGN, AlignedBuf};
use russet_core::ondisk::btree::{NODE_FIXED_KV_SIZE, NODE_LEAF, NODE_ROOT, OFF_INVALID};
use russet_core::ondisk::object::{TYPE_BTREE, TYPE_BTREE_NODE, TYPE_MASK};
use russet_core::ondisk::{BtreeInfo, KvLoc, KvOff, Nloc, NodeHeader, ObjHeader};
use zerocopy::IntoBytes;

use super::Error;

const TOC_INCREMENT: usize = 8;
/// A fixed-size tree's table holds a multiple of this many entries.
const FIXED_TOC_STEP: usize = 4;
const CHILD_LEN: usize = size_of::<u64>();
const BTREE_ALLOW_GHOSTS: u32 = 0x04;
const BTREE_KV_NONALIGNED: u32 = 0x40;
// Integer keys and sequential insertion are hints. Physical and ephemeral trees
// differ in how the caller places nodes, not in how each node packs its entries.
const SUPPORTED_FLAGS: u32 = 0x1f | BTREE_KV_NONALIGNED;

/// A key and its serialized value. `None` represents a ghost in a tree that allows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

/// The layout shared by all nodes of a tree. The caller supplies the key-size limit
/// for the record types it writes. The root footer's longest key is a statistic.
#[derive(Clone, Copy)]
pub struct NodeBuilder {
    pub(super) size: usize,
    pub(super) fixed: Option<FixedSizes>,
    pub(super) flags: u32,
    max_key_len: usize,
    toc_floor: usize,
}

impl NodeBuilder {
    pub fn new(info: &BtreeInfo, max_key_len: usize) -> Result<Self, Error> {
        let size = info.node_size.get() as usize;
        let flags = info.flags.get();
        if !(ALIGN..=65536).contains(&size) || !size.is_power_of_two() {
            return Err(Error::Layout("node size"));
        }
        if flags & !SUPPORTED_FLAGS != 0 {
            return Err(Error::Layout("tree feature flags"));
        }
        let (key, val) = (info.key_size.get() as usize, info.val_size.get() as usize);
        let fixed = match (key, val) {
            (0, 0) if flags & BTREE_ALLOW_GHOSTS == 0 => None,
            (1.., 1..) if key <= max_key_len && key < size && val < size => {
                Some(FixedSizes { key, val })
            }
            _ => return Err(Error::Layout("fixed key and value sizes")),
        };
        Ok(Self {
            size,
            fixed,
            flags,
            max_key_len,
            toc_floor: 0,
        })
    }

    pub(super) fn retaining_toc(mut self, bytes: usize) -> Self {
        self.toc_floor = bytes;
        self
    }

    /// Packs records in their supplied order. `root` is the footer to append to a
    /// root node. The caller supplies the object identifier and xid and stamps the
    /// checksum after the final bytes and child identifiers are in place.
    pub fn build(
        &self,
        mut object: ObjHeader,
        level: u16,
        root: Option<&BtreeInfo>,
        records: &[Record],
    ) -> Result<AlignedBuf, Error> {
        let leaf = level == 0;
        let is_root = root.is_some();
        if level >= MAX_DEPTH || (records.is_empty() && !(is_root && leaf)) {
            return Err(Error::InvalidNode("level or empty non-root leaf/index"));
        }
        if let Some(footer) = root
            && (footer.node_size.get() as usize != self.size
                || footer.flags.get() != self.flags
                || (
                    footer.key_size.get() as usize,
                    footer.val_size.get() as usize,
                ) != self.fixed.map_or((0, 0), |s| (s.key, s.val)))
        {
            return Err(Error::Layout("root footer disagrees with the builder"));
        }
        let payload = records.iter().try_fold(0usize, |total, record| {
            let v = record.value.as_ref().map(Vec::len);
            self.check_record(record.key.len(), v, leaf)?;
            sum(total, self.payload(record.key.len(), v.unwrap_or(0))?)
        })?;
        let used = self.used(records.len(), payload, level, is_root)?;
        let free = self.size.checked_sub(used).ok_or(Error::NodeFull)?;
        let toc_len = self.toc_len(records.len(), level, is_root)?;
        let key_start = sum(size_of::<NodeHeader>(), toc_len)?;
        let val_end = self
            .size
            .checked_sub(if is_root { size_of::<BtreeInfo>() } else { 0 })
            .ok_or(Error::NodeFull)?;
        let mut bytes = AlignedBuf::zeroed(self.size);
        let mut key_offset = 0;
        let mut val_offset = 0;
        let mut toc = size_of::<NodeHeader>();
        for record in records {
            put(&mut bytes, sum(key_start, key_offset)?, &record.key)?;
            let value_at = if let Some(value) = &record.value {
                val_offset = sum(val_offset, self.padded(value.len())?)?;
                let start = val_end.checked_sub(val_offset).ok_or(Error::NodeFull)?;
                put(&mut bytes, start, value)?;
                let off = field(val_offset)?;
                if off == OFF_INVALID {
                    return Err(Error::NodeFull);
                }
                off
            } else {
                OFF_INVALID
            };
            let key_at = field(key_offset)?;
            if self.fixed.is_some() {
                let entry = KvOff {
                    k: key_at.into(),
                    v: value_at.into(),
                };
                put(&mut bytes, toc, entry.as_bytes())?;
            } else {
                let entry = KvLoc {
                    k: location(key_at, field(record.key.len())?),
                    v: location(value_at, field(record.value.as_ref().map_or(0, Vec::len))?),
                };
                put(&mut bytes, toc, entry.as_bytes())?;
            }
            key_offset = sum(key_offset, self.padded(record.key.len())?)?;
            toc = sum(toc, self.toc_entry_size())?;
        }
        object.checksum = 0.into();
        let kind = if is_root { TYPE_BTREE } else { TYPE_BTREE_NODE };
        object.type_and_flags = ((object.type_and_flags.get() & !TYPE_MASK) | kind).into();
        let flags = (if is_root { NODE_ROOT } else { 0 })
            | (if leaf { NODE_LEAF } else { 0 })
            | (if self.fixed.is_some() {
                NODE_FIXED_KV_SIZE
            } else {
                0
            });
        let header = NodeHeader {
            header: object,
            flags: flags.into(),
            level: level.into(),
            nkeys: u32::try_from(records.len())
                .map_err(|_| Error::NodeFull)?
                .into(),
            table_space: location(0, field(toc_len)?),
            free_space: location(field(key_offset)?, field(free)?),
            key_free_list: location(OFF_INVALID, 0),
            val_free_list: location(OFF_INVALID, 0),
        };
        put(&mut bytes, 0, header.as_bytes())?;
        if let Some(footer) = root {
            put(&mut bytes, val_end, footer.as_bytes())?;
        }
        Ok(bytes)
    }

    pub(super) fn ghosts(&self) -> bool {
        self.flags & BTREE_ALLOW_GHOSTS != 0
    }

    pub(super) fn check_record(
        &self,
        key: usize,
        val: Option<usize>,
        leaf: bool,
    ) -> Result<(), Error> {
        if key > self.max_key_len {
            return Err(Error::KeyTooLong {
                len: key,
                limit: self.max_key_len,
            });
        }
        if key == 0 || self.fixed.is_some_and(|s| key != s.key) {
            return Err(Error::InvalidNode("key length"));
        }
        match val {
            None if leaf && self.ghosts() => Ok(()),
            Some(CHILD_LEN) if !leaf => Ok(()),
            Some(v) if leaf && self.fixed.is_none_or(|s| v == s.val) => Ok(()),
            _ => Err(Error::InvalidNode("value length or ghost")),
        }
    }

    fn padded(&self, len: usize) -> Result<usize, Error> {
        if self.flags & BTREE_KV_NONALIGNED != 0 {
            Ok(len)
        } else {
            len.checked_next_multiple_of(8).ok_or(Error::NodeFull)
        }
    }

    pub(super) fn payload(&self, key: usize, val: usize) -> Result<usize, Error> {
        sum(self.padded(key)?, self.padded(val)?)
    }

    /// The table of contents macOS gives a new node of a fixed-size tree at `level`:
    /// room for as many entries as the node could hold, rounded up to four. An index
    /// entry's value is its child's 8-byte identifier. In `plain-ci`'s object maps a
    /// root leaf has 448 bytes (16-byte keys and values), and an index root 576;
    /// `fsck_apfs` rejects an index root that keeps its former leaf's 448. A
    /// document-id index root leaf (4-byte keys, 8-byte values) has 1008, room for 250
    /// rounded to 252 (docs/format/document-ids.md). `None` for a tree of variable-size
    /// records, whose table grows with its entries.
    pub(super) fn fixed_toc(&self, level: u16, root: bool) -> Option<usize> {
        let fixed = self.fixed?;
        let footer = if root { size_of::<BtreeInfo>() } else { 0 };
        let space = self
            .size
            .checked_sub(size_of::<NodeHeader>())?
            .checked_sub(footer)?;
        let val = if level == 0 {
            fixed.val
        } else {
            size_of::<u64>()
        };
        let entry = fixed
            .key
            .checked_add(val)?
            .checked_add(size_of::<KvOff>())?;
        space
            .checked_div(entry)?
            .checked_next_multiple_of(FIXED_TOC_STEP)?
            .checked_mul(size_of::<KvOff>())
    }

    fn toc_entry_size(&self) -> usize {
        if self.fixed.is_some() {
            size_of::<KvOff>()
        } else {
            size_of::<KvLoc>()
        }
    }

    fn toc_len(&self, count: usize, level: u16, root: bool) -> Result<usize, Error> {
        let needed = count
            .checked_mul(self.toc_entry_size())
            .ok_or(Error::NodeFull)?;
        let grown = || {
            count
                .checked_next_multiple_of(TOC_INCREMENT)
                .and_then(|n| n.checked_mul(self.toc_entry_size()))
                .ok_or(Error::NodeFull)
        };
        if let Some(fixed) = self.fixed_toc(level, root) {
            if needed <= fixed {
                return Ok(fixed);
            }
            // Ghosts take no value space, so a free-queue leaf can hold more
            // entries than its fixed table. macOS then grows the table in steps of
            // eight entries and `fsck_apfs` accepts it; other fixed trees cannot.
            return if self.ghosts() && level == 0 {
                grown()
            } else {
                Err(Error::NodeFull)
            };
        }
        if needed <= self.toc_floor {
            return Ok(self.toc_floor);
        }
        grown()
    }

    pub(super) fn used(
        &self,
        count: usize,
        payload: usize,
        level: u16,
        root: bool,
    ) -> Result<usize, Error> {
        let header = if root {
            sum(size_of::<NodeHeader>(), size_of::<BtreeInfo>())?
        } else {
            size_of::<NodeHeader>()
        };
        sum(sum(header, self.toc_len(count, level, root)?)?, payload)
    }
}

fn sum(a: usize, b: usize) -> Result<usize, Error> {
    a.checked_add(b).ok_or(Error::NodeFull)
}

fn field(n: usize) -> Result<u16, Error> {
    u16::try_from(n).map_err(|_| Error::NodeFull)
}

fn location(off: u16, len: u16) -> Nloc {
    Nloc {
        off: off.into(),
        len: len.into(),
    }
}

fn put(bytes: &mut [u8], start: usize, data: &[u8]) -> Result<(), Error> {
    let end = sum(start, data.len())?;
    bytes
        .get_mut(start..end)
        .ok_or(Error::NodeFull)?
        .copy_from_slice(data);
    Ok(())
}

#[cfg(test)]
mod tests {
    use russet_core::btree::Node;
    use russet_core::checksum;

    use super::*;

    fn info(flags: u32, key: u32, val: u32) -> BtreeInfo {
        BtreeInfo {
            flags: flags.into(),
            node_size: 4096.into(),
            key_size: key.into(),
            val_size: val.into(),
            longest_key: key.into(),
            longest_val: val.into(),
            key_count: 0.into(),
            node_count: 1.into(),
        }
    }

    fn object() -> ObjHeader {
        ObjHeader {
            checksum: 123.into(),
            oid: 7.into(),
            xid: 3.into(),
            type_and_flags: 0.into(),
            subtype: 9.into(),
        }
    }

    #[test]
    fn a_fixed_tree_sizes_new_tables_as_macos_does() {
        // A container or volume object map: 16-byte keys and values.
        let omap = NodeBuilder::new(&info(0, 16, 16), 16).unwrap();
        assert_eq!(omap.fixed_toc(0, true), Some(448));
        assert_eq!(omap.fixed_toc(0, false), Some(448));
        assert_eq!(omap.fixed_toc(1, true), Some(576));
        assert_eq!(omap.fixed_toc(1, false), Some(576));
        // A document-id index: 4-byte keys, 8-byte values.
        let doc_ids = NodeBuilder::new(&info(0, 4, 8), 4).unwrap();
        assert_eq!(doc_ids.fixed_toc(0, true), Some(1008));
        let catalog = NodeBuilder::new(&info(0, 0, 0), 268).unwrap();
        assert_eq!(catalog.fixed_toc(1, true), None);
    }

    #[test]
    fn a_key_is_checked_against_the_callers_limit() {
        let catalog = NodeBuilder::new(&info(0, 0, 0), 778).unwrap();
        assert!(catalog.check_record(778, Some(18), true).is_ok());
        assert!(matches!(
            catalog.check_record(779, Some(18), true),
            Err(Error::KeyTooLong {
                len: 779,
                limit: 778
            })
        ));
    }

    /// Decode the exact packed bytes with the production reader after placement stamps them.
    fn check_contents(
        mut bytes: AlignedBuf,
        sizes: Option<FixedSizes>,
        entries: &[Record],
    ) -> Node {
        let sum = checksum::fletcher64(&bytes[8..]);
        bytes[..8].copy_from_slice(&sum.to_le_bytes());
        let decoded = Node::decode(7, bytes, sizes).unwrap();
        assert_eq!(decoded.len(), entries.len());
        for (i, expected) in entries.iter().enumerate() {
            assert_eq!(decoded.key(i), Some(expected.key.as_slice()));
            assert_eq!(
                decoded.value(i),
                Some(expected.value.as_deref().unwrap_or_default())
            );
        }
        decoded
    }

    #[test]
    fn fixed_leaf_encodes_a_ghost_and_a_real_extent() {
        let footer = info(BTREE_ALLOW_GHOSTS, 16, 8);
        let builder = NodeBuilder::new(&footer, 16).unwrap();
        let entries = [
            Record {
                key: vec![1; 16],
                value: None,
            },
            Record {
                key: vec![2; 16],
                value: Some(3u64.to_le_bytes().to_vec()),
            },
        ];
        let bytes = builder.build(object(), 0, Some(&footer), &entries).unwrap();
        assert_eq!(bytes[..8], [0; 8]);
        let header = russet_core::ondisk::parse::<NodeHeader>(&bytes, "test node", 7).unwrap();
        assert_eq!(header.table_space.len.get(), 576);
        assert_eq!(
            (
                header.val_free_list.off.get(),
                header.val_free_list.len.get()
            ),
            (OFF_INVALID, 0)
        );
        assert_eq!(
            check_contents(bytes, builder.fixed, &entries).flags(),
            NODE_ROOT | NODE_LEAF | NODE_FIXED_KV_SIZE
        );
    }

    #[test]
    fn variable_records_use_the_tree_alignment_and_round_toc_slots_up() {
        let entries = (1..=9)
            .map(|i| Record {
                key: vec![i; 3],
                value: Some(vec![i; 5]),
            })
            .collect::<Vec<_>>();
        for flags in [0, BTREE_KV_NONALIGNED] {
            let footer = info(flags, 0, 0);
            let builder = NodeBuilder::new(&footer, 3).unwrap();
            let bytes = builder.build(object(), 0, None, &entries).unwrap();
            let header = russet_core::ondisk::parse::<NodeHeader>(&bytes, "test node", 7).unwrap();
            assert_eq!(header.table_space.len.get(), 16 * 8);
            assert_eq!(
                header.free_space.off.get(),
                9 * if flags == 0 { 8 } else { 3 }
            );
            assert!(!check_contents(bytes, None, &entries).is_root());
        }
    }

    #[test]
    fn a_fixed_index_stores_eight_byte_child_ids_not_leaf_values() {
        let footer = info(0, 16, 16);
        let builder = NodeBuilder::new(&footer, 16).unwrap();
        let entries = [Record {
            key: vec![1; 16],
            value: Some(17u64.to_le_bytes().to_vec()),
        }];
        for root in [None, Some(&footer)] {
            let index = check_contents(
                builder.build(object(), 1, root, &entries).unwrap(),
                builder.fixed,
                &entries,
            );
            assert_eq!(index.child(0), Some(17));
        }
    }
}
