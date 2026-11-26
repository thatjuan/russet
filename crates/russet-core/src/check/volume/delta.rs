//! Compare the changed catalog records with the committed ones. In particular,
//! a directory with thousands of entries needs its changed entries and count
//! checked, without reading the rest of the directory.

use crate::catalog::{named_key, plain_key};
use crate::data::Mapping;
use crate::ondisk::ApfsSuperblock;
use crate::ondisk::catalog::{
    CRYPTO_SW_ID, DECMPFS_EA_NAME, INODE_WAS_CLONED, INODE_WAS_EVER_CLONED, PHYSICAL_EXTENT_NEW,
    PhysicalExtentVal, SYMLINK_EA_NAME,
};
use crate::ondisk::volume::FS_UNENCRYPTED;
use crate::{Result, Volume};

use super::*;
use crate::check::delta::metadata::Records;
use crate::check::delta::{Expectation, Runs, SessionExpectation};
use crate::check::{merge, subtract};

pub(in crate::check) fn check(
    catalog: &Records<'_>,
    extents: &Records<'_>,
    volume: &Volume,
    committed: &ApfsSuperblock,
    session: &SessionExpectation<'_>,
    block_size: u32,
    findings: &mut Findings,
) -> Result<(Runs, Runs)> {
    let rule = volume.name_rule();
    let encrypted = committed.fs_flags.get() & FS_UNENCRYPTED == 0;
    let old = records(&catalog.old, rule, findings);
    let mut new = records(&catalog.new, rule, findings);
    let expected = session.operations;
    let previously_created = session.previously_created;
    let relinked = &session.changes.relinked;
    names(&old, &new, volume, expected, relinked, findings)?;
    attributes(&old, &new, volume, session, findings)?;
    siblings(&old, &new, session.deleted, relinked, findings);
    let mut removed_streams = stream_changes(&old, &new, session, findings)?;
    let attribute_streams = attribute_streams(&old, &new, committed, session, findings);
    removed_streams.extend(&attribute_streams.removed);
    let overwritten_streams: BTreeSet<_> = session
        .file_updates
        .iter()
        .filter(|file| file.size != 0)
        .map(|file| file.stream)
        .collect();
    for id in old.drecs.iter().map(|d| d.file_id) {
        if !previously_created.contains(&id)
            && !session.deleted.contains(&id)
            && !relinked.contains(&id)
        {
            findings.add(
                Invariant::Streams,
                None,
                Some(id),
                "a directory entry or extent of a pre-existing inode changed".into(),
            );
        }
    }
    for x in &old.xattrs {
        let gone = (session.deleted.contains(&x.oid) && !new.inodes.contains_key(&x.oid))
            || decompression_removed(x, volume, session)?;
        if gone && let Some(stream) = &x.stream {
            removed_streams.insert(stream.xattr_obj_id.get());
        }
    }
    for &stream in &removed_streams {
        volume
            .catalog()
            .scan(&plain_key(stream, TYPE_FILE_EXTENT), |key, _, _| {
                if matches!(split_key(key), Some((id, TYPE_FILE_EXTENT, _)) if id == stream) {
                    findings.add(
                        Invariant::Streams,
                        None,
                        Some(stream),
                        "deleted stream still has file extents".into(),
                    );
                }
                Ok(false)
            })?;
    }
    let trimmed = trimmed_streams(&old, &new, volume, &session.changes.trimmed, findings)?;
    for &id in old.extents.keys() {
        if !previously_created.contains(&id)
            && !removed_streams.contains(&id)
            && !overwritten_streams.contains(&id)
            && !trimmed.contains_key(&id)
        {
            findings.add(
                Invariant::Streams,
                None,
                Some(id),
                "a directory entry or extent of a pre-existing inode changed".into(),
            );
        }
    }
    let sb = volume.superblock();
    for ((before, old_records), (after, new_records)) in counters(committed, &old)
        .into_iter()
        .zip(counters(sb, &new))
    {
        if before
            .checked_sub(old_records)
            .and_then(|n| n.checked_add(new_records))
            != Some(after)
        {
            findings.add(
                Invariant::Streams,
                None,
                None,
                "volume file or directory counts disagree with the catalog delta".into(),
            );
        }
    }
    if sb.next_obj_id.get() < committed.next_obj_id.get()
        || new.inodes.iter().any(|(&id, inode)| {
            id >= sb.next_obj_id.get() || inode.private_id >= sb.next_obj_id.get()
        })
    {
        findings.add(
            Invariant::Streams,
            None,
            None,
            "volume next identifier precedes a changed catalog identifier".into(),
        );
    }

    let bs = u64::from(block_size);
    let old_data = data_runs(&old, bs, encrypted, findings);
    let new_data = data_runs(&new, bs, encrypted, findings);
    let old_phys = physical_runs(&extents.old, findings);
    let new_phys = physical_runs(&extents.new, findings);
    // The committed check established an exact reference count for every block.
    // Comparing weighted changes preserves it, including over untouched sharers.
    let mut changes = BTreeMap::<u64, i64>::new();
    for (runs, sign) in [
        (&old_data, 1),
        (&new_data, -1),
        (&old_phys, -1),
        (&new_phys, 1),
    ] {
        for &(start, len, refs) in runs {
            let end = start
                .checked_add(len)
                .ok_or(crate::corrupt("extent end", start))?;
            let delta = refs
                .checked_mul(sign)
                .ok_or(crate::corrupt("extent references", start))?;
            for (pos, change) in [(start, delta), (end, delta.saturating_neg())] {
                let count = changes.entry(pos).or_default();
                *count = count
                    .checked_add(change)
                    .ok_or(crate::corrupt("extent references", pos))?;
            }
        }
    }
    if changes.values().any(|&change| change != 0) {
        findings.add(
            Invariant::Allocation,
            None,
            None,
            "file extent references disagree with the changes in the extent-reference tree".into(),
        );
    }
    let physical = |runs: &WeightedRuns| merge(runs.iter().map(|&(start, len, _)| (start, len)));
    let old_phys = physical(&old_phys);
    let new_phys = physical(&new_phys);
    let removed = subtract(&old_phys, &new_phys);
    let added = subtract(&new_phys, &old_phys);
    let mut streams = BTreeMap::new();
    for (&id, inode) in &new.inodes {
        let changed = old.inodes.get(&id).is_none_or(|before| {
            before.private_id != inode.private_id
                || before.stream.as_ref().map(zerocopy::IntoBytes::as_bytes)
                    != inode.stream.as_ref().map(zerocopy::IntoBytes::as_bytes)
        });
        if (changed
            || new.extents.contains_key(&inode.private_id)
            || overwritten_streams.contains(&inode.private_id))
            && let Some(ds) = inode.stream
        {
            streams.insert(inode.private_id, ds);
        }
    }
    for &stream in new.extents.keys().chain(old.extents.keys()) {
        if !streams.contains_key(&stream)
            && !old.inodes.contains_key(&stream)
            && !removed_streams.contains(&stream)
            && !overwritten_streams.contains(&stream)
            && !attribute_streams.added.contains(&stream)
        {
            findings.add(
                Invariant::Streams,
                None,
                Some(stream),
                "changed file extent has no changed owning inode and stream".into(),
            );
        }
    }
    // A staged resize can restore the previous stream records before commit.
    // Read back staged streams even when their records cancel out in the delta.
    for (&stream, ds) in &streams {
        let refs = volume.catalog().get(&plain_key(stream, TYPE_DSTREAM_ID))?;
        if refs
            .as_deref()
            .and_then(<[u8]>::first_chunk::<4>)
            .copied()
            .map(u32::from_le_bytes)
            != Some(1)
        {
            findings.add(
                Invariant::Streams,
                None,
                Some(stream),
                "changed data stream must have one reference".into(),
            );
        }
        // A software-encrypted volume's streams carry CRYPTO_SW_ID, a plain one's none.
        let crypto_id = if encrypted { CRYPTO_SW_ID } else { 0 };
        if ds.default_crypto_id.get() != crypto_id {
            findings.add(
                Invariant::Crypto,
                None,
                Some(stream),
                format!(
                    "data stream has default crypto ID {}, not {crypto_id}",
                    ds.default_crypto_id.get()
                ),
            );
        }
        new.extents.remove(&stream);
        let key = plain_key(stream, TYPE_FILE_EXTENT);
        volume.catalog().scan(&key, |key, value, at| {
            if !matches!(split_key(key), Some((id, TYPE_FILE_EXTENT, _)) if id == stream) {
                return Ok(false);
            }
            new.record(key, value, at, rule, "candidate stream", findings);
            Ok(true)
        })?;
        let cutoff = trimmed.get(&stream);
        if let Some(&cutoff) = cutoff
            && new.extents.get(&stream).is_some_and(|extents| {
                extents
                    .iter()
                    .any(|e| e.logical.saturating_add(e.len) > cutoff)
            })
        {
            findings.add(
                Invariant::Streams,
                None,
                Some(stream),
                "a batched delete removed an extent before the end of its stream".into(),
            );
        }
        new.check_stream(stream, ds, "candidate", cutoff.is_some(), findings);
    }
    for file in session.file_updates {
        let id = file.inode.0;
        let previous = old.inodes.get(&id);
        let original = previous.and_then(|inode| inode.stream.map(|_| inode.private_id));
        let flags = previous.map_or(0, |inode| inode.internal_flags);
        if original != file.original_stream
            || file.broke_clone != (flags & INODE_WAS_CLONED != 0)
            || !new.inodes.get(&id).is_some_and(|inode| {
                inode.internal_flags & (INODE_WAS_CLONED | INODE_WAS_EVER_CLONED)
                    == flags & INODE_WAS_EVER_CLONED
                    && inode.private_id == file.stream
                    && (inode.mode & S_IFMT) >> 12 == DT_REG
                    && if file.size == 0 {
                        // A compressed file truncated to zero keeps an empty stream, as
                        // macOS leaves it (docs/format/census/compressed-truncate-zero-lzvn.md).
                        inode
                            .stream
                            .is_none_or(|d| file.decompressed && d.size.get() == 0)
                    } else {
                        inode.stream.is_some_and(|d| d.size.get() == file.size)
                    }
            })
        {
            findings.add(
                Invariant::Streams,
                None,
                Some(id),
                "staged file stream identity, size or clone flags differ on readback".into(),
            );
        }
        let mapped = new
            .extents
            .get(&file.stream)
            .into_iter()
            .flatten()
            .map(|extent| crate::data::Extent {
                logical: extent.logical,
                len: extent.len,
                phys: extent.phys,
                crypto_id: extent.crypto_id,
            });
        if !mapped.eq(file.extents.iter().copied()) {
            findings.add(
                Invariant::Streams,
                None,
                Some(id),
                "staged file extent mappings differ on readback".into(),
            );
        }
    }
    let mut hashed = Vec::new();
    for stream in &attribute_streams.added {
        for e in new.extents.get(stream).into_iter().flatten() {
            if e.phys != 0 {
                hashed.push((e.phys, e.len.div_ceil(bs)));
            }
        }
    }
    for range in expected.written_ranges {
        let inode = volume.inode(range.inode)?;
        for map in volume.map(inode.stream(), range.offset, range.len)? {
            if let Mapping::Data {
                device_offset, len, ..
            } = map
            {
                let in_block = device_offset.checked_rem(bs).unwrap_or(0);
                hashed.push((
                    device_offset.checked_div(bs).unwrap_or(0),
                    in_block.saturating_add(len).div_ceil(bs),
                ));
            }
        }
    }
    if !subtract(&added, &merge(hashed)).is_empty() {
        findings.add(
            Invariant::Streams,
            None,
            None,
            "newly referenced data has no staged readback range".into(),
        );
    }
    Ok((removed, added))
}

