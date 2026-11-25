//! Compare the changed catalog records with the committed ones. In particular,
//! a directory with thousands of entries needs its changed entries and count
//! checked, without reading the rest of the directory.

use crate::catalog::{named_key, plain_key};
use crate::data::Mapping;
use crate::ondisk::ApfsSuperblock;
use crate::ondisk::catalog::{CRYPTO_SW_ID, DECMPFS_EA_NAME, SYMLINK_EA_NAME};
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
    names(&old, &new, volume, expected, findings)?;
    attributes(&old, &new, volume, expected, previously_created, findings)?;
    for id in old
        .drecs
        .iter()
        .map(|d| d.file_id)
        .chain(old.extents.keys().copied())
    {
        if !previously_created.contains(&id) {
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
    let removed = subtract(&old_data, &new_data);
    let added = subtract(&new_data, &old_data);
    if removed != subtract(&old_phys, &new_phys) || added != subtract(&new_phys, &old_phys) {
        findings.add(
            Invariant::Allocation,
            None,
            None,
            "file extents disagree with the changes in the extent-reference tree".into(),
        );
    }
    let mut streams = BTreeMap::new();
    for (&id, inode) in &new.inodes {
        let changed = old.inodes.get(&id).is_none_or(|before| {
            before.private_id != inode.private_id
                || before.stream.as_ref().map(zerocopy::IntoBytes::as_bytes)
                    != inode.stream.as_ref().map(zerocopy::IntoBytes::as_bytes)
        });
        if (changed || new.extents.contains_key(&inode.private_id))
            && let Some(ds) = inode.stream
        {
            streams.insert(inode.private_id, ds);
        }
    }
    for &stream in new.extents.keys().chain(old.extents.keys()) {
        if !streams.contains_key(&stream) && !old.inodes.contains_key(&stream) {
            findings.add(
                Invariant::Streams,
                None,
                Some(stream),
                "changed file extent has no changed owning inode and stream".into(),
            );
        }
    }
    // Read only the streams whose records changed. Unchanged streams may be large.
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
        new.check_stream(stream, ds, "candidate", findings);
    }
    let mut hashed = Vec::new();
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

fn records(changed: &[&Raw], rule: NameRule, findings: &mut Findings) -> Catalog {
    let mut catalog = Catalog::default();
    for (key, value) in changed.iter().copied() {
        // The step A writer changes these records. Refuse a new record family
        // until its cross-record delta checks are implemented.
        if !matches!(
            split_key(key),
            Some((
                _,
                TYPE_INODE | TYPE_DIR_REC | TYPE_FILE_EXTENT | TYPE_DSTREAM_ID | TYPE_XATTR,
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
            || drec.sibling.is_some()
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
            created.insert((drec.dir, drec.name.as_slice(), drec.file_id));
        }
    }
    let staged = expected
        .created
        .iter()
        .map(|e| (e.parent.0, e.name.as_slice(), e.inode.id.0))
        .collect();
    if created != staged {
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
    expected: &Expectation<'_>,
    previously_created: &BTreeSet<u64>,
    findings: &mut Findings,
) -> Result<()> {
    let bad =
        |f: &mut Findings, id, msg: &str| f.add(Invariant::Streams, None, Some(id), msg.into());
    for x in &old.xattrs {
        let allowed = if x.name == SYMLINK_EA_NAME {
            volume
                .catalog()
                .get(&plain_key(x.oid, TYPE_INODE))?
                .is_none()
        } else {
            user_attribute(x)
        };
        if !previously_created.contains(&x.oid) || !allowed {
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
            (created || previously_created.contains(&x.oid)) && user_attribute(x)
        };
        if !allowed {
            bad(
                findings,
                x.oid,
                "attribute must be an embedded value on a session-created inode or a staged symlink target",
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

fn user_attribute(x: &XattrRec) -> bool {
    x.flags == XATTR_DATA_EMBEDDED && x.name != DECMPFS_EA_NAME && x.name != RESOURCE_FORK_EA_NAME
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
fn data_runs(catalog: &Catalog, bs: u64, encrypted: bool, findings: &mut Findings) -> Runs {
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
                blocks.push((e.phys, e.len.div_ceil(bs)));
            }
        }
    }
    single_owner(blocks, findings)
}

fn physical_runs(records: &[&Raw], findings: &mut Findings) -> Runs {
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
        let len = le_u64(value) & PEXT_LEN_MASK;
        let count = value
            .get(16..20)
            .and_then(|n| n.first_chunk::<4>())
            .copied()
            .map(i32::from_le_bytes);
        if start == 0 || len == 0 || start.checked_add(len).is_none() || count != Some(1) {
            findings.add(
                Invariant::Allocation,
                Some(start),
                None,
                "invalid physical extent or reference count".into(),
            );
        }
        runs.push((start, len));
    }
    single_owner(runs, findings)
}

fn single_owner(runs: Runs, findings: &mut Findings) -> Runs {
    let count = |r: &Runs| r.iter().map(|r| r.1).fold(0u64, u64::saturating_add);
    let merged = merge(runs.iter().copied());
    if count(&merged) != count(&runs) {
        findings.add(
            Invariant::Allocation,
            None,
            None,
            "changed data blocks are referenced more than once".into(),
        );
    }
    merged
}
