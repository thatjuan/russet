//! The invariant checker: a walk of all metadata of a container that asserts the
//! invariants of `research/notes/write/06-verification-risk.md`, section 4. It reads only.
//! `full` checks everything. The writer calls `delta` before publishing a checkpoint.
//!
//! Every finding names its invariant, the block or object it concerns, and what is wrong.
//! Damage that stops a part of the walk becomes a finding too, and the walk goes on with
//! the rest, so one report shows everything the checker could see.

mod delta;
mod space;
mod trees;
mod volume;

use std::collections::BTreeMap;
use std::fmt;

use crate::Container;
use crate::checksum;
use crate::crypto::VolumeKey;
use crate::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK, TYPE_MASK, TYPE_OMAP};
use crate::ondisk::omap::{OmapKey, OmapPhys, OmapVal, VAL_DELETED};
use crate::ondisk::parse;

pub(crate) use delta::checkpoint;
pub use delta::{
    Candidate, Created, Expectation, FileUpdate, MainQueueRelease, MetadataChanges,
    WrittenAttribute, WrittenRange, delta, delta_for_session, delta_for_session_with_changes,
    delta_for_session_with_deletes, delta_for_session_with_file_updates,
    delta_for_session_with_release,
};

use trees::{Storage, Tree};

/// The invariants, numbered as in the verification note's table and issue 54.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Invariant {
    /// 1. Every reachable object has a valid checksum, a plausible xid, the right type
    ///    and its own identifier.
    Objects,
    /// 2. Reachable blocks equal allocated blocks, each referenced once.
    Allocation,
    /// 3. Free counts, per-chunk counts and allocation counts equal the bitmaps.
    Counts,
    /// 4. Every virtual identifier resolves to a block carrying it.
    Mappings,
    /// 5. B-tree keys are ordered; levels and counts agree.
    Trees,
    /// 6. Directory entries, names, hashes, child and link counts agree.
    Names,
    /// 7. Data streams match their extents; volume counters match the catalog.
    Streams,
    /// 8. Free-queue entries are allocated and referenced by nothing.
    Queues,
    /// 9. Extents on an encrypted volume carry the `crypto_id` and flag macOS writes.
    Crypto,
}

impl Invariant {
    pub const ALL: [Invariant; 9] = [
        Invariant::Objects,
        Invariant::Allocation,
        Invariant::Counts,
        Invariant::Mappings,
        Invariant::Trees,
        Invariant::Names,
        Invariant::Streams,
        Invariant::Queues,
        Invariant::Crypto,
    ];

    /// The invariant's number, 1 to 9.
    pub fn id(self) -> u8 {
        match self {
            Invariant::Objects => 1,
            Invariant::Allocation => 2,
            Invariant::Counts => 3,
            Invariant::Mappings => 4,
            Invariant::Trees => 5,
            Invariant::Names => 6,
            Invariant::Streams => 7,
            Invariant::Queues => 8,
            Invariant::Crypto => 9,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Invariant::Objects => "objects",
            Invariant::Allocation => "allocation",
            Invariant::Counts => "counts",
            Invariant::Mappings => "mappings",
            Invariant::Trees => "trees",
            Invariant::Names => "names",
            Invariant::Streams => "streams",
            Invariant::Queues => "queues",
            Invariant::Crypto => "crypto",
        }
    }
}

/// One thing found wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub invariant: Invariant,
    /// The block concerned, when there is one.
    pub block: Option<u64>,
    /// The object identifier concerned, when there is one.
    pub object: Option<u64>,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{} {}]", self.invariant.id(), self.invariant.name())?;
        if let Some(block) = self.block {
            write!(f, " block {block}")?;
        }
        if let Some(object) = self.object {
            write!(f, " object {object:#x}")?;
        }
        write!(f, ": {}", self.message)
    }
}

/// Findings as they are collected.
#[derive(Default)]
pub(crate) struct Findings(Vec<Finding>);

impl Findings {
    pub(crate) fn add(
        &mut self,
        invariant: Invariant,
        block: Option<u64>,
        object: Option<u64>,
        message: String,
    ) {
        self.0.push(Finding {
            invariant,
            block,
            object,
            message,
        });
    }
}

