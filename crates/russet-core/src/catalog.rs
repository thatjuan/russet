//! Catalog keys and records: the one key order of the file-system tree, and decoding of
//! inode and directory-entry records into the types `Volume` returns.

use std::cmp::Ordering;

use zerocopy::FromBytes;

use crate::data::StreamId;
use crate::names::NameRule;
use crate::ondisk::catalog::*;
use crate::{Result, corrupt};

/// An inode number as stored on disk. The root directory is 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InodeId(pub u64);

/// The major and minor numbers of a device number as APFS stores it, macOS's `dev_t`:
/// an 8-bit major above a 24-bit minor.
pub fn device_numbers(rdev: u32) -> (u32, u32) {
    (rdev >> 24, rdev & 0x00ff_ffff)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Fifo,
    Socket,
    CharDev,
    BlockDev,
}

impl FileKind {
    /// From a `DT_*` value, which is also `mode >> 12`.
    fn from_dt(dt: u16) -> Option<FileKind> {
        Some(match dt {
            DT_REG => FileKind::File,
            DT_DIR => FileKind::Dir,
            DT_LNK => FileKind::Symlink,
            DT_FIFO => FileKind::Fifo,
            DT_SOCK => FileKind::Socket,
            DT_CHR => FileKind::CharDev,
            DT_BLK => FileKind::BlockDev,
            _ => return None,
        })
    }
}

/// An inode's attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inode {
    pub id: InodeId,
    pub parent: InodeId,
    pub kind: FileKind,
    /// Type and permission bits, as in `st_mode`.
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    /// The link count; for a directory its entry count plus two, as macOS reports it.
    pub nlink: u32,
    /// From the data stream, 0 if there is none; for a compressed file, the
    /// uncompressed size.
    pub size: u64,
    /// From the data stream; for a compressed file, its compressed payload's size
    /// rounded up to blocks.
    pub allocated: u64,
    /// Nanoseconds since 1970, UTC.
    pub atime_ns: i64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub crtime_ns: i64,
    pub bsd_flags: u32,
    /// The device number of a character or block device, as APFS stores it: macOS's
    /// `dev_t`, see [`device_numbers`].
    pub rdev: Option<u32>,
    /// The document id macOS gave the inode (`INO_EXT_TYPE_DOCUMENT_ID`), which the
    /// volume's document-id index maps back to it (docs/format/document-ids.md).
    pub document_id: Option<u32>,
    /// The bytes of the data stream that are holes, on a sparse file.
    pub sparse_bytes: u64,
    /// Owner of the data stream's extents.
    pub private_id: u64,
    /// The inode's own name, as macOS 27 stores it on every inode; for a hard-linked file,
    /// the name of its primary link.
    pub name: Option<Vec<u8>>,
    /// The decmpfs compression type of a compressed file: one with the `UF_COMPRESSED`
    /// flag and a `com.apple.decmpfs` attribute. Set by `Volume::inode`.
    pub compression: Option<u32>,
}

impl Inode {
    /// The data stream holding the content; of size 0 when the inode has none, as on
    /// a compressed file.
    pub fn stream(&self) -> StreamId {
        StreamId {
            id: self.private_id,
            size: if self.is_compressed() { 0 } else { self.size },
        }
    }