type Raw = (Vec<u8>, Vec<u8>);

/// A delete batch may shorten only the tail of a stream whose inode is now an orphan.
fn trimmed_streams(
    old: &Catalog,
    new: &Catalog,
    volume: &Volume,
    expected: &BTreeSet<u64>,
    findings: &mut Findings,
) -> Result<BTreeMap<u64, u64>> {
    let mut trimmed = BTreeMap::new();
    for &stream in expected {
        let cutoff = old
            .extents
            .get(&stream)
            .and_then(|extents| extents.iter().map(|e| e.logical).min());
        let owner = new.inodes.iter().find(|&(_, inode)| {
            inode.private_id == stream && inode.count == 0 && (inode.mode & S_IFMT) >> 12 == DT_REG
        });
        if let (Some(cutoff), Some((&id, inode))) = (cutoff, owner)
            && !new.extents.contains_key(&stream)
            && let (Some(before), Some(after)) =
                (old.inodes.get(&id).and_then(|old| old.stream), inode.stream)
            && before.size == after.size
            && before.alloced_size.get() > after.alloced_size.get()
            && volume
                .lookup(
                    InodeId(PRIV_DIR_INO_NUM),
                    unlinked_name(InodeId(id)).as_bytes(),
                )?
                .is_some_and(|d| d.id.0 == id && d.kind == crate::FileKind::File)
        {
            trimmed.insert(stream, cutoff);
        } else {
            findings.add(
                Invariant::Streams,
                None,
                Some(stream),
                "a batched delete must shorten an unlinked inode's stream".into(),
            );
        }
    }
    Ok(trimmed)
}

