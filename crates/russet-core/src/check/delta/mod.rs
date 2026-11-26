//! Pre-publication checks over a plain, single-volume transaction.

mod allocation;
pub(crate) mod checkpoint;
pub(super) mod metadata;

use std::ops::Range;
use std::{collections::BTreeSet, sync::Arc};

use sha2::{Digest, Sha256};

use crate::catalog::{Inode, InodeId};
use crate::container::Container;
use crate::ondisk::{NxSuperblock, parse};
use crate::{Result, Volume, corrupt};

use self::allocation::Allocation;
use self::checkpoint::Slots;
use super::{Findings, Invariant, Report, merge};

pub(super) type Runs = Vec<(u64, u64)>;

/// A checkpoint whose superblock is still in memory. Both object maps and the
/// catalog use fresh reader caches. Addresses are relative to the APFS container.
pub struct Candidate {
    container: Arc<Container>,
    slots: Slots,
}

impl Candidate {
    /// Takes the verified reader state after the caller makes this checkpoint durable.
    pub fn into_container(self) -> Arc<Container> {
        self.container
    }

    /// Opens after the first flush. The whole superblock is supplied without its
    /// checksum; descriptor mappings and their objects must already verify on disk.
    pub fn open(superblock: &[u8], committed: &Container) -> std::result::Result<Self, Report> {
        Self::read(superblock, committed).map_err(|err| Report {
            findings: vec![super::Finding {
                invariant: Invariant::Objects,
                block: None,
                object: None,
                message: err.to_string(),
            }],
            notes: Vec::new(),
        })
    }

    fn read(superblock: &[u8], committed: &Container) -> Result<Self> {
        if superblock.len() != committed.block_size() as usize {
            return Err(corrupt("candidate superblock size", 0));
        }
        let sb = parse::<NxSuperblock>(superblock, "candidate superblock", 0)?;
        checkpoint::geometry(sb, committed.superblock())?;
        let slots = Slots::read(sb)?;
        let previous = Slots::read(committed.superblock())?;
        if !slots.data.is_disjoint(&previous.data)
            || !slots.descriptors.is_disjoint(&previous.descriptors)
        {
            return Err(corrupt(
                "candidate ring slots overlap the committed checkpoint",
                slots.superblock,
            ));
        }
        let old = committed.superblock();
        if sb.xp_desc_index != old.xp_desc_next || sb.xp_data_index != old.xp_data_next {
            return Err(corrupt(
                "candidate did not start in the next ring slots",
                slots.superblock,
            ));
        }
        let blocks = committed.blocks().clone();
        let mappings = checkpoint::mappings(&blocks, sb, &slots)?;
        let container =
            Container::from_checkpoint(blocks, slots.superblock, Box::new(sb.clone()), mappings)?;
        Ok(Self {
            container: Arc::new(container),
            slots,
        })
    }
}

/// A staged create, with the inode as the normal catalog reader should return it.
/// IDs, owner and group here are the values on disk.
pub struct Created {
    pub parent: InodeId,
    pub name: Vec<u8>,
    pub inode: Inode,
    /// A symlink's target, without the terminating NUL stored on disk; `None` for
    /// anything else.
    pub symlink: Option<Vec<u8>>,
}

/// A logical range and the SHA-256 of its final contents.
#[derive(Clone, Copy, Debug)]
pub struct WrittenRange {
    pub inode: InodeId,
    pub offset: u64,
    pub len: u64,
    pub sha256: [u8; 32],
}

/// The staged file map, with retained blocks and tweaks derived from the old view.
#[derive(Clone, Debug)]
pub struct FileUpdate {
    pub inode: InodeId,
    pub original_stream: Option<u64>,
    pub broke_clone: bool,
    pub stream: u64,
    pub size: u64,
    pub extents: Vec<crate::data::Extent>,
    pub retained: Vec<crate::data::Extent>,
    /// The file was compressed: its `com.apple.decmpfs` and the resource fork that
    /// held its payload went with this update, with their storage.
    pub decompressed: bool,
}

/// The value an attribute must read back with from the candidate: the SHA-256 of its
/// value, or `None` once it is removed.
#[derive(Clone, Debug)]
pub struct WrittenAttribute {
    pub inode: InodeId,
    pub name: Vec<u8>,
    pub sha256: Option<[u8; 32]>,
}

