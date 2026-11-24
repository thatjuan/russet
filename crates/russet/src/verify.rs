//! `russet verify`: walk a volume through the library and compare it with a fixture
//! manifest (see `fixtures/README.md`). This part checks metadata; content hashes,
//! attributes and compressed files are counted as not yet checked until #7 and #9.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use russet_core::{FileKind, Inode, InodeId, Result, Volume};
use serde_json::Value;

/// `UF_COMPRESSED`: the file's data is in a decmpfs attribute or its resource fork.
const UF_COMPRESSED: u32 = 0x20;
/// macOS's "unknown" owner. macOS shows files it owns as owned by whoever looks, so the
/// manifest records the generating user instead.
const UNKNOWN_OWNER: u32 = 99;

/// What the walk found at one path.
struct Found {
    inode: Inode,
    target: Option<Vec<u8>>,
}

/// The outcome of a comparison: one line per difference, and the counts of entries
/// whose content, attributes or compressed size are left for later issues.
#[derive(Default)]
pub struct Report {
    pub differences: Vec<String>,
    pub checked: usize,
    pub content_unchecked: usize,
    pub xattrs_unchecked: usize,
    pub compressed_unchecked: usize,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for line in &self.differences {
            writeln!(f, "{line}")?;
        }
        write!(
            f,
            "{} entries checked, {} differences; not yet checked: {} content hashes, \
             {} attribute sets, {} compressed file sizes",
            self.checked,
            self.differences.len(),
            self.content_unchecked,
            self.xattrs_unchecked,
            self.compressed_unchecked,
        )
    }
}

/// Compares `volume` with the parsed manifest.
pub fn verify(volume: &Volume, manifest: &Value) -> Result<Report> {
    let mut found = BTreeMap::new();
    walk(volume, volume.root(), &mut Vec::new(), &mut found)?;

    let mut report = Report::default();
    let entries = manifest["entries"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    for want in entries {
        let path = want["path"].as_str().unwrap_or_default();
        let Some(have) = found.remove(path.as_bytes()) else {
            report.differences.push(format!("{path}: missing"));
            continue;
        };
        report.checked += 1;
        compare(path, want, &have, &mut report);
    }
    for path in found.keys() {
        let path = String::from_utf8_lossy(path);
        report
            .differences
            .push(format!("{path}: not in the manifest"));
    }
    Ok(report)
}

/// Collects every entry below `dir`, keyed by its path from the root.
fn walk(
    volume: &Volume,
    dir: InodeId,
    prefix: &mut Vec<u8>,
    found: &mut BTreeMap<Vec<u8>, Found>,
) -> Result<()> {
    let mut entries = Vec::new();
    volume.read_dir(dir, None, &mut |entry, _| {
        entries.push(entry.clone());
        true
    })?;
    for entry in entries {
        let len = prefix.len();
        if len > 0 {
            prefix.push(b'/');
        }
        prefix.extend_from_slice(&entry.name);
        let inode = volume.inode(entry.id)?;
        let target = match inode.kind {
            FileKind::Symlink => Some(volume.read_link(entry.id)?),
            _ => None,
        };
        if inode.kind == FileKind::Dir {
            walk(volume, entry.id, prefix, found)?;
        }
        found.insert(prefix.clone(), Found { inode, target });
        prefix.truncate(len);
    }
    Ok(())
}

fn compare(path: &str, want: &Value, have: &Found, report: &mut Report) {
    let inode = &have.inode;
    let mut diff = String::new();
    let mut check = |field: &str, want: &Value, have: Value| {
        if *want != have {
            let _ = write!(diff, " {field}: manifest {want}, volume {have};");
        }
    };
    let kind = match inode.kind {
        FileKind::File => "file",
        FileKind::Dir => "dir",
        FileKind::Symlink => "symlink",
        FileKind::Fifo => "fifo",
        FileKind::Socket => "socket",
        FileKind::CharDev => "chardev",
        FileKind::BlockDev => "blockdev",
    };
    check("type", &want["type"], kind.into());
    check("mode", &want["mode"], (inode.mode & 0o7777).into());
    let owner = |want: &Value, have: u32| match have {
        UNKNOWN_OWNER => want.clone(),
        id => id.into(),
    };
    check("uid", &want["uid"], owner(&want["uid"], inode.uid));
    check("gid", &want["gid"], owner(&want["gid"], inode.gid));
    check("nlink", &want["nlink"], inode.nlink.into());
    check("inode", &want["inode"], inode.id.0.into());
    check("mtime_ns", &want["mtime_ns"], inode.mtime_ns.into());
    let target = have.target.as_deref().map(String::from_utf8_lossy);
    check("symlink_target", &want["symlink_target"], target.into());

    let compressed = inode.bsd_flags & UF_COMPRESSED != 0;
    if inode.kind == FileKind::File {
        if compressed {
            report.compressed_unchecked += 1;
        } else {
            check("size", &want["size"], inode.size.into());
        }
        report.content_unchecked += 1;
    }
    if want["xattrs"].as_object().is_some_and(|x| !x.is_empty()) {
        report.xattrs_unchecked += 1;
    }
    if !diff.is_empty() {
        report.differences.push(format!("{path}:{diff}"));
    }
}