fn records(changed: &[&Raw], rule: NameRule, findings: &mut Findings) -> Catalog {
    let mut catalog = Catalog::default();
    for (key, value) in changed.iter().copied() {
        // The step A writer changes these records. Refuse a new record family
        // until its cross-record delta checks are implemented.
        if !matches!(
            split_key(key),
            Some((
                _,
                TYPE_INODE
                    | TYPE_DIR_REC
                    | TYPE_FILE_EXTENT
                    | TYPE_DSTREAM_ID
                    | TYPE_XATTR
                    | TYPE_SIBLING_LINK
                    | TYPE_SIBLING_MAP,
                _
            ))
        ) {
            findings.add(
                Invariant::Trees,
                None,
                None,
                "unsupported changed catalog record".into(),
            );
        }
        catalog.record(key, value, 0, rule, "catalog delta", findings);
    }
    catalog
}

fn names(
    old: &Catalog,
    new: &Catalog,
    volume: &Volume,
    expected: &Expectation<'_>,
    relinked: &BTreeSet<u64>,
    findings: &mut Findings,
) -> Result<()> {
    let bad = |f: &mut Findings, id, msg: &str| f.add(Invariant::Names, None, Some(id), msg.into());
    let rule = volume.name_rule();
    let mut created = BTreeSet::new();
    for drec in old.drecs.iter().filter(|d| d.is_unlinked()) {
        if volume
            .catalog()
            .get(&plain_key(drec.file_id, TYPE_INODE))?
            .is_some()
        {
            bad(
                findings,
                drec.file_id,
                "unlinked directory entry was removed without its inode",
            );
        }
    }
    for drec in &new.drecs {
        let target = volume.inode(InodeId(drec.file_id))?;
        let parent = volume.inode(InodeId(drec.dir))?;
        let canonical = rule.canonical(&drec.name);
        if (target.mode & S_IFMT) >> 12 != drec.dt
            || (parent.mode & S_IFMT) >> 12 != DT_DIR
            || (drec.sibling.is_some() && !relinked.contains(&drec.file_id))
            || (drec.is_unlinked() && target.nlink != 0)
            || (rule.hashed() && canonical.is_none_or(|n| hash(&n) != drec.field >> 10))
            || !volume
                .lookup(InodeId(drec.dir), &drec.name)?
                .is_some_and(|d| d.id.0 == drec.file_id && d.name == drec.name)
        {
            bad(
                findings,
                drec.file_id,
                "changed directory entry has an invalid name hash, target or type",
            );
        }
        if new.inodes.contains_key(&drec.file_id) && !old.inodes.contains_key(&drec.file_id) {
            created.insert((
                drec.dir,
                drec.name.as_slice(),
                drec.file_id,
                drec.sibling.is_some() && relinked.contains(&drec.file_id),
            ));
        }
    }
    let staged: BTreeSet<_> = expected
        .created
        .iter()
        .map(|e| (e.parent.0, e.name.as_slice(), e.inode.id.0))
        .collect();
    // A new inode's further links, made in the same transaction, are not creations.
    if created
        .iter()
        .filter(|&&(dir, name, id, linked)| !linked || staged.contains(&(dir, name, id)))
        .map(|&(dir, name, id, _)| (dir, name, id))
        .collect::<BTreeSet<_>>()
        != staged
    {
        findings.add(
            Invariant::Names,
            None,
            None,
            "catalog creations differ from the staged operations".into(),
        );
    }
    let mut deltas = BTreeMap::<(u64, bool), (u64, u64)>::new();
    for (records, after) in [(&old.drecs, false), (&new.drecs, true)] {
        for d in records {
            for key in std::iter::once((d.dir, true))
                .chain((!d.is_unlinked()).then_some((d.file_id, false)))
            {
                let pair = deltas.entry(key).or_default();
                let n = if after { &mut pair.1 } else { &mut pair.0 };
                *n = n.saturating_add(1);
            }
        }
    }
    for (&id, inode) in old.inodes.iter().chain(&new.inodes) {
        deltas
            .entry((id, (inode.mode & S_IFMT) >> 12 == DT_DIR))
            .or_default();
    }
    for ((id, directory), (removed, inserted)) in deltas {
        if id == ROOT_PARENT {
            continue;
        }
        // Directory link counts are represented by their primary entry. Their inode
        // count tracks children, whereas other inodes store their number of links.
        let raw = volume.catalog().get(&plain_key(id, TYPE_INODE))?;
        let after = raw
            .as_ref()
            .and_then(|v| InodeVal::ref_from_prefix(v).ok())
            .map(|(v, _)| v);
        let was = old.inodes.get(&id);
        let new_count = after.map_or(0, |i| u64::from(i.nchildren_or_nlink.get()));
        let old_count = was.map_or_else(
            || {
                if new.inodes.contains_key(&id) {
                    0
                } else {
                    new_count
                }
            },
            |i| u64::from(i.count),
        );
        let is_dir = after.is_some_and(|i| (i.mode.get() & S_IFMT) >> 12 == DT_DIR)
            || was.is_some_and(|i| (i.mode & S_IFMT) >> 12 == DT_DIR);
        let (old_count, new_count) = if is_dir && !directory {
            let existing = was.is_some() || !new.inodes.contains_key(&id);
            (u64::from(existing), u64::from(after.is_some()))
        } else {
            (old_count, new_count)
        };
        if old_count
            .checked_sub(removed)
            .and_then(|n| n.checked_add(inserted))
            != Some(new_count)
        {
            bad(
                findings,
                id,
                "inode child or link count disagrees with its directory-entry delta",
            );
        }
    }
    for (&id, inode) in &new.inodes {
        if inode.internal_flags & INODE_NO_RSRC_FORK == 0
            && let Some(key) = named_key(id, TYPE_XATTR, RESOURCE_FORK_EA_NAME)
            && volume.catalog().get(&key)?.is_none()
        {
            bad(
                findings,
                id,
                "inode without a resource fork is missing INODE_NO_RSRC_FORK",
            );
        }
        let has_name = if (inode.mode & S_IFMT) >> 12 == DT_REG && inode.count == 0 {
            let name = unlinked_name(InodeId(id));
            volume
                .lookup(InodeId(PRIV_DIR_INO_NUM), name.as_bytes())?
                .is_some_and(|d| d.id.0 == id && d.name == name.as_bytes())
        } else {
            inode.name.as_ref().is_some_and(|name| {
                volume
                    .lookup(InodeId(inode.parent), name)
                    .is_ok_and(|d| d.is_some_and(|d| d.id.0 == id && d.name == *name))
            })
        };
        if id != ROOT_DIR_INO_NUM && id != PRIV_DIR_INO_NUM && !has_name {
            bad(
                findings,
                id,
                "inode primary name does not resolve in its parent",
            );
        }
    }
    Ok(())
}