/// The changes to objects from before the mount, beside deletions and data, that a
/// session's commit may make: the delta check refuses them on any other inode.
#[derive(Clone, Debug, Default)]
pub struct MetadataChanges {
    /// Inodes whose names the session moved or added: their directory entries,
    /// sibling records, primary name and link count may change.
    pub relinked: BTreeSet<u64>,
    /// Inodes whose user attributes the session changed.
    pub attributed: BTreeSet<u64>,
    /// Every attribute the session set or removed, as it must read back.
    pub attributes: Vec<WrittenAttribute>,
    /// Streams of inodes waiting in the private directory to be removed whose last
    /// extents the session removed, a large delete's batch (docs/format/large-delete.md).
    pub trimmed: BTreeSet<u64>,
}

/// What the writer staged. Block runs are pairs of (physical start, block count).
pub struct Expectation<'a> {
    /// All actual pre-publication writes, including data, the pool, the map and
    /// ephemeral objects. Excludes the in-memory superblock and block zero.
    pub written_blocks: &'a [(u64, u64)],
    pub created: &'a [Created],
    pub written_ranges: &'a [WrittenRange],
    /// The volume key of an encrypted volume, by volume index: the check decrypts the
    /// catalog nodes and file data it reads back with it.
    pub keys: &'a [(usize, crate::VolumeKey)],
}

pub(in crate::check) struct SessionExpectation<'a> {
    pub operations: &'a Expectation<'a>,
    pub previously_created: &'a BTreeSet<u64>,
    pub deleted: &'a BTreeSet<u64>,
    pub file_updates: &'a [FileUpdate],
    pub changes: &'a MetadataChanges,
}

/// The mounted writer's main-queue policy. A release-enabled session supplies
/// the free space of its starting checkpoint, before any transaction could
/// allocate or release a block.
#[derive(Clone, Copy, Default)]
pub enum MainQueueRelease<'a> {
    #[default]
    Disabled,
    Session {
        start_xid: u64,
        initially_free: &'a dyn Fn(Range<u64>) -> bool,
    },
    /// A budgeted prefix of eligible entries. The writer supplies the checked
    /// mount-time classification, which excludes everything reachable at mount.
    Mount {
        eligible: &'a dyn Fn(u64, Range<u64>) -> bool,
    },
}

/// Checks the changed metadata, allocations and staged operations. The committed
/// checkpoint is the baseline for counts in untouched subtrees. A nonempty report
/// means the new superblock must not be published.
pub fn delta(
    candidate: &Candidate,
    committed: &Container,
    expectation: &Expectation<'_>,
) -> Report {
    delta_for_session(candidate, committed, expectation, &BTreeSet::new())
}

/// Also permits catalog mutations to objects created by earlier commits of this mount.
pub fn delta_for_session(
    candidate: &Candidate,
    committed: &Container,
    expectation: &Expectation<'_>,
    previously_created: &BTreeSet<u64>,
) -> Report {
    delta_for_session_with_release(
        candidate,
        committed,
        expectation,
        previously_created,
        MainQueueRelease::Disabled,
    )
}

/// Also checks that the session releases its eligible main-queue entries.
pub fn delta_for_session_with_release(
    candidate: &Candidate,
    committed: &Container,
    expectation: &Expectation<'_>,
    previously_created: &BTreeSet<u64>,
    release: MainQueueRelease<'_>,
) -> Report {
    delta_for_session_with_deletes(
        candidate,
        committed,
        expectation,
        previously_created,
        &BTreeSet::new(),
        release,
    )
}

/// Checks pre-existing objects explicitly admitted by the unlink and rmdir paths.
pub fn delta_for_session_with_deletes(
    candidate: &Candidate,
    committed: &Container,
    expectation: &Expectation<'_>,
    previously_created: &BTreeSet<u64>,
    deleted: &BTreeSet<u64>,
    release: MainQueueRelease<'_>,
) -> Report {
    delta_with_updates(
        candidate,
        committed,
        SessionExpectation {
            operations: expectation,
            previously_created,
            deleted,
            file_updates: &[],
            changes: &MetadataChanges::default(),
        },
        release,
    )
}

/// Also checks stream identities, extent mappings and reference changes for overwrites.
pub fn delta_for_session_with_file_updates(
    candidate: &Candidate,
    committed: &Arc<Container>,
    expectation: &Expectation<'_>,
    previously_created: &BTreeSet<u64>,
    deleted: &BTreeSet<u64>,
    file_updates: &[FileUpdate],
    release: MainQueueRelease<'_>,
) -> Report {
    delta_for_session_with_changes(
        candidate,
        committed,
        expectation,
        previously_created,
        deleted,
        file_updates,
        &MetadataChanges::default(),
        release,
    )
}