/// What a check found, and what it could not check.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// Parts not checked, and why: a locked volume, a structure the checker does not
    /// read yet.
    pub notes: Vec<String>,
}

impl Report {
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }

    /// Whether some finding is of `invariant`.
    pub fn flags(&self, invariant: Invariant) -> bool {
        self.findings.iter().any(|f| f.invariant == invariant)
    }
}

/// What holds a run of blocks, for findings about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Owner {
    pub what: &'static str,
    /// The volume, by index in the container's list; `None` for the container.
    pub volume: Option<usize>,
    pub id: u64,
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.what)?;
        if self.id != 0 {
            write!(f, " {:#x}", self.id)?;
        }
        if let Some(v) = self.volume {
            write!(f, " of volume {v}")?;
        }
        Ok(())
    }
}

/// A run of blocks something references.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ref {
    pub start: u64,
    pub len: u64,
    pub owner: Owner,
}

impl Ref {
    fn end(&self) -> u64 {
        self.start.saturating_add(self.len)
    }
}

/// Checks the whole container: its checkpoint's space manager and free queues, its
/// object map, and every volume, each unlocked with its key from `keys` (by volume
/// index) when it is encrypted. A volume without its key is walked as far as its
/// plaintext structures go, and the report says so.
pub fn full(container: &Container, keys: &[(usize, VolumeKey)]) -> Report {
    let Walk {
        mut findings,
        mut notes,
        refs,
        space,
        snapshots,
    } = walk(container, keys);
    match (&space, snapshots) {
        (Some(space), false) => reconcile(space, refs, &mut findings),
        (_, true) => notes.push("a volume has snapshots: allocation was not reconciled".into()),
        (None, _) => {
            notes.push("the space manager could not be read: allocation was not reconciled".into())
        }
    }
    Report {
        findings: findings.0,
        notes,
    }
}

/// What a checkpoint's space manager allocates and queues, for the crash harness's proofs
/// of release order. Runs are (first block, block count).
#[cfg(feature = "crash")]
#[derive(Clone, Debug, Default)]
pub struct Allocation {
    /// The main device's allocated runs, from the chunk bitmaps.
    pub allocated: Vec<(u64, u64)>,
    /// The main free queue's entries, as (xid, first block, block count).
    pub queued: Vec<(u64, u64, u64)>,
    /// The container's fixed areas: block 0, the checkpoint areas and the internal pool,
    /// which are rewritten in place or as a ring.
    pub fixed: Vec<(u64, u64)>,
}

/// The owners of the container's fixed areas, as `space` names them.
#[cfg(feature = "crash")]
const FIXED: [&str; 5] = [
    "block 0",
    "checkpoint descriptor area",
    "checkpoint data area",
    "internal pool",
    "internal-pool bitmap ring",
];

/// Reads `container`'s space manager; `None` when it cannot be read.
#[cfg(feature = "crash")]
pub fn allocation(container: &Container) -> Option<Allocation> {
    let mut refs = Vec::new();
    let space = space::read(container, &mut Findings::default(), &mut refs)?;
    Some(Allocation {
        allocated: space.allocated,
        queued: space
            .main_queue
            .iter()
            .map(|e| (e.xid, e.start, e.len))
            .collect(),
        fixed: runs(&refs, |what| FIXED.contains(&what)),
    })
}

/// The runs `container`'s objects reference as `full` walks them, but file data and the
/// fixed areas: the checkpoint's metadata.
#[cfg(feature = "crash")]
pub fn metadata(container: &Container, keys: &[(usize, VolumeKey)]) -> Vec<(u64, u64)> {
    let Walk { refs, .. } = walk(container, keys);
    runs(&refs, |what| {
        !FIXED.contains(&what) && what != "physical extent"
    })
}

#[cfg(feature = "crash")]
fn runs(refs: &[Ref], keep: fn(&str) -> bool) -> Vec<(u64, u64)> {
    refs.iter()
        .filter(|r| r.len != 0 && keep(r.owner.what))
        .map(|r| (r.start, r.len))
        .collect()
}

