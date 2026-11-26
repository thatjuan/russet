//! One volume: its superblock, object map, extent-reference and snapshot-metadata trees,
//! and catalog. The blocks it references go to the refs for the reconciliation; the
//! catalog's records are checked against each other (invariants 6, 7 and 9), and the
//! blocks charged to the volume against its allocation count (invariant 3).

pub(super) mod delta;

use std::collections::{BTreeMap, BTreeSet};

use zerocopy::FromBytes;

use crate::Container;
use crate::catalog::{
    DrecKey, InodeId, compare_document_ids, compare_keys, split_key, unlinked_name,
};
use crate::container::read_volume_superblock;
use crate::crypto::VolumeKey;
use crate::crypto::unlock::volume_keybag_location;
use crate::names::{NameRule, hash};
use crate::ondisk::catalog::{
    DREC_EXT_TYPE_SIBLING_ID, DREC_TYPE_MASK, DT_DIR, DT_REG, DrecVal, Dstream,
    FILE_EXTENT_CRYPTO_FLAG, FILE_EXTENT_LEN_MASK, FileExtentVal, INO_EXT_TYPE_DOCUMENT_ID,
    INO_EXT_TYPE_DSTREAM, INO_EXT_TYPE_NAME, INODE_NO_RSRC_FORK, InodeVal, PRIV_DIR_INO_NUM,
    RESOURCE_FORK_EA_NAME, ROOT_DIR_INO_NUM, S_IFMT, TYPE_DIR_REC, TYPE_DIR_STATS, TYPE_DSTREAM_ID,
    TYPE_FILE_EXTENT, TYPE_INODE, TYPE_SIBLING_LINK, TYPE_SIBLING_MAP, TYPE_SNAP_NAME, TYPE_XATTR,
    XATTR_DATA_EMBEDDED, XATTR_DATA_STREAM, XField, XattrDstream, XattrVal, XfBlob,
};
use crate::ondisk::object::{OBJ_STORAGE_MASK, TYPE_DOC_ID_TREE};
use crate::ondisk::omap::VAL_ENCRYPTED;
use crate::ondisk::volume::{
    FS_UNENCRYPTED, INCOMPAT_CASE_INSENSITIVE, INCOMPAT_NORMALIZATION_INSENSITIVE,
};

use super::trees::{Storage, Tree};
use super::{Findings, Invariant, OmapRecord, Owner, Ref, live_mappings, omap_object, omap_tree};

// Record types the reader does not need (`j_obj_types`), and tree subtypes.
const TYPE_EXTENT: u8 = 2;
const TYPE_CRYPTO_STATE: u8 = 7;
const TYPE_FILE_INFO: u8 = 13;
const SUBTYPE_FSTREE: u32 = 0x0e;
const SUBTYPE_BLOCKREFTREE: u32 = 0x0f;
const SUBTYPE_SNAPMETATREE: u32 = 0x10;
/// A root's parent.
const ROOT_PARENT: u64 = 1;
/// Attribute flags: stream, embedded, owned by the file system, and 0x10, which macOS
/// sets on an attribute stored as a stream (docs/format/census/setxattr-large.md).
const XATTR_FLAGS_SEEN: u16 = 0x0001 | 0x0002 | 0x0004 | 0x0010;
/// The largest embedded attribute value.
const XATTR_MAX_EMBEDDED: usize = 3804;
/// The low 60 bits of a physical extent's `len_and_kind`.
const PEXT_LEN_MASK: u64 = 0x0fff_ffff_ffff_ffff;

/// The volume to check: its slot, identifier, container mapping and key.
pub(crate) struct Volume<'k> {
    pub index: usize,
    pub oid: u64,
    pub mapping: OmapRecord,
    pub key: Option<&'k VolumeKey>,
}

/// A physical extent of the extent-reference tree.
#[derive(Clone, Copy, Debug)]
struct PhysExtent {
    start: u64,
    len: u64,
    owner: u64,
    refcnt: i64,
}