/// Changes may affect embedded attributes on inodes made by this mount. A symlink's
/// system-owned target must match the staged creation and only goes away with its inode.
fn attributes(
    old: &Catalog,
    new: &Catalog,
    volume: &Volume,
    session: &SessionExpectation<'_>,
    findings: &mut Findings,
) -> Result<()> {
    let bad =
        |f: &mut Findings, id, msg: &str| f.add(Invariant::Streams, None, Some(id), msg.into());
    let expected = session.operations;
    let previously_created = session.previously_created;
    for x in &old.xattrs {
        if session.deleted.contains(&x.oid)
            && volume
                .catalog()
                .get(&plain_key(x.oid, TYPE_INODE))?
                .is_none()
        {
            continue;
        }
        if decompression_removed(x, volume, session)? {
            continue;
        }
        let allowed = if x.name == SYMLINK_EA_NAME {
            previously_created.contains(&x.oid)
                && volume
                    .catalog()
                    .get(&plain_key(x.oid, TYPE_INODE))?
                    .is_none()
        } else {
            (previously_created.contains(&x.oid) || session.changes.attributed.contains(&x.oid))
                && user_attribute(x)
        };
        if !allowed {
            bad(
                findings,
                x.oid,
                "a protected attribute changed or was removed",
            );
        }
    }
    let targets: BTreeMap<u64, &[u8]> = expected
        .created
        .iter()
        .filter_map(|e| Some((e.inode.id.0, e.symlink.as_deref()?)))
        .collect();
    for x in &new.xattrs {
        let created = new.inodes.contains_key(&x.oid) && !old.inodes.contains_key(&x.oid);
        let allowed = if x.name == SYMLINK_EA_NAME {
            created && targets.contains_key(&x.oid)
        } else {
            (created
                || previously_created.contains(&x.oid)
                || session.changes.attributed.contains(&x.oid))
                && user_attribute(x)
        };
        if !allowed {
            bad(
                findings,
                x.oid,
                "attribute must be a user attribute of an inode the session changed, or a staged symlink target",
            );
        }
    }
    for entry in expected.created {
        let id = entry.inode.id.0;
        let is_link = entry.inode.kind == crate::FileKind::Symlink;
        match (is_link, entry.symlink.as_deref()) {
            (false, None) => continue,
            (true, Some(target)) => {
                let key = named_key(id, TYPE_XATTR, SYMLINK_EA_NAME)
                    .ok_or(crate::corrupt("symlink attribute key", id))?;
                let mut want = Vec::new();
                let len = u16::try_from(target.len().saturating_add(1)).unwrap_or(u16::MAX);
                want.extend_from_slice(
                    &(XATTR_DATA_EMBEDDED | XATTR_FILE_SYSTEM_OWNED).to_le_bytes(),
                );
                want.extend_from_slice(&len.to_le_bytes());
                want.extend_from_slice(target);
                want.push(0);
                if volume.catalog().get(&key)?.as_deref() != Some(want.as_slice()) {
                    bad(
                        findings,
                        id,
                        "symlink target attribute differs from the staged target",
                    );
                }
            }
            _ => bad(
                findings,
                id,
                "staged symlink target and inode type disagree",
            ),
        }
    }
    Ok(())
}