    /// Whether the content is compressed, in `com.apple.decmpfs` or the resource fork.
    pub fn is_compressed(&self) -> bool {
        self.compression.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub id: InodeId,
    pub kind: FileKind,
}

/// Where `Volume::read_dir` resumes: just after the entry it was given with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DirCursor(pub u64);

/// The first eight bytes of every key: object identifier and record type.
pub fn key_header(oid: u64, kind: u8) -> [u8; 8] {
    ((u64::from(kind) << OBJ_TYPE_SHIFT) | (oid & OBJ_ID_MASK)).to_le_bytes()
}

/// Splits a key into identifier, type and the bytes after the header.
pub fn split_key(key: &[u8]) -> Option<(u64, u8, &[u8])> {
    let (head, tail) = key.split_first_chunk::<8>()?;
    let head = u64::from_le_bytes(*head);
    let kind = (head >> OBJ_TYPE_SHIFT) as u8; // 4 bits
    Some((head & OBJ_ID_MASK, kind, tail))
}

/// A key that is just a header, as for inode records.
pub(crate) fn plain_key(oid: u64, kind: u8) -> Vec<u8> {
    key_header(oid, kind).to_vec()
}

/// A hashed directory-entry key: `field` is the length-and-hash word; `name` includes
/// its NUL, or is empty to sort before every entry with that word.
pub(crate) fn hashed_drec_key(dir: u64, field: u32, name: &[u8]) -> Vec<u8> {
    let mut key = key_header(dir, TYPE_DIR_REC).to_vec();
    key.extend_from_slice(&field.to_le_bytes());
    key.extend_from_slice(name);
    key
}

/// A key whose tail is a 16-bit length and a NUL-terminated name: directory entries on
/// volumes without hashed keys, and extended attributes. `name` excludes the NUL.
pub(crate) fn named_key(oid: u64, kind: u8, name: &[u8]) -> Option<Vec<u8>> {
    let len = u16::try_from(name.len().checked_add(1)?).ok()?;
    let mut key = key_header(oid, kind).to_vec();
    key.extend_from_slice(&len.to_le_bytes());
    key.extend_from_slice(name);
    key.push(0);
    Some(key)
}

/// The name of an open, unlinked file's entry in the APFS private directory.
/// See docs/format/open-unlink.md.
pub fn unlinked_name(id: InodeId) -> String {
    format!("0x{:x}-dead", id.0)
}

/// The order of every key in a catalog: identifier, then type, then a tail that depends
/// on the type. Directory entries order by length-and-hash word, then name, on hashed
/// volumes, and by name otherwise; attributes and snapshot names by name; file extents
/// and sibling links by their 64-bit field. Short keys compare on what they have.
/// Orders the keys of a document-id index: document ids, little-endian `u32`s. A key
/// of another length sorts by its bytes after the well-formed ones.
pub fn compare_document_ids(a: &[u8], b: &[u8]) -> Ordering {
    let id = |k: &[u8]| k.try_into().ok().map(u32::from_le_bytes);
    match (id(a), id(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

pub fn compare_keys(rule: NameRule) -> impl Fn(&[u8], &[u8]) -> Ordering + Send + Sync {
    move |a, b| sort_fields(a, rule).cmp(&sort_fields(b, rule))
}

fn sort_fields(key: &[u8], rule: NameRule) -> (u64, u8, u64, &[u8]) {
    let Some((oid, kind, tail)) = split_key(key) else {
        return (0, 0, 0, key);
    };
    let word = |n: usize| -> (u64, &[u8]) {
        let (value, rest) = tail.split_at_checked(n).unwrap_or((tail, &[]));
        let mut buf = [0u8; 8];
        if let Some(dst) = buf.get_mut(..value.len()) {
            dst.copy_from_slice(value);
        }
        (u64::from_le_bytes(buf), rest)
    };
    let (number, name) = match kind {
        TYPE_DIR_REC if rule.hashed() => word(4),
        TYPE_DIR_REC | TYPE_XATTR | TYPE_SNAP_NAME => (0, word(2).1),
        TYPE_FILE_EXTENT | TYPE_SIBLING_LINK => (word(8).0, &[][..]),
        _ => (0, &[][..]),
    };
    (oid, kind, number, name)
}

/// A directory-entry key, decoded.
pub struct DrecKey<'a> {
    pub dir: u64,
    /// The length-and-hash word; on volumes without hashed keys, the length alone.
    pub field: u32,
    /// Without its NUL.
    pub name: &'a [u8],
}

impl<'a> DrecKey<'a> {
    /// `None` when the key belongs to another object or record type; `Corrupt` when it
    /// is a directory entry whose name does not match its length.
    pub fn parse(key: &'a [u8], rule: NameRule, at: u64) -> Result<Option<DrecKey<'a>>> {
        let Some((dir, TYPE_DIR_REC, tail)) = split_key(key) else {
            return Ok(None);
        };
        let bad = || corrupt("directory entry key", at);
        let (field, name, len) = if rule.hashed() {
            let (field, name) = tail.split_first_chunk::<4>().ok_or_else(bad)?;
            let field = u32::from_le_bytes(*field);
            (field, name, field & DREC_LEN_MASK)
        } else {
            let (len, name) = tail.split_first_chunk::<2>().ok_or_else(bad)?;
            let len = u16::from_le_bytes(*len);
            (u32::from(len), name, u32::from(len))
        };
        match name.split_last() {
            Some((0, name)) if name.len() as u64 == u64::from(len).saturating_sub(1) && len > 0 => {
                Ok(Some(DrecKey { dir, field, name }))
            }
            _ => Err(bad()),
        }
    }
}

/// Decodes a directory-entry value under the name from its key.
pub fn decode_drec(name: &[u8], val: &[u8], at: u64) -> Result<DirEntry> {
    let (drec, _) = DrecVal::ref_from_prefix(val).map_err(|_| corrupt("directory entry", at))?;
    let kind = FileKind::from_dt(drec.flags.get() & DREC_TYPE_MASK)
        .ok_or(corrupt("directory entry type", at))?;
    Ok(DirEntry {
        name: name.to_vec(),
        id: InodeId(drec.file_id.get()),
        kind,
    })
}

/// Decodes an inode record's value, with the extended fields it carries.
pub fn decode_inode(id: InodeId, val: &[u8], at: u64) -> Result<Inode> {
    let (ino, rest) = InodeVal::ref_from_prefix(val).map_err(|_| corrupt("inode record", at))?;
    let mode = ino.mode.get();
    let kind = FileKind::from_dt((mode & S_IFMT) >> 12).ok_or(corrupt("inode mode", at))?;
    let links = ino.nchildren_or_nlink.get();
    let mut inode = Inode {
        id,
        parent: InodeId(ino.parent_id.get()),
        kind,
        mode,
        uid: ino.owner.get(),
        gid: ino.group.get(),
        nlink: if kind == FileKind::Dir {
            links.saturating_add(2)
        } else {
            links
        },
        size: 0,
        allocated: 0,
        atime_ns: nanos(ino.access_time.get()),
        mtime_ns: nanos(ino.mod_time.get()),
        ctime_ns: nanos(ino.change_time.get()),
        crtime_ns: nanos(ino.create_time.get()),
        bsd_flags: ino.bsd_flags.get(),
        rdev: None,
        document_id: None,
        sparse_bytes: 0,
        private_id: ino.private_id.get(),
        name: None,
        compression: None,
    };
    for (kind, data) in xfields(rest, at)? {
        let bad = || corrupt("inode extended field", at);
        let u64_field = || {
            data.first_chunk::<8>()
                .map(|b| u64::from_le_bytes(*b))
                .ok_or_else(bad)
        };
        match kind {
            INO_EXT_TYPE_DSTREAM => {
                let (ds, _) = Dstream::ref_from_prefix(data).map_err(|_| bad())?;
                inode.size = ds.size.get();
                inode.allocated = ds.alloced_size.get();
            }
            INO_EXT_TYPE_RDEV => {
                let dev = data.first_chunk::<4>().ok_or_else(bad)?;
                inode.rdev = Some(u32::from_le_bytes(*dev));
            }
            INO_EXT_TYPE_DOCUMENT_ID => {
                let id = data.first_chunk::<4>().ok_or_else(bad)?;
                inode.document_id = Some(u32::from_le_bytes(*id));
            }
            INO_EXT_TYPE_SPARSE_BYTES => inode.sparse_bytes = u64_field()?,
            INO_EXT_TYPE_NAME => {
                let name = data
                    .split_last()
                    .filter(|(nul, _)| **nul == 0)
                    .ok_or_else(bad)?;
                inode.name = Some(name.1.to_vec());
            }
            _ => {}
        }
    }
    Ok(inode)
}

/// Timestamps are unsigned on disk; ones past 2262 saturate.
fn nanos(t: u64) -> i64 {
    i64::try_from(t).unwrap_or(i64::MAX)
}

/// The extended fields after a record's fixed part, as (type, data) pairs. An empty
/// `bytes` has none.
fn xfields(bytes: &[u8], at: u64) -> Result<Vec<(u8, &[u8])>> {
    let bad = || corrupt("extended fields", at);
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let (blob, rest) = XfBlob::ref_from_prefix(bytes).map_err(|_| bad())?;
    let count = usize::from(blob.num_exts.get());
    let (fields, mut data) =
        <[XField]>::ref_from_prefix_with_elems(rest, count).map_err(|_| bad())?;
    let mut out = Vec::with_capacity(count);
    for field in fields {
        let size = usize::from(field.x_size.get());
        let value = data.get(..size).ok_or_else(bad)?;
        out.push((field.x_type, value));
        // Each value is padded to a multiple of eight; the last one's padding may be cut.
        let padded = size.next_multiple_of(8);
        data = data.get(padded..).unwrap_or_default();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_order_by_id_then_type_then_tail() {
        let cmp = compare_keys(NameRule::CaseInsensitive);
        let inode = plain_key(20, TYPE_INODE);
        let xattr = named_key(20, TYPE_XATTR, b"a").unwrap();
        let drec_low = hashed_drec_key(20, 5 << DREC_HASH_SHIFT | 2, b"x\0");
        let drec_high = hashed_drec_key(20, 6 << DREC_HASH_SHIFT | 2, b"a\0");
        let next = plain_key(21, TYPE_INODE);
        let sorted = [&inode, &xattr, &drec_low, &drec_high, &next];
        for pair in sorted.windows(2) {
            assert_eq!(cmp(pair[0], pair[1]), Ordering::Less);
        }
        // A seek key with an empty name sorts before every entry with its word.
        let seek = hashed_drec_key(20, 6 << DREC_HASH_SHIFT | 2, b"");
        assert_eq!(cmp(&seek, &drec_high), Ordering::Less);
        assert_eq!(cmp(&drec_low, &seek), Ordering::Less);
        // Truncated keys compare without panicking.
        assert_eq!(cmp(&[1, 2], &inode), Ordering::Less);
    }

    #[test]
    fn unhashed_directory_entries_order_by_name() {
        let cmp = compare_keys(NameRule::Exact);
        let b = named_key(2, TYPE_DIR_REC, b"b").unwrap();
        let ab = named_key(2, TYPE_DIR_REC, b"ab").unwrap();
        assert_eq!(cmp(&ab, &b), Ordering::Less);
        let key = DrecKey::parse(&ab, NameRule::Exact, 0).unwrap().unwrap();
        assert_eq!((key.dir, key.name, key.field), (2, &b"ab"[..], 3));
    }

    #[test]
    fn directory_entry_keys_check_their_length() {
        let rule = NameRule::NormalizationInsensitive;
        let good = hashed_drec_key(2, 7 << DREC_HASH_SHIFT | 4, b"abc\0");
        let key = DrecKey::parse(&good, rule, 0).unwrap().unwrap();
        assert_eq!(key.name, b"abc");
        let long = hashed_drec_key(2, 7 << DREC_HASH_SHIFT | 9, b"abc\0");
        assert!(DrecKey::parse(&long, rule, 0).is_err());
        let no_nul = hashed_drec_key(2, 7 << DREC_HASH_SHIFT | 3, b"abc");
        assert!(DrecKey::parse(&no_nul, rule, 0).is_err());
        assert!(
            DrecKey::parse(&plain_key(2, TYPE_INODE), rule, 0)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn inode_reads_its_extended_fields() {
        let mut val = vec![0u8; 92];
        val[80..82].copy_from_slice(&0o100644u16.to_le_bytes());
        // Two fields: a 5-byte name padded to 8, then a data stream.
        val.extend([2, 0, 48, 0]);
        val.extend([INO_EXT_TYPE_NAME, 0, 5, 0, INO_EXT_TYPE_DSTREAM, 0, 40, 0]);
        val.extend(b"link\0\0\0\0");
        let mut ds = [0u8; 40];
        ds[..8].copy_from_slice(&4097u64.to_le_bytes());
        ds[8..16].copy_from_slice(&8192u64.to_le_bytes());
        val.extend(ds);
        let inode = decode_inode(InodeId(30), &val, 0).unwrap();
        assert_eq!(inode.kind, FileKind::File);
        assert_eq!((inode.size, inode.allocated), (4097, 8192));
        assert_eq!(inode.name.as_deref(), Some(&b"link"[..]));

        // A field that claims more bytes than the record has.
        val.truncate(val.len() - 8);
        assert!(decode_inode(InodeId(30), &val, 0).is_err());
    }
}