/// What `full` collects before it reconciles allocation.
struct Walk {
    findings: Findings,
    notes: Vec<String>,
    refs: Vec<Ref>,
    space: Option<space::Space>,
    /// Whether a volume has snapshots, whose blocks the walk does not reach.
    snapshots: bool,
}

/// Walks the space manager, the container's object map, its keybag and every volume.
fn walk(container: &Container, keys: &[(usize, VolumeKey)]) -> Walk {
    let mut findings = Findings::default();
    let mut notes = Vec::new();
    let mut refs = Vec::new();
    let space = space::read(container, &mut findings, &mut refs);
    let mut volumes = container_omap(container, &mut findings, &mut refs);
    let locker = container.keylocker();
    if locker.block_count.get() != 0 {
        refs.push(Ref {
            start: locker.start.get(),
            len: locker.block_count.get(),
            owner: Owner {
                what: "container keybag",
                volume: None,
                id: 0,
            },
        });
    }
    let mut snapshots = false;
    for (index, oid) in container
        .superblock()
        .fs_oid
        .iter()
        .map(|o| o.get())
        .enumerate()
    {
        if oid == 0 {
            continue;
        }
        let key = keys.iter().find(|(i, _)| *i == index).map(|(_, k)| k);
        let Some(mapping) = volumes.remove(&oid) else {
            let msg =
                format!("volume {index} ({oid:#x}) has no mapping in the container object map");
            findings.add(Invariant::Mappings, None, Some(oid), msg);
            continue;
        };
        let volume = volume::Volume {
            index,
            oid,
            mapping,
            key,
        };
        snapshots |= volume::check(container, &volume, &mut findings, &mut notes, &mut refs);
    }
    for (oid, record) in volumes {
        let msg = format!("the container object map maps {oid:#x}, which is no volume");
        findings.add(Invariant::Mappings, Some(record.paddr), Some(oid), msg);
    }
    if space.as_ref().is_some_and(|s| s.zones_set) {
        notes.push("allocation zones are set: the checker does not read them".into());
    }
    notes.extend(space.iter().flat_map(|s| s.over_limit.iter().cloned()));
    Walk {
        findings,
        notes,
        refs,
        space,
        snapshots,
    }
}

/// The container's object map: its object and its tree's nodes as refs, and its live
/// mappings, which locate the volume superblocks.
fn container_omap(
    container: &Container,
    findings: &mut Findings,
    refs: &mut Vec<Ref>,
) -> BTreeMap<u64, OmapRecord> {
    let addr = container.superblock().omap_oid.get();
    let Some(tree_root) = omap_object(container, addr, None, findings, refs) else {
        return BTreeMap::new();
    };
    let what = "container object map";
    let mut records = Vec::new();
    let walked = omap_tree(container, tree_root, what, findings, &mut records);
    refs.extend(walked.nodes.iter().map(|&start| Ref {
        start,
        len: 1,
        owner: Owner {
            what: "container object map node",
            volume: None,
            id: 0,
        },
    }));
    live_mappings(&records, container.xid(), what, findings)
}

/// An object map's object at `addr`, verified, with its ref; returns its tree's root.
pub(crate) fn omap_object(
    container: &Container,
    addr: u64,
    volume: Option<usize>,
    findings: &mut Findings,
    refs: &mut Vec<Ref>,
) -> Option<u64> {
    let what = match volume {
        Some(_) => "volume object map",
        None => "container object map",
    };
    let buf = match container
        .blocks()
        .read(addr, container.block_size() as usize, what)
    {
        Ok(buf) => buf,
        Err(err) => {
            findings.add(
                Invariant::Objects,
                Some(addr),
                None,
                format!("{what}: {err}"),
            );
            return None;
        }
    };
    let omap = parse::<OmapPhys>(&buf, what, addr).ok()?;
    let header = &omap.header;
    let type_and_flags = header.type_and_flags.get();
    if !checksum::verify(&buf)
        || type_and_flags & TYPE_MASK != TYPE_OMAP
        || type_and_flags & OBJ_STORAGE_MASK != OBJ_PHYSICAL
        || header.oid.get() != addr
        || header.xid.get() == 0
        || header.xid.get() > container.xid()
    {
        let msg = format!(
            "{what}: bad checksum, type {type_and_flags:#x}, identifier {:#x} or xid {}",
            header.oid.get(),
            header.xid.get()
        );
        findings.add(Invariant::Objects, Some(addr), None, msg);
        return None;
    }
    refs.push(Ref {
        start: addr,
        len: 1,
        owner: Owner {
            what,
            volume,
            id: 0,
        },
    });
    Some(omap.tree_oid.get())
}