/// Whether `x` is a compression attribute that a staged rewrite of its file as an
/// ordinary one removed: `com.apple.decmpfs` or the resource fork, now gone, of a file
/// the candidate no longer holds compressed.
fn decompression_removed(
    x: &XattrRec,
    volume: &Volume,
    session: &SessionExpectation<'_>,
) -> Result<bool> {
    if x.name != DECMPFS_EA_NAME && x.name != RESOURCE_FORK_EA_NAME
        || !session
            .file_updates
            .iter()
            .any(|file| file.decompressed && file.inode.0 == x.oid)
    {
        return Ok(false);
    }
    let key =
        named_key(x.oid, TYPE_XATTR, &x.name).ok_or(crate::corrupt("attribute key", x.oid))?;
    Ok(volume.catalog().get(&key)?.is_none() && !volume.inode(InodeId(x.oid))?.is_compressed())
}

/// An attribute the writer may change: embedded, or in a stream with the flags macOS
/// gives a user attribute's stream, and not one the file system or compression owns.
fn user_attribute(x: &XattrRec) -> bool {
    let layout = match x.stream {
        None => x.flags == XATTR_DATA_EMBEDDED,
        Some(_) => x.flags == XATTR_DATA_STREAM | XATTR_STREAM_FLAG_0X10,
    };
    layout
        && x.name != DECMPFS_EA_NAME
        && x.name != RESOURCE_FORK_EA_NAME
        && !x.name.starts_with(b"com.apple.fs.")
}

