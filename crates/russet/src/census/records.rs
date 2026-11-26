//! Every record of one state of a volume, each named and split into fields: the
//! superblocks, the space manager, both object maps, the catalog, the document-id index
//! and the extent-reference tree.

use std::collections::BTreeMap;

use russet_core::btree::BTree;
use russet_core::cache::node_cache;
use russet_core::catalog::{compare_keys, key_header, split_key};
use russet_core::names::NameRule;
use russet_core::ondisk::catalog::{
    DrecVal, Dstream, FileExtentVal, INO_EXT_TYPE_DSTREAM, INO_EXT_TYPE_NAME, InodeVal,
    TYPE_DIR_REC, TYPE_FILE_EXTENT, TYPE_INODE, TYPE_SIBLING_LINK, TYPE_XATTR, XATTR_DATA_EMBEDDED,
    XATTR_DATA_STREAM, XField, XattrDstream, XattrVal, XfBlob,
};
use russet_core::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK};
use russet_core::{Container, Error, Result, Volume};
use sha2::{Digest, Sha256};
use std::fmt::Debug;

use zerocopy::{FromBytes, Immutable, KnownLayout};

use super::fields::{self, Fields, hex};

/// The parts of a state the census compares, in the order it reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    Container,
    SpaceManager,
    ContainerOmap,
    Volume,
    VolumeOmap,
    Catalog,
    DocumentIds,
    ExtentRefs,
}

impl Section {
    pub const ALL: [Section; 8] = [
        Section::Container,
        Section::SpaceManager,
        Section::ContainerOmap,
        Section::Volume,
        Section::VolumeOmap,
        Section::Catalog,
        Section::DocumentIds,
        Section::ExtentRefs,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Section::Container => "container",
            Section::SpaceManager => "space manager",
            Section::ContainerOmap => "container omap",
            Section::Volume => "volume",
            Section::VolumeOmap => "volume omap",
            Section::Catalog => "catalog",
            Section::DocumentIds => "document ids",
            Section::ExtentRefs => "extent refs",
        }
    }

    pub fn from_name(name: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// A record: a name that identifies it within its section, and its fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub label: String,
    pub fields: Fields,
}

/// The records of one section, by their key in on-disk order (or the label, for the
/// single objects).
pub type Records = BTreeMap<Vec<u8>, Record>;

// Record types the census names that the reader does not need (`j_obj_types`).
const TYPE_EXTENT: u8 = 2;
const TYPE_DSTREAM_ID: u8 = 6;
const TYPE_CRYPTO_STATE: u8 = 7;
const TYPE_DIR_STATS: u8 = 10;
const TYPE_SIBLING_MAP: u8 = 12;
/// The low 60 bits of a physical extent's `len_and_kind`: its length in blocks.
const PEXT_LEN_MASK: u64 = 0x0fff_ffff_ffff_ffff;

/// Collects every section of `volume` and its container.
pub fn collect(container: &Container, volume: &Volume) -> Result<BTreeMap<Section, Records>> {
    let single = |label: &str, fields: Fields| {
        let record = Record {
            label: label.to_owned(),
            fields,
        };
        Records::from([(label.as_bytes().to_vec(), record)])
    };
    let mut out = BTreeMap::new();
    out.insert(
        Section::Container,
        single("container superblock", fields::of(container.superblock())),
    );
    out.insert(
        Section::SpaceManager,
        single("space manager", fields::of(&container.space_manager()?)),
    );
    out.insert(Section::ContainerOmap, omap(container.omap())?);
    out.insert(
        Section::Volume,
        single("volume superblock", fields::of(volume.superblock())),
    );
    out.insert(Section::VolumeOmap, omap(volume.omap())?);
    out.insert(Section::Catalog, catalog(volume)?);
    out.insert(Section::DocumentIds, document_ids(volume)?);
    out.insert(Section::ExtentRefs, extent_refs(container, volume)?);
    Ok(out)
}

fn omap(omap: &russet_core::omap::Omap) -> Result<Records> {
    let mut records = Records::new();
    omap.records(|oid, xid, entry| {
        let mut key = oid.to_be_bytes().to_vec();
        key.extend_from_slice(&xid.to_be_bytes());
        let fields = Fields::from([
            ("flags".into(), entry.flags.to_string()),
            ("size".into(), entry.size.to_string()),
            ("paddr".into(), entry.paddr.to_string()),
        ]);
        let label = format!("oid {oid:#x} xid {xid}");
        records.insert(key, Record { label, fields });
        true
    })?;
    Ok(records)
}

fn catalog(volume: &Volume) -> Result<Records> {
    let rule = volume.name_rule();
    let mut records = Records::new();
    volume.catalog().scan(&key_header(0, 0), |key, val, _| {
        records.insert(sort_key(key), catalog_record(key, val, rule));
        Ok(true)
    })?;
    Ok(records)
}