/// One object-map record.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OmapRecord {
    pub oid: u64,
    pub xid: u64,
    pub flags: u32,
    pub size: u32,
    pub paddr: u64,
}

/// Walks an object map's tree, physical as every one seen is, collecting its records.
pub(crate) fn omap_tree(
    container: &Container,
    root: u64,
    what: &str,
    findings: &mut Findings,
    out: &mut Vec<OmapRecord>,
) -> trees::Walked {
    let identity = |addr: u64| Some(addr);
    let cmp = |a: &[u8], b: &[u8]| {
        let k = |k: &[u8]| {
            parse::<OmapKey>(k, "", 0)
                .ok()
                .map(|k| (k.oid.get(), k.xid.get()))
        };
        k(a).cmp(&k(b))
    };
    let tree = Tree {
        what: what.to_owned(),
        blocks: container.blocks(),
        resolve: &identity,
        cmp: &cmp,
        storage: Storage::Physical,
        subtype: TYPE_OMAP,
        max_xid: container.xid(),
    };
    tree.walk(root, findings, |key, val, at, findings| {
        let (Ok(key), Ok(val)) = (parse::<OmapKey>(key, "", at), parse::<OmapVal>(val, "", at))
        else {
            findings.add(
                Invariant::Trees,
                Some(at),
                None,
                format!("{what}: record of the wrong size"),
            );
            return;
        };
        out.push(OmapRecord {
            oid: key.oid.get(),
            xid: key.xid.get(),
            flags: val.flags.get(),
            size: val.size.get(),
            paddr: val.paddr.get(),
        });
    })
}

/// The live record for each identifier: the newest at or below `xid` that is not a
/// deletion. Older records of an identifier are reported, since without snapshots
/// macOS keeps none.
pub(crate) fn live_mappings(
    records: &[OmapRecord],
    xid: u64,
    what: &str,
    findings: &mut Findings,
) -> BTreeMap<u64, OmapRecord> {
    let mut live = BTreeMap::new();
    for record in records {
        if record.xid > xid {
            let msg = format!(
                "{what}: mapping of {:#x} at xid {} is newer than the checkpoint",
                record.oid, record.xid
            );
            findings.add(
                Invariant::Mappings,
                Some(record.paddr),
                Some(record.oid),
                msg,
            );
            continue;
        }
        if let Some(previous) = live.insert(record.oid, *record) {
            let msg = format!(
                "{what}: {:#x} is mapped at xids {} and {}",
                record.oid, previous.xid, record.xid
            );
            findings.add(
                Invariant::Mappings,
                Some(previous.paddr),
                Some(record.oid),
                msg,
            );
        }
    }
    live.retain(|_, r| r.flags & VAL_DELETED == 0);
    live
}