/// Checks one volume. Returns whether it has snapshots, which the reconciliation does
/// not handle yet.
pub(crate) fn check(
    container: &Container,
    v: &Volume<'_>,
    findings: &mut Findings,
    notes: &mut Vec<String>,
    refs: &mut Vec<Ref>,
) -> bool {
    let cp = container.xid();
    let bs = u64::from(container.block_size());
    let owner = |what: &'static str, id: u64| Owner {
        what,
        volume: Some(v.index),
        id,
    };
    let sb_addr = v.mapping.paddr;
    let sb = match read_volume_superblock(container.blocks(), sb_addr) {
        Ok(sb) => sb,
        Err(err) => {
            findings.add(
                Invariant::Objects,
                Some(sb_addr),
                Some(v.oid),
                format!("volume {}: superblock: {err}", v.index),
            );
            return false;
        }
    };
    let header = &sb.header;
    if header.oid.get() != v.oid {
        let msg = format!(
            "volume {}: superblock carries identifier {:#x}",
            v.index,
            header.oid.get()
        );
        findings.add(Invariant::Mappings, Some(sb_addr), Some(v.oid), msg);
    }
    if header.xid.get() > cp || header.xid.get() != v.mapping.xid {
        let msg = format!(
            "volume {}: superblock xid {}, mapped at xid {}",
            v.index,
            header.xid.get(),
            v.mapping.xid
        );
        findings.add(Invariant::Objects, Some(sb_addr), Some(v.oid), msg);
    }
    refs.push(Ref {
        start: sb_addr,
        len: 1,
        owner: owner("volume superblock", 0),
    });
    let has_snapshots = sb.num_snapshots.get() != 0;
    let encrypted = sb.fs_flags.get() & FS_UNENCRYPTED == 0;

    // Blocks charged to the volume's allocation count.
    let mut charged = 0u64;
    let mut charge = |refs: &mut Vec<Ref>, start: u64, len: u64, what: &'static str, id: u64| {
        refs.push(Ref {
            start,
            len,
            owner: owner(what, id),
        });
        charged = charged.saturating_add(len);
    };

    // The object map and every object it maps.
    let mut live = BTreeMap::new();
    let omap_what = format!("object map of volume {}", v.index);
    let mut omap_refs = Vec::new();
    if let Some(root) = omap_object(
        container,
        sb.omap_oid.get(),
        Some(v.index),
        findings,
        &mut omap_refs,
    ) {
        let mut records = Vec::new();
        let walked = omap_tree(container, root, &omap_what, findings, &mut records);
        for r in omap_refs.drain(..) {
            charge(refs, r.start, r.len, "volume object map", 0);
        }
        for node in walked.nodes {
            charge(refs, node, 1, "volume object map node", 0);
        }
        live = live_mappings(&records, cp, &omap_what, findings);
        for m in live.values() {
            let blocks = u64::from(m.size).checked_div(bs).unwrap_or(0);
            if u64::from(m.size) != blocks.saturating_mul(bs) || blocks == 0 {
                findings.add(
                    Invariant::Mappings,
                    Some(m.paddr),
                    Some(m.oid),
                    format!("{omap_what}: mapping of size {}", m.size),
                );
            }
            if (m.flags & VAL_ENCRYPTED != 0) != encrypted {
                let msg = format!(
                    "{omap_what}: mapping of {:#x} has the encrypted flag {}",
                    m.oid,
                    if encrypted { "clear" } else { "set" }
                );
                findings.add(Invariant::Mappings, Some(m.paddr), Some(m.oid), msg);
            }
            charge(refs, m.paddr, blocks.max(1), "mapped object", m.oid);
        }
    }

    // The extent-reference tree: the volume's data blocks.
    let mut phys = Vec::new();
    let extref_what = format!("extent-reference tree of volume {}", v.index);
    for node in physical_tree(
        container,
        sb.extentref_tree_oid.get(),
        sb.extentref_tree_type.get(),
        SUBTYPE_BLOCKREFTREE,
        &extref_what,
        findings,
        |key, val, at, findings| {
            let Some((paddr, kind, _)) = split_key(key) else {
                return;
            };
            if kind != TYPE_EXTENT || val.len() < 20 {
                findings.add(
                    Invariant::Trees,
                    Some(at),
                    None,
                    format!("{extref_what}: record of type {kind}"),
                );
                return;
            }
            let len_and_kind = le_u64(val);
            let refcnt = i64::from(i32::from_le_bytes(
                val.get(16..20)
                    .and_then(|b| b.try_into().ok())
                    .unwrap_or([0; 4]),
            ));
            phys.push(PhysExtent {
                start: paddr,
                len: len_and_kind & PEXT_LEN_MASK,
                owner: le_u64(val.get(8..).unwrap_or_default()),
                refcnt,
            });
        },
    ) {
        charge(refs, node, 1, "extent-reference tree node", 0);
    }
    for p in &phys {
        charge(refs, p.start, p.len, "physical extent", p.owner);
        if p.refcnt < 1 || p.len == 0 {
            let msg = format!(
                "{extref_what}: extent at {} of {} blocks with reference count {}",
                p.start, p.len, p.refcnt
            );
            findings.add(Invariant::Allocation, Some(p.start), Some(p.owner), msg);
        }
    }

    // The snapshot-metadata tree; without snapshots it holds nothing.
    let snap_what = format!("snapshot-metadata tree of volume {}", v.index);
    let mut snap_records = 0u64;
    for node in physical_tree(
        container,
        sb.snap_meta_tree_oid.get(),
        sb.snap_meta_tree_type.get(),
        SUBTYPE_SNAPMETATREE,
        &snap_what,
        findings,
        |_, _, _, _| {
            snap_records = snap_records.saturating_add(1);
        },
    ) {
        charge(refs, node, 1, "snapshot-metadata tree node", 0);
    }
    if snap_records != 0 && !has_snapshots {
        findings.add(
            Invariant::Trees,
            None,
            None,
            format!("{snap_what} holds {snap_records} records on a volume without snapshots"),
        );
    }

    if encrypted {
        match volume_keybag_location(container, &sb.uuid) {
            Ok(Some(at)) => refs.push(Ref {
                start: at.start.get(),
                len: at.block_count.get(),
                owner: owner("volume keybag", 0),
            }),
            Ok(None) => findings.add(
                Invariant::Objects,
                None,
                None,
                format!(
                    "volume {}: encrypted, but the container keybag has no keybag for it",
                    v.index
                ),
            ),
            Err(err) => findings.add(
                Invariant::Objects,
                None,
                None,
                format!("volume {}: keybag: {err}", v.index),
            ),
        }
    }
    for (what, oid) in [
        ("encryption rolling state", sb.er_state_oid.get()),
        ("integrity metadata", sb.integrity_meta_oid.get()),
        ("file-extent tree", sb.fext_tree_oid.get()),
        ("extended snapshot metadata", sb.snap_meta_ext_oid.get()),
    ] {
        if oid != 0 {
            notes.push(format!(
                "volume {}: its {what} ({oid:#x}) is not checked",
                v.index
            ));
        }
    }

    // The catalog.
    if encrypted && v.key.is_none() {
        notes.push(format!("volume {} is locked: its catalog was not checked, only its plaintext structures and allocation", v.index));
    } else {
        let rule = name_rule(sb.incompatible_features.get());
        let catalog = walk_catalog(container, v, &sb, &live, rule, encrypted, findings);
        catalog.check(v.index, &sb, &phys, rule, encrypted, bs, findings);
        let mut reached: BTreeSet<u64> = catalog.nodes.iter().copied().collect();
        let root = sb.doc_id_tree_oid.get();
        if root != 0 && encrypted {
            // Not captured on an encrypted volume: whether its nodes are encrypted.
            notes.push(format!(
                "volume {}: its document-id index ({root:#x}) is not checked",
                v.index
            ));
            reached.extend(live.get(&root).map(|m| m.paddr));
        } else if root != 0 {
            reached.extend(document_ids(container, v, &sb, &live, &catalog, findings));
        }
        if !has_snapshots {
            for m in live.values().filter(|m| !reached.contains(&m.paddr)) {
                let msg = format!(
                    "{omap_what}: maps {:#x}, which the catalog does not reach",
                    m.oid
                );
                findings.add(Invariant::Mappings, Some(m.paddr), Some(m.oid), msg);
            }
        }
    }

    if !has_snapshots && charged != sb.alloc_count.get() {
        let msg = format!(
            "volume {} counts {} allocated blocks, {charged} are charged to it",
            v.index,
            sb.alloc_count.get()
        );
        findings.add(Invariant::Counts, None, Some(v.oid), msg);
    }
    has_snapshots
}