/// Names a catalog record and decodes its value. What it cannot decode it shows as hex.
fn catalog_record(key: &[u8], val: &[u8], rule: NameRule) -> Record {
    let Some((oid, kind, tail)) = split_key(key) else {
        return raw(format!("key {}", hex(key)), val);
    };
    let mut fields = Fields::new();
    let label = match kind {
        TYPE_INODE => {
            let rest = prefix::<InodeVal>(val, &mut fields, "");
            xfields(rest, &mut fields);
            format!("inode {oid:#x}")
        }
        TYPE_DIR_REC => {
            let name = if rule.hashed() {
                let (word, name) = tail.split_at_checked(4).unwrap_or((tail, &[]));
                let word = le_u32(word).to_string();
                fields.insert("key.name_len_and_hash".into(), word);
                name
            } else {
                tail.get(2..).unwrap_or_default()
            };
            let rest = prefix::<DrecVal>(val, &mut fields, "");
            xfields(rest, &mut fields);
            format!("drec {oid:#x} {}", name_text(name))
        }
        TYPE_XATTR => {
            let name = tail.get(2..).unwrap_or_default();
            let rest = prefix::<XattrVal>(val, &mut fields, "");
            let flags = XattrVal::ref_from_prefix(val).map_or(0, |(h, _)| h.flags.get());
            if flags & XATTR_DATA_STREAM != 0 {
                prefix::<XattrDstream>(rest, &mut fields, "data");
            } else if flags & XATTR_DATA_EMBEDDED != 0 {
                fields.insert("data".into(), data(rest));
            }
            format!("xattr {oid:#x} {}", name_text(name))
        }
        TYPE_FILE_EXTENT => {
            prefix::<FileExtentVal>(val, &mut fields, "");
            format!("extent {oid:#x} @{}", le_u64(tail))
        }
        TYPE_SIBLING_LINK => {
            fields.insert("parent_id".into(), le_u64(val).to_string());
            let name = val.get(10..).unwrap_or_default();
            fields.insert("name".into(), name_text(name));
            format!("sibling link {oid:#x} {:#x}", le_u64(tail))
        }
        TYPE_DSTREAM_ID => {
            fields.insert("refcnt".into(), le_u32(val).to_string());
            format!("dstream {oid:#x}")
        }
        TYPE_SIBLING_MAP => {
            fields.insert("file_id".into(), le_u64(val).to_string());
            format!("sibling map {oid:#x}")
        }
        TYPE_CRYPTO_STATE | TYPE_DIR_STATS => {
            fields.insert("value".into(), hex(val));
            let what = if kind == TYPE_CRYPTO_STATE {
                "crypto state"
            } else {
                "dir stats"
            };
            format!("{what} {oid:#x}")
        }
        _ => {
            fields.insert("value".into(), hex(val));
            format!("type {kind} {oid:#x} {}", hex(tail))
        }
    };
    Record { label, fields }
}

fn raw(label: String, val: &[u8]) -> Record {
    Record {
        label,
        fields: Fields::from([("value".into(), hex(val))]),
    }
}

/// Adds the fields of the `T` at the start of `bytes` under `name`, and returns what
/// follows it. Too short a value is shown as hex.
fn prefix<'b, T>(bytes: &'b [u8], fields: &mut Fields, name: &str) -> &'b [u8]
where
    T: FromBytes + KnownLayout + Immutable + Debug + 'b,
{
    match T::ref_from_prefix(bytes) {
        Ok((value, rest)) => {
            if name.is_empty() {
                fields.extend(fields::of(value));
            } else {
                fields::add(fields, name, value);
            }
            rest
        }
        Err(_) => {
            fields.insert(format!("{name}raw"), hex(bytes));
            &[]
        }
    }
}

/// The extended fields after an inode or directory entry, as `xf.<type>`.
fn xfields(bytes: &[u8], fields: &mut Fields) {
    let Ok((blob, rest)) = XfBlob::ref_from_prefix(bytes) else {
        return;
    };
    let count = usize::from(blob.num_exts.get());
    let Ok((heads, mut data)) = <[XField]>::ref_from_prefix_with_elems(rest, count) else {
        fields.insert("xf.raw".into(), hex(rest));
        return;
    };
    for head in heads {
        let size = usize::from(head.x_size.get());
        let (value, after) = data.split_at_checked(size).unwrap_or((data, &[]));
        let name = format!("xf.{}", head.x_type);
        fields.insert(format!("{name}.flags"), head.x_flags.to_string());
        match head.x_type {
            INO_EXT_TYPE_NAME => {
                fields.insert(name, name_text(value));
            }
            INO_EXT_TYPE_DSTREAM => match Dstream::ref_from_prefix(value) {
                Ok((ds, _)) => fields::add(fields, &name, ds),
                Err(_) => {
                    fields.insert(name, hex(value));
                }
            },
            _ => {
                fields.insert(name, hex(value));
            }
        }
        // Each field's data is padded to eight bytes.
        let padded = size.next_multiple_of(8).min(size + after.len());
        data = data.get(padded..).unwrap_or_default();
    }
}