/// Compares what is referenced with what the bitmaps allocate.
fn reconcile(space: &space::Space, mut refs: Vec<Ref>, findings: &mut Findings) {
    refs.retain(|r| r.len != 0);
    refs.sort_by_key(|r| (r.start, r.len));
    // Every block referenced once.
    let mut reach: Option<Ref> = None;
    for r in &refs {
        if let Some(prev) = reach {
            if r.start < prev.end() {
                let msg = format!(
                    "blocks {}..{} belong to {} and to {}",
                    r.start,
                    r.end().min(prev.end()),
                    prev.owner,
                    r.owner
                );
                findings.add(Invariant::Allocation, Some(r.start), Some(r.owner.id), msg);
            }
            if r.end() > prev.end() {
                reach = Some(*r);
            }
        } else {
            reach = Some(*r);
        }
    }
    let used = merge(refs.iter().map(|r| (r.start, r.len)));
    let queued = merge(space.main_queue.iter().map(|e| (e.start, e.len)));
    // Queued blocks: allocated, and referenced by nothing.
    for (start, len) in intersect(&queued, &used) {
        let owner = owner_at(&refs, start);
        let msg = format!(
            "blocks {start}..{} are on the main free queue and in use by {owner}",
            start.saturating_add(len)
        );
        findings.add(Invariant::Queues, Some(start), None, msg);
    }
    for (start, len) in subtract(&queued, &space.allocated) {
        let msg = format!(
            "blocks {start}..{} are on the main free queue but free in the bitmap",
            start.saturating_add(len)
        );
        findings.add(Invariant::Queues, Some(start), None, msg);
    }
    // Referenced blocks are allocated, and allocated blocks are referenced or queued.
    for (start, len) in subtract(&used, &space.allocated) {
        let owner = owner_at(&refs, start);
        let msg = format!(
            "blocks {start}..{} are in use by {owner} but free in the bitmap",
            start.saturating_add(len)
        );
        findings.add(Invariant::Allocation, Some(start), Some(owner.id), msg);
    }
    let expected = merge(used.iter().chain(queued.iter()).copied());
    for (start, len) in subtract(&space.allocated, &expected) {
        let msg = format!(
            "blocks {start}..{} are allocated but referenced by nothing",
            start.saturating_add(len)
        );
        findings.add(Invariant::Allocation, Some(start), None, msg);
    }
}

/// What references the block `at`, for a finding.
fn owner_at(refs: &[Ref], at: u64) -> Owner {
    let i = refs.partition_point(|r| r.start <= at);
    refs.get(..i)
        .unwrap_or_default()
        .iter()
        .rev()
        .find(|r| r.end() > at)
        .map_or(
            Owner {
                what: "nothing",
                volume: None,
                id: 0,
            },
            |r| r.owner,
        )
}

/// Runs sorted and merged where they touch or overlap.
pub(crate) fn merge(runs: impl IntoIterator<Item = (u64, u64)>) -> Vec<(u64, u64)> {
    let mut runs: Vec<(u64, u64)> = runs.into_iter().filter(|r| r.1 != 0).collect();
    runs.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(runs.len());
    for (start, len) in runs {
        let end = start.saturating_add(len);
        match out.last_mut() {
            Some((s, l)) if start <= s.saturating_add(*l) => {
                *l = end.max(s.saturating_add(*l)).saturating_sub(*s);
            }
            _ => out.push((start, len)),
        }
    }
    out
}

/// The parts of merged runs `a` outside merged runs `b`.
pub(crate) fn subtract(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut j = 0usize;
    for &(start, len) in a {
        let end = start.saturating_add(len);
        let mut at = start;
        while let Some(&(bs, bl)) = b.get(j) {
            let be = bs.saturating_add(bl);
            if be <= at {
                j = j.saturating_add(1);
                continue;
            }
            if bs >= end {
                break;
            }
            if bs > at {
                out.push((at, bs.saturating_sub(at)));
            }
            at = be.min(end);
            if be >= end {
                break;
            }
            j = j.saturating_add(1);
        }
        if at < end {
            out.push((at, end.saturating_sub(at)));
        }
    }
    out
}

/// The parts of merged runs `a` inside merged runs `b`.
pub(crate) fn intersect(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let outside = subtract(a, b);
    subtract(a, &merge(outside))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_merge_subtract_and_intersect() {
        let a = merge([(10, 5), (0, 3), (3, 2), (20, 1)]);
        assert_eq!(a, [(0, 5), (10, 5), (20, 1)]);
        let b = merge([(2, 10), (20, 5)]);
        assert_eq!(subtract(&a, &b), [(0, 2), (12, 3)]);
        assert_eq!(intersect(&a, &b), [(2, 3), (10, 2), (20, 1)]);
        assert_eq!(subtract(&b, &a), [(5, 5), (21, 4)]);
    }
}