/// Walks the volume's document-id index, a virtual tree of document id to inode
/// (docs/format/document-ids.md), and checks it against the catalog: each entry names
/// an inode carrying that id, below the volume's `next_doc_id`, and each inode with an
/// id has its entry. Returns the index's nodes.
fn document_ids(
    container: &Container,
    v: &Volume<'_>,
    sb: &crate::ondisk::ApfsSuperblock,
    live: &BTreeMap<u64, OmapRecord>,
    catalog: &Catalog,
    findings: &mut Findings,
) -> Vec<u64> {
    let what = format!("document-id index of volume {}", v.index);
    let resolve = |oid: u64| live.get(&oid).map(|m| m.paddr);
    let tree = Tree {
        what: what.clone(),
        blocks: container.blocks(),
        resolve: &resolve,
        cmp: &compare_document_ids,
        storage: Storage::Virtual,
        subtype: TYPE_DOC_ID_TREE,
        max_xid: container.xid(),
    };
    let mut entries = BTreeMap::new();
    let walked = tree.walk(
        sb.doc_id_tree_oid.get(),
        findings,
        |key, val, at, findings| match (key.first_chunk::<4>(), val.first_chunk::<8>()) {
            (Some(id), Some(inode)) if key.len() == 4 && val.len() == 8 => {
                entries.insert(u32::from_le_bytes(*id), u64::from_le_bytes(*inode));
            }
            _ => findings.add(
                Invariant::Trees,
                Some(at),
                None,
                format!("{what}: a record of {} and {} bytes", key.len(), val.len()),
            ),
        },
    );
    let next = sb.next_doc_id.get();
    for (&id, &inode) in &entries {
        let carried = catalog.inodes.get(&inode).and_then(|i| i.document_id);
        if carried != Some(id) || id >= next {
            let msg = format!(
                "{what}: document id {id} names inode {inode:#x}, which carries {carried:?}, \
                 with the next id {next}"
            );
            findings.add(Invariant::Objects, None, Some(inode), msg);
        }
    }
    for (&inode, rec) in &catalog.inodes {
        if let Some(id) = rec.document_id
            && entries.get(&id) != Some(&inode)
        {
            let msg =
                format!("{what}: inode {inode:#x} carries document id {id}, not indexed to it");
            findings.add(Invariant::Objects, None, Some(inode), msg);
        }
    }
    walked.nodes
}

/// Walks a physical tree at `root` (nothing when it is 0), calling `leaf` for each
/// record, and returns its nodes' addresses.
fn physical_tree(
    container: &Container,
    root: u64,
    tree_type: u32,
    subtype: u32,
    what: &str,
    findings: &mut Findings,
    leaf: impl FnMut(&[u8], &[u8], u64, &mut Findings),
) -> Vec<u64> {
    if root == 0 {
        return Vec::new();
    }
    if tree_type & OBJ_STORAGE_MASK != 0x4000_0000 {
        findings.add(
            Invariant::Objects,
            None,
            Some(root),
            format!("{what}: stored as type {tree_type:#x}, not physical"),
        );
        return Vec::new();
    }
    let identity = |addr: u64| Some(addr);
    let cmp = compare_keys(NameRule::Exact);
    let tree = Tree {
        what: what.to_owned(),
        blocks: container.blocks(),
        resolve: &identity,
        cmp: &cmp,
        storage: Storage::Physical,
        subtype,
        max_xid: container.xid(),
    };
    tree.walk(root, findings, leaf).nodes
}