/// The bit macOS sets beside `XATTR_DATA_STREAM` on a user attribute's stream, which the
/// reference does not define (docs/format/census/setxattr-large.md).
const XATTR_STREAM_FLAG_0X10: u16 = 0x0010;

/// The attribute streams a commit adds and those it stops using.
struct AttributeStreams {
    added: BTreeSet<u64>,
    removed: BTreeSet<u64>,
}

/// Attribute streams keep no stream-id record. A new one has a fresh identifier, its
/// extents cover its allocation from offset 0, its size fits in it and its byte counters
/// are zero, and on an encrypted volume it has the volume's default crypto identifier. A
/// stream an attribute no longer names must lose its extents, which the caller checks.
fn attribute_streams(
    old: &Catalog,
    new: &Catalog,
    committed: &ApfsSuperblock,
    session: &SessionExpectation<'_>,
    findings: &mut Findings,
) -> AttributeStreams {
    let encrypted = committed.fs_flags.get() & FS_UNENCRYPTED == 0;
    let named = |catalog: &Catalog| -> BTreeMap<(u64, Vec<u8>), u64> {
        catalog
            .xattrs
            .iter()
            .filter_map(|x| Some(((x.oid, x.name.clone()), x.stream?.xattr_obj_id.get())))
            .collect()
    };
    let (before, after) = (named(old), named(new));
    let mut streams = AttributeStreams {
        added: BTreeSet::new(),
        removed: BTreeSet::new(),
    };
    for (key, &stream) in &before {
        let changed = session.changes.attributed.contains(&key.0)
            || session.previously_created.contains(&key.0);
        if changed && after.get(key) != Some(&stream) {
            streams.removed.insert(stream);
        }
    }
    for x in &new.xattrs {
        let Some(ds) = x.stream else { continue };
        let stream = ds.xattr_obj_id.get();
        if before.get(&(x.oid, x.name.clone())) == Some(&stream) {
            continue;
        }
        let extents = new
            .extents
            .get(&stream)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut at = 0u64;
        let contiguous = extents.iter().all(|e| {
            let fine = e.logical == at && e.phys != 0;
            at = at.saturating_add(e.len);
            fine
        });
        let d = &ds.dstream;
        let crypto = if encrypted { CRYPTO_SW_ID } else { 0 };
        if stream < committed.next_obj_id.get()
            || new.stream_ids.contains_key(&stream)
            || !contiguous
            || at != d.alloced_size.get()
            || d.size.get() > at
            || d.size.get() == 0
            || d.total_bytes_written.get() != 0
            || d.total_bytes_read.get() != 0
            || d.default_crypto_id.get() != crypto
        {
            findings.add(
                Invariant::Streams,
                None,
                Some(x.oid),
                format!(
                    "new attribute stream {stream} of {:?} has an invalid identity, extents or counters",
                    String::from_utf8_lossy(&x.name)
                ),
            );
        }
        streams.added.insert(stream);
    }
    streams
}