/// The extent-reference tree's physical extents, by first block.
/// The document-id index: each document id and the inode it names.
fn document_ids(volume: &Volume) -> Result<Records> {
    let mut records = Records::new();
    let Some(tree) = volume.document_ids()? else {
        return Ok(records);
    };
    tree.scan(&0u32.to_le_bytes(), |key, val, _| {
        let id = le_u32(key);
        let fields = Fields::from([("inode".into(), format!("{:#x}", le_u64(val)))]);
        let label = format!("document id {id}");
        records.insert(id.to_be_bytes().to_vec(), Record { label, fields });
        Ok(true)
    })?;
    Ok(records)
}

fn extent_refs(container: &Container, volume: &Volume) -> Result<Records> {
    let sb = volume.superblock();
    let mut records = Records::new();
    let root = sb.extentref_tree_oid.get();
    if root == 0 {
        return Ok(records);
    }
    if sb.extentref_tree_type.get() & OBJ_STORAGE_MASK != OBJ_PHYSICAL {
        return Err(Error::Corrupt {
            what: "extent-reference tree storage",
            block: root,
        });
    }
    let tree = BTree::open(
        container.blocks().clone(),
        node_cache(8 << 20),
        root,
        compare_keys(NameRule::Exact),
        Ok,
    )?;
    tree.scan(&key_header(0, 0), |key, val, _| {
        records.insert(sort_key(key), extent_ref_record(key, val));
        Ok(true)
    })?;
    Ok(records)
}

/// Names a record of the extent-reference tree and decodes a physical extent's value:
/// its length in blocks, kind, owner and reference count.
fn extent_ref_record(key: &[u8], val: &[u8]) -> Record {
    let Some((paddr, kind, _)) = split_key(key) else {
        return raw(format!("key {}", hex(key)), val);
    };
    if kind != TYPE_EXTENT {
        return raw(format!("type {kind} {paddr}"), val);
    }
    let len_and_kind = le_u64(val);
    let owner = le_u64(val.get(8..).unwrap_or_default());
    let refcnt = le_u32(val.get(16..).unwrap_or_default()) as i32;
    let fields = Fields::from([
        ("len".into(), (len_and_kind & PEXT_LEN_MASK).to_string()),
        ("kind".into(), (len_and_kind >> 60).to_string()),
        ("owning_obj_id".into(), owner.to_string()),
        ("refcnt".into(), refcnt.to_string()),
    ]);
    Record {
        label: format!("phys {paddr}"),
        fields,
    }
}

/// A key of the catalog or the extent-reference tree, rearranged so that byte order
/// is the order of identifier, type and the rest, as the trees order them.
fn sort_key(key: &[u8]) -> Vec<u8> {
    match split_key(key) {
        Some((oid, kind, tail)) => [&oid.to_be_bytes()[..], &[kind], tail].concat(),
        None => key.to_vec(),
    }
}

/// A NUL-terminated name as quoted text.
fn name_text(name: &[u8]) -> String {
    let name = name.strip_suffix(&[0]).unwrap_or(name);
    format!("{:?}", String::from_utf8_lossy(name))
}

/// Attribute data: the bytes in hex up to 64 of them, else its length and SHA-256.
fn data(bytes: &[u8]) -> String {
    if bytes.len() <= 64 {
        hex(bytes)
    } else {
        format!(
            "{} bytes, sha256 {}",
            bytes.len(),
            hex(&Sha256::digest(bytes))
        )
    }
}

fn le_u64(bytes: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    let n = bytes.len().min(8);
    b[..n].copy_from_slice(&bytes[..n]);
    u64::from_le_bytes(b)
}

fn le_u32(bytes: &[u8]) -> u32 {
    let mut b = [0u8; 4];
    let n = bytes.len().min(4);
    b[..n].copy_from_slice(&bytes[..n]);
    u32::from_le_bytes(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records as macOS 27 wrote them for a one-block file, from the census of `write-1`.
    #[test]
    fn physical_extents_and_stream_ids_decode() {
        let key = key_header(176, TYPE_EXTENT);
        let val = [
            0x01, 0, 0, 0, 0, 0, 0, 0x10, 0x16, 0, 0, 0, 0, 0, 0, 0, 0x01, 0, 0, 0,
        ];
        let record = extent_ref_record(&key, &val);
        assert_eq!(record.label, "phys 176");
        let field = |name: &str| record.fields[name].as_str();
        assert_eq!(
            [
                field("len"),
                field("kind"),
                field("owning_obj_id"),
                field("refcnt")
            ],
            ["1", "1", "22", "1"]
        );

        let record = catalog_record(
            &key_header(0x16, TYPE_DSTREAM_ID),
            &[1, 0, 0, 0],
            NameRule::Exact,
        );
        assert_eq!(record.label, "dstream 0x16");
        assert_eq!(record.fields["refcnt"], "1");
    }
}