fn name_rule(incompat: u64) -> NameRule {
    if incompat & INCOMPAT_CASE_INSENSITIVE != 0 {
        NameRule::CaseInsensitive
    } else if incompat & INCOMPAT_NORMALIZATION_INSENSITIVE != 0 {
        NameRule::NormalizationInsensitive
    } else {
        NameRule::Exact
    }
}

struct InodeRec {
    parent: u64,
    private_id: u64,
    mode: u16,
    /// Children of a directory, links of anything else.
    count: u32,
    name: Option<Vec<u8>>,
    stream: Option<Dstream>,
    internal_flags: u64,
    document_id: Option<u32>,
}

struct DrecRec {
    dir: u64,
    field: u32,
    name: Vec<u8>,
    file_id: u64,
    dt: u16,
    sibling: Option<u64>,
}

impl DrecRec {
    fn is_unlinked(&self) -> bool {
        self.dir == PRIV_DIR_INO_NUM
            && self.dt == DT_REG
            && self.sibling.is_none()
            && self.name == unlinked_name(InodeId(self.file_id)).as_bytes()
    }
}

struct XattrRec {
    oid: u64,
    name: Vec<u8>,
    flags: u16,
    stream: Option<XattrDstream>,
}

#[derive(Clone, Copy)]
struct FileExtent {
    logical: u64,
    len: u64,
    phys: u64,
    flags: u64,
    crypto_id: u64,
}

/// Every catalog record the checks need, by kind.
#[derive(Default)]
struct Catalog {
    nodes: Vec<u64>,
    inodes: BTreeMap<u64, InodeRec>,
    drecs: Vec<DrecRec>,
    xattrs: Vec<XattrRec>,
    extents: BTreeMap<u64, Vec<FileExtent>>,
    stream_ids: BTreeMap<u64, u32>,
    sibling_links: BTreeMap<(u64, u64), (u64, Vec<u8>)>,
    sibling_maps: BTreeMap<u64, u64>,
}

fn walk_catalog(
    container: &Container,
    v: &Volume<'_>,
    sb: &crate::ondisk::ApfsSuperblock,
    live: &BTreeMap<u64, OmapRecord>,
    rule: NameRule,
    encrypted: bool,
    findings: &mut Findings,
) -> Catalog {
    let blocks = match v.key.filter(|_| encrypted) {
        Some(key) => container.blocks().decrypted(key.xts()),
        None => container.blocks().clone(),
    };
    let resolve = |oid: u64| live.get(&oid).map(|m| m.paddr);
    let cmp = compare_keys(rule);
    let what = format!("catalog of volume {}", v.index);
    let tree = Tree {
        what: what.clone(),
        blocks: &blocks,
        resolve: &resolve,
        cmp: &cmp,
        storage: Storage::Virtual,
        subtype: SUBTYPE_FSTREE,
        max_xid: container.xid(),
    };
    let mut cat = Catalog::default();
    let walked = tree.walk(
        sb.root_tree_oid.get(),
        findings,
        |key, val, at, findings| {
            cat.record(key, val, at, rule, &what, findings);
        },
    );
    cat.nodes = walked.nodes;
    cat
}