/// `XATTR_FILE_SYSTEM_OWNED`: an attribute the file system maintains, such as a
/// symlink's target.
const XATTR_FILE_SYSTEM_OWNED: u16 = 0x0004;

fn counters(sb: &ApfsSuperblock, records: &Catalog) -> [(u64, u64); 4] {
    let mut result = [
        (sb.num_files.get(), 0u64),
        (sb.num_directories.get(), 0),
        (sb.num_symlinks.get(), 0),
        (sb.num_other_fsobjects.get(), 0),
    ];
    for (&id, inode) in &records.inodes {
        let [file, dir, link, other] = &mut result;
        let (_, count) = match (inode.mode & S_IFMT) >> 12 {
            DT_REG if inode.count == 0 => continue,
            DT_REG => file,
            DT_DIR if id == ROOT_DIR_INO_NUM || id == PRIV_DIR_INO_NUM => continue,
            DT_DIR => dir,
            10 => link,
            _ => other,
        };
        *count = count.saturating_add(1);
    }
    result
}

/// The data blocks of `catalog`'s extents. On an encrypted volume an extent with data
/// needs flag 0x01 and a nonzero `crypto_id`, its tweak; a hole, and every extent of a
/// plain volume, has neither (docs/format/encrypted-extents.md). Whether the tweak is
/// right only reading the data back shows, which `operations` does.
type WeightedRuns = Vec<(u64, u64, i64)>;

fn data_runs(catalog: &Catalog, bs: u64, encrypted: bool, findings: &mut Findings) -> WeightedRuns {
    let mut blocks = Vec::new();
    for (&id, extents) in &catalog.extents {
        for e in extents {
            let flagged = e.flags & FILE_EXTENT_CRYPTO_FLAG != 0;
            let fine = if encrypted && e.phys != 0 {
                flagged && e.crypto_id != 0
            } else {
                !flagged && e.crypto_id == 0
            };
            if !fine {
                findings.add(
                    Invariant::Crypto,
                    Some(e.phys),
                    Some(id),
                    if encrypted && e.phys != 0 {
                        "encrypted extent lacks its crypto flag or tweak".into()
                    } else {
                        "plaintext extent or hole has a crypto flag or tweak".into()
                    },
                );
            }
            if e.len == 0
                || !e.len.is_multiple_of(bs)
                || !e.logical.is_multiple_of(bs)
                || e.logical.checked_add(e.len).is_none()
            {
                findings.add(
                    Invariant::Streams,
                    Some(e.phys),
                    Some(id),
                    "invalid file extent bounds".into(),
                );
            }
            if e.phys != 0 {
                blocks.push((e.phys, e.len.div_ceil(bs), 1));
            }
        }
    }
    blocks
}