/// Also admits renames, links and attribute changes of objects from before the mount,
/// checking each against `changes`.
#[allow(clippy::too_many_arguments)]
pub fn delta_for_session_with_changes(
    candidate: &Candidate,
    committed: &Arc<Container>,
    expectation: &Expectation<'_>,
    previously_created: &BTreeSet<u64>,
    deleted: &BTreeSet<u64>,
    file_updates: &[FileUpdate],
    changes: &MetadataChanges,
    release: MainQueueRelease<'_>,
) -> Report {
    let mut report = delta_with_updates(
        candidate,
        committed,
        SessionExpectation {
            operations: expectation,
            previously_created,
            deleted,
            file_updates,
            changes,
        },
        release,
    );
    if report.is_clean()
        && file_updates.iter().any(|file| !file.retained.is_empty())
        && let Err(err) = retained_data(committed, expectation.keys, file_updates)
    {
        report.findings.push(super::Finding {
            invariant: Invariant::Streams,
            block: None,
            object: None,
            message: err.to_string(),
        });
    }
    report
}

fn retained_data(
    committed: &Arc<Container>,
    keys: &[(usize, crate::VolumeKey)],
    files: &[FileUpdate],
) -> Result<()> {
    // Admission and the delta check allow only one volume. Find its index even
    // when it is not in the first slot.
    let info = committed
        .volumes()?
        .into_iter()
        .next()
        .ok_or(corrupt("committed volume", 0))?;
    let key = keys
        .iter()
        .find(|(index, _)| *index == info.index)
        .map(|(_, key)| crate::VolumeKey::from_bytes(*key.bytes()));
    let volume = Volume::open(Arc::clone(committed), &info, key, None)?;
    let layout = crate::data::Layout {
        block_size: committed.block_size(),
        device_len: committed.blocks().device_len(),
        encrypted: info.encrypted,
    };
    for file in files.iter().filter(|file| !file.retained.is_empty()) {
        let mut stream = volume.inode(file.inode)?.stream();
        // The last partial block still has a full physical mapping. A write
        // past its old EOF can legitimately expose padding already read as zero.
        stream.size = stream
            .size
            .checked_next_multiple_of(u64::from(layout.block_size))
            .ok_or(corrupt("committed stream size", stream.id))?;
        for extent in &file.retained {
            let mut want = Vec::new();
            crate::data::map_extents(
                std::slice::from_ref(extent),
                stream.size,
                extent.logical,
                extent.len,
                &layout,
                &mut want,
            )?;
            let old = volume.map(stream, extent.logical, extent.len)?;
            if want != old || old.iter().map(crate::data::Mapping::len).sum::<u64>() != extent.len {
                return Err(corrupt(
                    "retained file extent mapping or crypto offset changed",
                    file.inode.0,
                ));
            }
        }
    }
    Ok(())
}

fn delta_with_updates(
    candidate: &Candidate,
    committed: &Container,
    session: SessionExpectation<'_>,
    release: MainQueueRelease<'_>,
) -> Report {
    let mut findings = Findings::default();
    check(candidate, committed, session, release, &mut findings);
    Report {
        findings: findings.0,
        notes: Vec::new(),
    }
}

fn check(
    candidate: &Candidate,
    committed: &Container,
    session: SessionExpectation<'_>,
    release: MainQueueRelease<'_>,
    findings: &mut Findings,
) {
    let new = &candidate.container;
    if let Err(err) =
        checkpoint::geometry(new.superblock(), committed.superblock()).and_then(|()| {
            Slots::read(committed.superblock())
                .and_then(|slots| checkpoint::verify_committed(committed, &slots))
        })
    {
        findings.add(
            Invariant::Objects,
            None,
            None,
            format!("committed checkpoint: {err}"),
        );
        return;
    }
    let writes = merge(session.operations.written_blocks.iter().copied());
    for &(start, len) in session.operations.written_blocks {
        if len == 0
            || start
                .checked_add(len)
                .is_none_or(|end| end > new.block_count())
        {
            findings.add(
                Invariant::Allocation,
                Some(start),
                None,
                "written range lies outside the container or is empty".into(),
            );
            return;
        }
    }
    let Some(allocation) =
        Allocation::read(committed, new, &candidate.slots, &writes, release, findings)
    else {
        findings.add(
            Invariant::Objects,
            None,
            None,
            "cannot read both space managers".into(),
        );
        return;
    };
    if let Err(err) = metadata::check(committed, new, &allocation, &session, findings) {
        findings.add(
            Invariant::Objects,
            None,
            None,
            format!("candidate metadata: {err}"),
        );
    }
}

fn count(runs: &[(u64, u64)]) -> u64 {
    runs.iter().map(|r| r.1).fold(0, u64::saturating_add)
}