impl Catalog {
    fn record(
        &mut self,
        key: &[u8],
        val: &[u8],
        at: u64,
        rule: NameRule,
        what: &str,
        findings: &mut Findings,
    ) {
        let Some((oid, kind, tail)) = split_key(key) else {
            findings.add(
                Invariant::Trees,
                Some(at),
                None,
                format!("{what}: key too short"),
            );
            return;
        };
        let bad = |findings: &mut Findings, msg: String| {
            findings.add(
                Invariant::Objects,
                Some(at),
                Some(oid),
                format!("{what}: {msg}"),
            );
        };
        match kind {
            TYPE_INODE => {
                let Ok((ino, rest)) = InodeVal::ref_from_prefix(val) else {
                    return bad(findings, "inode record too short".into());
                };
                let Some(fields) = xfields(rest) else {
                    return bad(findings, "inode extended fields do not parse".into());
                };
                let name = fields
                    .iter()
                    .find(|(t, _)| *t == INO_EXT_TYPE_NAME)
                    .map(|(_, d)| d.strip_suffix(&[0]).unwrap_or(d).to_vec());
                let stream = fields
                    .iter()
                    .find(|(t, _)| *t == INO_EXT_TYPE_DSTREAM)
                    .and_then(|(_, d)| Dstream::read_from_prefix(d).ok())
                    .map(|(d, _)| d);
                let document_id = fields
                    .iter()
                    .find(|(t, _)| *t == INO_EXT_TYPE_DOCUMENT_ID)
                    .and_then(|(_, d)| d.first_chunk::<4>())
                    .map(|d| u32::from_le_bytes(*d));
                self.inodes.insert(
                    oid,
                    InodeRec {
                        parent: ino.parent_id.get(),
                        private_id: ino.private_id.get(),
                        mode: ino.mode.get(),
                        count: ino.nchildren_or_nlink.get(),
                        name,
                        stream,
                        internal_flags: ino.internal_flags.get(),
                        document_id,
                    },
                );
            }
            TYPE_DIR_REC => {
                let key = match DrecKey::parse(key, rule, at) {
                    Ok(Some(key)) => key,
                    _ => return bad(findings, "directory-entry key does not parse".into()),
                };
                let Ok((drec, rest)) = DrecVal::ref_from_prefix(val) else {
                    return bad(findings, "directory entry too short".into());
                };
                let Some(fields) = xfields(rest) else {
                    return bad(
                        findings,
                        "directory-entry extended fields do not parse".into(),
                    );
                };
                let sibling = fields
                    .iter()
                    .find(|(t, _)| *t == DREC_EXT_TYPE_SIBLING_ID)
                    .map(|(_, d)| le_u64(d));
                self.drecs.push(DrecRec {
                    dir: key.dir,
                    field: key.field,
                    name: key.name.to_vec(),
                    file_id: drec.file_id.get(),
                    dt: drec.flags.get() & DREC_TYPE_MASK,
                    sibling,
                });
            }
            TYPE_XATTR => {
                let name = tail.get(2..).unwrap_or_default();
                let name = name.strip_suffix(&[0]).unwrap_or(name).to_vec();
                let Ok((head, data)) = XattrVal::ref_from_prefix(val) else {
                    return bad(findings, "attribute too short".into());
                };
                let flags = head.flags.get();
                let data = data
                    .get(..usize::from(head.xdata_len.get()))
                    .unwrap_or_default();
                let one_kind =
                    (flags & XATTR_DATA_STREAM != 0) != (flags & XATTR_DATA_EMBEDDED != 0);
                if !one_kind || flags & !XATTR_FLAGS_SEEN != 0 {
                    findings.add(
                        Invariant::Streams,
                        Some(at),
                        Some(oid),
                        format!("{what}: attribute flags {flags:#x}"),
                    );
                }
                let stream = if flags & XATTR_DATA_STREAM != 0 {
                    match XattrDstream::read_from_prefix(data) {
                        Ok((ds, _)) => Some(ds),
                        Err(_) => return bad(findings, "attribute stream too short".into()),
                    }
                } else {
                    if data.len() > XATTR_MAX_EMBEDDED {
                        findings.add(
                            Invariant::Streams,
                            Some(at),
                            Some(oid),
                            format!("{what}: embedded attribute of {} bytes", data.len()),
                        );
                    }
                    None
                };
                self.xattrs.push(XattrRec {
                    oid,
                    name,
                    flags,
                    stream,
                });
            }
            TYPE_FILE_EXTENT => {
                let (Some(logical), Ok((ext, _))) =
                    (tail.first_chunk::<8>(), FileExtentVal::ref_from_prefix(val))
                else {
                    return bad(findings, "file extent too short".into());
                };
                let len_and_flags = ext.len_and_flags.get();
                self.extents.entry(oid).or_default().push(FileExtent {
                    logical: u64::from_le_bytes(*logical),
                    len: len_and_flags & FILE_EXTENT_LEN_MASK,
                    phys: ext.phys_block_num.get(),
                    flags: len_and_flags & !FILE_EXTENT_LEN_MASK,
                    crypto_id: ext.crypto_id.get(),
                });
            }
            TYPE_SIBLING_LINK => {
                let (Some(sibling), Some(parent)) =
                    (tail.first_chunk::<8>(), val.first_chunk::<8>())
                else {
                    return bad(findings, "sibling link too short".into());
                };
                let name = val.get(10..).unwrap_or_default();
                let name = name.strip_suffix(&[0]).unwrap_or(name).to_vec();
                self.sibling_links.insert(
                    (oid, u64::from_le_bytes(*sibling)),
                    (u64::from_le_bytes(*parent), name),
                );
            }
            TYPE_SIBLING_MAP => {
                self.sibling_maps.insert(oid, le_u64(val));
            }
            TYPE_DSTREAM_ID => {
                let refcnt = val.first_chunk::<4>().map_or(0, |b| u32::from_le_bytes(*b));
                self.stream_ids.insert(oid, refcnt);
            }
            TYPE_CRYPTO_STATE | TYPE_DIR_STATS | TYPE_FILE_INFO => {}
            _ => {
                let snap = if kind == TYPE_SNAP_NAME {
                    " (a snapshot name)"
                } else {
                    ""
                };
                findings.add(
                    Invariant::Trees,
                    Some(at),
                    Some(oid),
                    format!("{what}: record of type {kind}{snap}"),
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check(
        &self,
        index: usize,
        sb: &crate::ondisk::ApfsSuperblock,
        phys: &[PhysExtent],
        rule: NameRule,
        encrypted: bool,
        bs: u64,
        findings: &mut Findings,
    ) {
        let vol = format!("volume {index}");
        let is_dir = |mode: u16| (mode & S_IFMT) >> 12 == DT_DIR;
        let names = |f: &mut Findings, id: u64, msg: String| {
            f.add(Invariant::Names, None, Some(id), format!("{vol}: {msg}"))
        };

        // Directory entries: each names an inode of its type, once per name, with the right hash.
        let mut in_dir: BTreeMap<u64, u32> = BTreeMap::new();
        let mut links: BTreeMap<u64, u32> = BTreeMap::new();
        let mut unlinked = BTreeSet::new();
        let mut seen_names: BTreeSet<(u64, Vec<char>)> = BTreeSet::new();
        let mut by_name: BTreeSet<(u64, &[u8], u64)> = BTreeSet::new();
        for d in &self.drecs {
            let shown = String::from_utf8_lossy(&d.name);
            *in_dir.entry(d.dir).or_default() =
                in_dir.get(&d.dir).copied().unwrap_or(0).saturating_add(1);
            if d.is_unlinked() {
                unlinked.insert(d.file_id);
            } else {
                let count = links.entry(d.file_id).or_default();
                *count = count.saturating_add(1);
                by_name.insert((d.dir, &d.name, d.file_id));
            }
            match self.inodes.get(&d.file_id) {
                None => names(
                    findings,
                    d.file_id,
                    format!(
                        "entry {shown:?} in {:#x} names {:#x}, which has no inode",
                        d.dir, d.file_id
                    ),
                ),
                Some(ino) if (ino.mode & S_IFMT) >> 12 != d.dt => names(
                    findings,
                    d.file_id,
                    format!(
                        "entry {shown:?} has type {}, its inode mode {:#o}",
                        d.dt, ino.mode
                    ),
                ),
                Some(_) => {}
            }
            // The root and the private directory are named in pseudo-directory 1.
            if d.dir != ROOT_PARENT && !self.inodes.get(&d.dir).is_some_and(|i| is_dir(i.mode)) {
                names(
                    findings,
                    d.dir,
                    format!("entry {shown:?} is in {:#x}, which is no directory", d.dir),
                );
            }
            let canonical = match rule {
                NameRule::Exact => Some(String::from_utf8_lossy(&d.name).chars().collect()),
                _ => rule.canonical(&d.name),
            };
            let Some(canonical) = canonical else {
                names(findings, d.dir, format!("entry {shown:?} is not UTF-8"));
                continue;
            };
            if rule.hashed() && d.field >> 10 != hash(&canonical) {
                names(
                    findings,
                    d.dir,
                    format!(
                        "entry {shown:?} has hash {:#x}, its name hashes to {:#x}",
                        d.field >> 10,
                        hash(&canonical)
                    ),
                );
            }
            if !seen_names.insert((d.dir, canonical)) {
                names(
                    findings,
                    d.dir,
                    format!(
                        "two entries in {:#x} are equal to {shown:?} under the volume's rules",
                        d.dir
                    ),
                );
            }
        }

        // Inodes: counts, parents, primary names, siblings.
        let mut counts = [0u64; 4];
        for (&id, ino) in &self.inodes {
            let detached = unlinked.contains(&id);
            let dir = is_dir(ino.mode);
            match (ino.mode & S_IFMT) >> 12 {
                DT_REG if detached => {}
                DT_REG => counts[0] = counts[0].saturating_add(1),
                4 if id != ROOT_DIR_INO_NUM && id != PRIV_DIR_INO_NUM => {
                    counts[1] = counts[1].saturating_add(1)
                }
                4 => {}
                10 => counts[2] = counts[2].saturating_add(1),
                _ => counts[3] = counts[3].saturating_add(1),
            }
            let named = links.get(&id).copied().unwrap_or(0);
            if detached && (ino.count != 0 || named != 0) {
                names(findings, id, "an unlinked inode has a live link".into());
            }
            if dir {
                let children = in_dir.get(&id).copied().unwrap_or(0);
                if ino.count != children {
                    names(
                        findings,
                        id,
                        format!(
                            "directory {id:#x} counts {} children, holds {children}",
                            ino.count
                        ),
                    );
                }
                let expected = 1;
                if named != expected {
                    names(
                        findings,
                        id,
                        format!("directory {id:#x} has {named} entries naming it"),
                    );
                }
            } else if ino.count != named {
                names(
                    findings,
                    id,
                    format!(
                        "inode {id:#x} counts {} links, {named} entries name it",
                        ino.count
                    ),
                );
            }
            if id == ROOT_DIR_INO_NUM || id == PRIV_DIR_INO_NUM {
                if ino.parent != ROOT_PARENT {
                    names(
                        findings,
                        id,
                        format!("inode {id:#x} has parent {:#x}", ino.parent),
                    );
                }
                continue;
            }
            if detached {
                continue;
            }
            if !self.inodes.get(&ino.parent).is_some_and(|p| is_dir(p.mode)) {
                names(
                    findings,
                    id,
                    format!(
                        "inode {id:#x} has parent {:#x}, which is no directory",
                        ino.parent
                    ),
                );
            }
            match &ino.name {
                Some(name) if by_name.contains(&(ino.parent, name.as_slice(), id)) => {}
                Some(name) => names(
                    findings,
                    id,
                    format!(
                        "inode {id:#x} is named {:?} in {:#x}, but no such entry names it",
                        String::from_utf8_lossy(name),
                        ino.parent
                    ),
                ),
                None => names(findings, id, format!("inode {id:#x} has no name field")),
            }
            if ino.count > 1 && !dir {
                for d in self
                    .drecs
                    .iter()
                    .filter(|d| d.file_id == id && d.sibling.is_none())
                {
                    names(
                        findings,
                        id,
                        format!(
                            "entry {:?} of a file with {} links has no sibling id",
                            String::from_utf8_lossy(&d.name),
                            ino.count
                        ),
                    );
                }
            }
        }
        for d in &self.drecs {
            let Some(sib) = d.sibling else {
                continue;
            };
            match self.sibling_links.get(&(d.file_id, sib)) {
                Some((parent, name)) if *parent == d.dir && *name == d.name => {}
                _ => names(
                    findings,
                    d.file_id,
                    format!(
                        "entry {:?} names sibling {sib:#x}, whose link does not match it",
                        String::from_utf8_lossy(&d.name)
                    ),
                ),
            }
            if self.sibling_maps.get(&sib) != Some(&d.file_id) {
                names(
                    findings,
                    d.file_id,
                    format!("sibling {sib:#x} has no map back to {:#x}", d.file_id),
                );
            }
        }
        for (&(file, sib), (parent, name)) in &self.sibling_links {
            if !self.drecs.iter().any(|d| {
                d.file_id == file && d.sibling == Some(sib) && d.dir == *parent && d.name == *name
            }) {
                names(
                    findings,
                    file,
                    format!(
                        "sibling link {sib:#x} names {:?} in {parent:#x}, which no entry matches",
                        String::from_utf8_lossy(name)
                    ),
                );
            }
        }

        // Volume counters.
        let streams = |f: &mut Findings, id: Option<u64>, msg: String| {
            f.add(Invariant::Streams, None, id, format!("{vol}: {msg}"))
        };
        for (name, have, count) in [
            ("files", sb.num_files.get(), counts[0]),
            ("directories", sb.num_directories.get(), counts[1]),
            ("symlinks", sb.num_symlinks.get(), counts[2]),
            ("other objects", sb.num_other_fsobjects.get(), counts[3]),
        ] {
            if have != count {
                streams(
                    findings,
                    None,
                    format!("counts {have} {name}, the catalog holds {count}"),
                );
            }
        }

        // Data streams and their extents. An inode named only by its private entry may be
        // partway through a large delete, which macOS spreads over several commits
        // (docs/format/large-delete.md).
        let dying: BTreeSet<u64> = self
            .drecs
            .iter()
            .filter(|d| d.is_unlinked())
            .map(|d| d.file_id)
            .collect();
        let mut sharers: BTreeMap<u64, u32> = BTreeMap::new();
        let mut owners: BTreeSet<u64> = BTreeSet::new();
        let mut highest = 0u64;
        for (&id, ino) in &self.inodes {
            highest = highest.max(id).max(ino.private_id);
            let Some(ds) = &ino.stream else {
                continue;
            };
            *sharers.entry(ino.private_id).or_default() = sharers
                .get(&ino.private_id)
                .copied()
                .unwrap_or(0)
                .saturating_add(1);
            owners.insert(ino.private_id);
            let trimmed = ino.count == 0 && dying.contains(&id);
            self.check_stream(ino.private_id, ds, &vol, trimmed, findings);
        }
        // An inode without a resource fork says so (`INODE_NO_RSRC_FORK`), as `fsck_apfs`
        // requires.
        let forks: BTreeSet<u64> = self
            .xattrs
            .iter()
            .filter(|x| x.name == RESOURCE_FORK_EA_NAME)
            .map(|x| x.oid)
            .collect();
        for (&id, ino) in &self.inodes {
            if !forks.contains(&id) && ino.internal_flags & INODE_NO_RSRC_FORK == 0 {
                streams(
                    findings,
                    Some(id),
                    format!(
                        "inode {id:#x} has no resource fork and lacks INODE_NO_RSRC_FORK (internal flags {:#x})",
                        ino.internal_flags
                    ),
                );
            }
        }
        for x in &self.xattrs {
            if let Some(ds) = &x.stream {
                let id = ds.xattr_obj_id.get();
                highest = highest.max(id);
                owners.insert(id);
                self.check_stream(id, &ds.dstream, &vol, false, findings);
            }
            if !self.inodes.contains_key(&x.oid) {
                streams(
                    findings,
                    Some(x.oid),
                    format!(
                        "attribute {:?} of {:#x}, which has no inode",
                        String::from_utf8_lossy(&x.name),
                        x.oid
                    ),
                );
            }
        }
        highest = self.sibling_maps.keys().copied().fold(highest, u64::max);
        if sb.next_obj_id.get() <= highest {
            streams(
                findings,
                None,
                format!(
                    "next object identifier {:#x} is not above {highest:#x}, which is in use",
                    sb.next_obj_id.get()
                ),
            );
        }
        for &id in self.extents.keys() {
            if !owners.contains(&id) {
                streams(
                    findings,
                    Some(id),
                    format!("file extents of {id:#x}, which no inode or attribute owns"),
                );
            }
        }
        for (&id, &refcnt) in &self.stream_ids {
            let have = sharers.get(&id).copied().unwrap_or(0);
            if refcnt != have {
                streams(
                    findings,
                    Some(id),
                    format!("stream {id:#x} counts {refcnt} references, {have} inodes share it"),
                );
            }
        }
        for (&id, _) in sharers
            .iter()
            .filter(|(id, _)| self.extents.contains_key(id))
        {
            if !self.stream_ids.contains_key(&id) {
                streams(
                    findings,
                    Some(id),
                    format!("stream {id:#x} has extents but no stream-identifier record"),
                );
            }
        }

        // Every block a file extent uses lies in physical extents. A physical extent is
        // a run of blocks with one reference count: every block of it is used by that
        // many streams. In the fixtures a clone's shared run counts 2, and one run of
        // count 1 can hold the blocks of two small files written side by side.
        let mut users: Vec<Vec<(u64, u64)>> = vec![Vec::new(); phys.len()];
        for (&id, extents) in &self.extents {
            for e in extents.iter().filter(|e| e.phys != 0) {
                let end = e.phys.saturating_add(e.len.div_ceil(bs.max(1)));
                let mut covered = 0u64;
                let mut j = phys.partition_point(|p| p.start < end);
                while let Some(k) = j.checked_sub(1) {
                    j = k;
                    let Some(p) = phys.get(k) else { break };
                    let p_end = p.start.saturating_add(p.len);
                    if p_end <= e.phys {
                        break;
                    }
                    let (from, to) = (p.start.max(e.phys), p_end.min(end));
                    covered = covered.saturating_add(to.saturating_sub(from));
                    if let Some(list) = users.get_mut(k) {
                        list.push((from, to));
                    }
                }
                if covered != end.saturating_sub(e.phys) {
                    let msg = format!(
                        "{vol}: extent of {id:#x} at block {} lies partly outside the physical extents",
                        e.phys
                    );
                    findings.add(Invariant::Allocation, Some(e.phys), Some(id), msg);
                }
                // Encryption: data extents carry the flag and a tweak; plaintext neither.
                let flagged = e.flags & FILE_EXTENT_CRYPTO_FLAG != 0;
                if encrypted && (!flagged || e.crypto_id == 0) {
                    let msg = format!(
                        "{vol}: extent of {id:#x} at block {} has crypto flag {flagged} and crypto_id {}",
                        e.phys, e.crypto_id
                    );
                    findings.add(Invariant::Crypto, Some(e.phys), Some(id), msg);
                }
                if !encrypted && (flagged || e.crypto_id != 0) {
                    let msg = format!(
                        "{vol}: plaintext extent of {id:#x} at block {} has crypto flag {flagged} and crypto_id {}",
                        e.phys, e.crypto_id
                    );
                    findings.add(Invariant::Crypto, Some(e.phys), Some(id), msg);
                }
            }
            for e in extents
                .iter()
                .filter(|e| e.phys == 0 && e.flags & FILE_EXTENT_CRYPTO_FLAG != 0)
            {
                findings.add(
                    Invariant::Crypto,
                    None,
                    Some(id),
                    format!(
                        "{vol}: hole of {id:#x} at {} has the crypto flag",
                        e.logical
                    ),
                );
            }
        }
        for (p, used) in phys.iter().zip(&users) {
            let (low, high) = depth_range(p.start, p.start.saturating_add(p.len), used);
            if low != high || i64::try_from(low).unwrap_or(i64::MAX) != p.refcnt {
                let msg = format!(
                    "{vol}: physical extent at {} counts {} references, its blocks are used by {low} to {high} streams",
                    p.start, p.refcnt
                );
                findings.add(Invariant::Allocation, Some(p.start), Some(p.owner), msg);
            }
        }
    }

    /// A stream's extents run from 0 without overlapping, and add up to its allocated size,
    /// which covers its size unless the stream is `trimmed`: that of an unlinked inode whose
    /// extents macOS is removing from the end, leaving the size as it was.
    fn check_stream(
        &self,
        id: u64,
        ds: &Dstream,
        vol: &str,
        trimmed: bool,
        findings: &mut Findings,
    ) {
        let empty = Vec::new();
        let extents = self.extents.get(&id).unwrap_or(&empty);
        let mut at = 0u64;
        let mut total = 0u64;
        let mut sorted: Vec<&FileExtent> = extents.iter().collect();
        sorted.sort_by_key(|e| e.logical);
        for e in sorted {
            if e.logical < at {
                findings.add(
                    Invariant::Streams,
                    None,
                    Some(id),
                    format!("{vol}: extents of {id:#x} overlap at {}", e.logical),
                );
            }
            at = e.logical.saturating_add(e.len);
            total = total.saturating_add(e.len);
        }
        if total != ds.alloced_size.get() {
            let msg = format!(
                "{vol}: stream {id:#x} has allocated size {}, its extents {total}",
                ds.alloced_size.get()
            );
            findings.add(Invariant::Streams, None, Some(id), msg);
        }
        if ds.size.get() > total && !trimmed {
            let msg = format!(
                "{vol}: stream {id:#x} has size {}, beyond its extents' {total}",
                ds.size.get()
            );
            findings.add(Invariant::Streams, None, Some(id), msg);
        }
    }
}

/// The fewest and most of `used` that cover any block of `start..end`.
fn depth_range(start: u64, end: u64, used: &[(u64, u64)]) -> (u64, u64) {
    let mut events: Vec<(u64, i64)> = Vec::with_capacity(used.len().saturating_mul(2));
    for &(from, to) in used {
        events.push((from, 1));
        events.push((to, -1));
    }
    events.sort_unstable();
    let (mut depth, mut at) = (0i64, start);
    let (mut low, mut high) = (u64::MAX, 0u64);
    for (pos, delta) in events {
        if pos > at {
            let d = u64::try_from(depth).unwrap_or(0);
            low = low.min(d);
            high = high.max(d);
            at = pos;
        }
        depth = depth.saturating_add(delta);
    }
    if at < end {
        let d = u64::try_from(depth).unwrap_or(0);
        low = low.min(d);
        high = high.max(d);
    }
    (low.min(high), high)
}

/// The extended fields after a record's fixed part, as (type, data) pairs; `None` when
/// they do not parse.
fn xfields(bytes: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let (blob, rest) = XfBlob::ref_from_prefix(bytes).ok()?;
    let count = usize::from(blob.num_exts.get());
    let (fields, mut data) = <[XField]>::ref_from_prefix_with_elems(rest, count).ok()?;
    let mut out = Vec::with_capacity(count);
    for f in fields {
        let size = usize::from(f.x_size.get());
        out.push((f.x_type, data.get(..size)?));
        data = data.get(size.next_multiple_of(8).min(data.len())..)?;
    }
    Some(out)
}

fn le_u64(bytes: &[u8]) -> u64 {
    bytes
        .first_chunk::<8>()
        .map_or(0, |b| u64::from_le_bytes(*b))
}