fn physical_runs(records: &[&Raw], findings: &mut Findings) -> WeightedRuns {
    let mut runs = Vec::new();
    for (key, value) in records.iter().copied() {
        let Some((start, TYPE_EXTENT, [])) = split_key(key) else {
            findings.add(
                Invariant::Trees,
                None,
                None,
                "malformed extent-reference key".into(),
            );
            continue;
        };
        let Ok(value) = PhysicalExtentVal::ref_from_bytes(value) else {
            findings.add(
                Invariant::Allocation,
                Some(start),
                None,
                "invalid physical extent record".into(),
            );
            continue;
        };
        let len = value.len_and_kind.get() & PEXT_LEN_MASK;
        let count = value.refcnt.get();
        if start == 0
            || len == 0
            || start.checked_add(len).is_none()
            || value.len_and_kind.get() & !PEXT_LEN_MASK != PHYSICAL_EXTENT_NEW
            || count == 0
            || i32::try_from(count).is_err()
        {
            findings.add(
                Invariant::Allocation,
                Some(start),
                None,
                "invalid physical extent or reference count".into(),
            );
        }
        runs.push((start, len, i64::from(count)));
    }
    let merged = merge(runs.iter().map(|&(start, len, _)| (start, len)));
    if merged
        .iter()
        .map(|&(_, len)| len)
        .fold(0, u64::saturating_add)
        != runs
            .iter()
            .map(|&(_, len, _)| len)
            .fold(0, u64::saturating_add)
    {
        findings.add(
            Invariant::Allocation,
            None,
            None,
            "physical extent records overlap".into(),
        );
    }
    runs
}

/// The sibling links and maps a commit changes are exactly those its changed directory
/// entries imply: each entry with a sibling id has a link from its inode and that id to
/// its parent and name, and a map from the id to the inode. Entries may change only on
/// inodes the session deleted names of or relinked.
fn siblings(
    old: &Catalog,
    new: &Catalog,
    deleted: &BTreeSet<u64>,
    relinked: &BTreeSet<u64>,
    findings: &mut Findings,
) {
    type Links = BTreeMap<(u64, u64), (u64, Vec<u8>)>;
    let implied = |catalog: &Catalog| -> Links {
        catalog
            .drecs
            .iter()
            .filter(|d| deleted.contains(&d.file_id) || relinked.contains(&d.file_id))
            .filter_map(|d| Some(((d.file_id, d.sibling?), (d.dir, d.name.clone()))))
            .collect()
    };
    let (before, after) = (implied(old), implied(new));
    let mut links = (Links::new(), Links::new());
    let mut maps = (BTreeMap::new(), BTreeMap::new());
    for key in before.keys().chain(after.keys()) {
        let (was, now) = (before.get(key), after.get(key));
        if was == now {
            continue;
        }
        if let Some(value) = was {
            links.0.insert(*key, value.clone());
        }
        if let Some(value) = now {
            links.1.insert(*key, value.clone());
        }
        let (had, has) = (
            before.contains_key(key).then_some(key.0),
            after.contains_key(key).then_some(key.0),
        );
        if had != has {
            if let Some(file) = had {
                maps.0.insert(key.1, file);
            }
            if let Some(file) = has {
                maps.1.insert(key.1, file);
            }
        }
    }
    if links.0 != old.sibling_links
        || links.1 != new.sibling_links
        || maps.0 != old.sibling_maps
        || maps.1 != new.sibling_maps
    {
        findings.add(
            Invariant::Names,
            None,
            None,
            "sibling records disagree with the changed names".into(),
        );
    }
}

fn stream_changes(
    old: &Catalog,
    new: &Catalog,
    session: &SessionExpectation<'_>,
    findings: &mut Findings,
) -> Result<BTreeSet<u64>> {
    let mut changes = BTreeMap::<u64, i64>::new();
    let mut changed = |id: u64, delta: i64| -> Result<()> {
        let count = changes.entry(id).or_default();
        *count = count
            .checked_add(delta)
            .ok_or(crate::corrupt("stream references", id))?;
        Ok(())
    };
    for (&id, inode) in &old.inodes {
        if session.deleted.contains(&id) && !new.inodes.contains_key(&id) && inode.stream.is_some()
        {
            changed(inode.private_id, -1)?;
        }
    }
    for file in session.file_updates {
        let original = file.original_stream;
        let updated = (file.size != 0).then_some(file.stream);
        if original != updated {
            if let Some(stream) = original {
                changed(stream, -1)?;
            }
            if let Some(stream) = updated {
                changed(stream, 1)?;
            }
        }
    }
    let mut removed = BTreeSet::new();
    for (stream, delta) in changes.into_iter().filter(|(_, delta)| *delta != 0) {
        let before = old.stream_ids.get(&stream).copied().unwrap_or_default();
        let after = new.stream_ids.get(&stream).copied().unwrap_or_default();
        if i64::from(before).checked_add(delta) != Some(i64::from(after)) {
            findings.add(
                Invariant::Streams,
                None,
                Some(stream),
                "stream count disagrees with the changes in inode references".into(),
            );
        }
        if after == 0 {
            removed.insert(stream);
        }
    }
    Ok(removed)
}