fn operations(volume: &Volume, expected: &Expectation<'_>, findings: &mut Findings) {
    for entry in expected.created {
        let name = String::from_utf8_lossy(&entry.name);
        let found = volume.lookup(entry.parent, &entry.name).and_then(|drec| {
            let drec = drec
                .filter(|d| d.name == entry.name && d.id == entry.inode.id)
                .ok_or(crate::Error::NotFound)?;
            volume.inode(drec.id)
        });
        let differs = match &found {
            Ok(inode) if *inode == entry.inode => continue,
            Ok(inode) => inode_differences(&entry.inode, inode),
            Err(err) => err.to_string(),
        };
        findings.add(
            Invariant::Names,
            None,
            Some(entry.inode.id.0),
            format!("staged create {name:?}: directory entry or inode fields differ ({differs})"),
        );
    }
    let mut buf = vec![0; 64 * 1024];
    for range in expected.written_ranges {
        let matches =
            digest_range(volume, range, &mut buf).is_ok_and(|digest| digest == range.sha256);
        if !matches {
            findings.add(
                Invariant::Streams,
                None,
                Some(range.inode.0),
                format!(
                    "staged data at offset {} length {} differs on readback",
                    range.offset, range.len
                ),
            );
        }
    }
}

/// Every attribute the session set reads back through the candidate with its staged
/// value, and every one it removed is gone.
fn attributes_read_back(volume: &Volume, changes: &MetadataChanges, findings: &mut Findings) {
    for attr in &changes.attributes {
        let read = volume.xattr(attr.inode, &attr.name);
        let digest = read
            .as_ref()
            .map(|value| value.as_ref().map(|v| <[u8; 32]>::from(Sha256::digest(v))));
        if !matches!(digest, Ok(d) if d == attr.sha256) {
            findings.add(
                Invariant::Streams,
                None,
                Some(attr.inode.0),
                format!(
                    "staged attribute {:?} differs on readback",
                    String::from_utf8_lossy(&attr.name)
                ),
            );
        }
    }
}

/// The fields in which the reader's inode differs from the staged one.
fn inode_differences(staged: &Inode, read: &Inode) -> String {
    let mut out = Vec::new();
    let mut field = |name: &str, a: String, b: String| {
        if a != b {
            out.push(format!("{name} staged {a}, read {b}"));
        }
    };
    field(
        "kind",
        format!("{:?}", staged.kind),
        format!("{:?}", read.kind),
    );
    field(
        "mode",
        format!("{:o}", staged.mode),
        format!("{:o}", read.mode),
    );
    field(
        "owner",
        format!("{}:{}", staged.uid, staged.gid),
        format!("{}:{}", read.uid, read.gid),
    );
    field("nlink", staged.nlink.to_string(), read.nlink.to_string());
    field("size", staged.size.to_string(), read.size.to_string());
    field(
        "allocated",
        staged.allocated.to_string(),
        read.allocated.to_string(),
    );
    field(
        "sparse",
        staged.sparse_bytes.to_string(),
        read.sparse_bytes.to_string(),
    );
    field(
        "atime",
        staged.atime_ns.to_string(),
        read.atime_ns.to_string(),
    );
    field(
        "mtime",
        staged.mtime_ns.to_string(),
        read.mtime_ns.to_string(),
    );
    field(
        "ctime",
        staged.ctime_ns.to_string(),
        read.ctime_ns.to_string(),
    );
    field(
        "crtime",
        staged.crtime_ns.to_string(),
        read.crtime_ns.to_string(),
    );
    field(
        "parent",
        staged.parent.0.to_string(),
        read.parent.0.to_string(),
    );
    field(
        "private id",
        staged.private_id.to_string(),
        read.private_id.to_string(),
    );
    field(
        "flags",
        staged.bsd_flags.to_string(),
        read.bsd_flags.to_string(),
    );
    if out.is_empty() {
        out.push("name or other fields".into());
    }
    out.join(", ")
}

fn digest_range(volume: &Volume, range: &WrittenRange, buf: &mut [u8]) -> Result<[u8; 32]> {
    let end = range
        .offset
        .checked_add(range.len)
        .ok_or(corrupt("staged range", range.inode.0))?;
    let mut at = range.offset;
    let mut hash = Sha256::new();
    while at < end {
        let len = end.saturating_sub(at).min(buf.len() as u64) as usize;
        let bytes = buf
            .get_mut(..len)
            .ok_or(corrupt("staged range", range.inode.0))?;
        if volume.read(range.inode, at, bytes)? != bytes.len() {
            return Err(corrupt("short staged data read", range.inode.0));
        }
        hash.update(bytes);
        at = at.saturating_add(len as u64);
    }
    Ok(hash.finalize().into())
}
