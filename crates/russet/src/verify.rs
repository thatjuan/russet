//! `russet verify`: walk a volume through the library and compare it with a fixture
//! manifest (see `fixtures/README.md`): metadata, the SHA-256 of each file's content and
//! each attribute's size and SHA-256, each compressed file's decmpfs type, and what a
//! lookup of each name in its other case and normalisation form finds.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use russet_core::device::AlignedBuf;
use russet_core::{FileKind, Inode, InodeId, Result, Volume};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Stored attributes that macOS's `listxattr`, which wrote the manifests, does not list:
/// the ACL macOS keeps on some directories (seen on `.fseventsd` in `enc-new`).
const UNLISTED_XATTRS: &[&[u8]] = &[b"com.apple.system.Security"];
/// File content and attributes are read in steps of this many bytes.
const STEP: usize = 1 << 20;
/// macOS's "unknown" owner. macOS shows files it owns as owned by whoever looks, so the
/// manifest records the generating user instead.
const UNKNOWN_OWNER: u32 = 99;

/// What the walk found at one path.
struct Found {
    /// The directory the entry was found in.
    parent: InodeId,
    inode: Inode,
    target: Option<Vec<u8>>,
}

/// The outcome of a comparison: one line per difference, the number of entries
/// compared, and how many of them were compressed files.
#[derive(Default)]
pub struct Report {
    pub differences: Vec<String>,
    pub checked: usize,
    pub compressed: usize,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for line in &self.differences {
            writeln!(f, "{line}")?;
        }
        write!(
            f,
            "{} entries checked ({} compressed), {} differences",
            self.checked,
            self.compressed,
            self.differences.len(),
        )
    }
}

/// Compares `volume` with the parsed manifest.
pub fn verify(volume: &Volume, manifest: &Value) -> Result<Report> {
    let mut found = BTreeMap::new();
    walk(volume, volume.root(), &mut Vec::new(), &mut found)?;

    let mut report = Report::default();
    let mut buf = AlignedBuf::zeroed(STEP);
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
        compare(volume, path, want, &have, &mut buf, &mut report);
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
        let parent = dir;
        found.insert(
            prefix.clone(),
            Found {
                parent,
                inode,
                target,
            },
        );
        prefix.truncate(len);
    }
    Ok(())
}

fn compare(
    volume: &Volume,
    path: &str,
    want: &Value,
    have: &Found,
    buf: &mut [u8],
    report: &mut Report,
) {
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
    // A manifest written from a model (`russet_model`) has `null` for an inode number or
    // time the model does not predict; it matches anything.
    let mut check_known = |field: &str, want: &Value, have: Value| {
        if !want.is_null() {
            check(field, want, have);
        }
    };
    check_known("inode", &want["inode"], inode.id.0.into());
    check_known("mtime_ns", &want["mtime_ns"], inode.mtime_ns.into());
    // Fields that manifests written before they were added do not have.
    let entry = want.as_object();
    let field = |name: &str| entry.and_then(|e| e.get(name)).unwrap_or(&Value::Null);
    check_known("atime_ns", field("atime_ns"), inode.atime_ns.into());
    check_known("ctime_ns", field("ctime_ns"), inode.ctime_ns.into());
    check_known("btime_ns", field("btime_ns"), inode.crtime_ns.into());
    let mut check_present = |field: &str, have: Value| {
        if let Some(want) = entry.and_then(|e| e.get(field)) {
            check(field, want, have);
        }
    };
    check_present("flags", inode.bsd_flags.into());
    // A device's major and minor numbers, which manifests record for device nodes.
    check_present(
        "rdev",
        inode
            .rdev
            .map(russet_core::catalog::device_numbers)
            .map(|(major, minor)| Value::from(vec![major, minor]))
            .unwrap_or(Value::Null),
    );
    for field in ["other_case", "other_form"] {
        check_present(field, lookup(volume, have.parent, &want[field]));
    }
    let target = have.target.as_deref().map(String::from_utf8_lossy);
    check("symlink_target", &want["symlink_target"], target.into());

    report.compressed += usize::from(inode.is_compressed());
    check(
        "decmpfs_type",
        &want["decmpfs_type"],
        inode.compression.into(),
    );
    if inode.kind == FileKind::File {
        check("size", &want["size"], inode.size.into());
        let content = hash(buf, |offset, buf| volume.read(inode.id, offset, buf));
        check("sha256", &want["sha256"], content.into());
    }
    check("xattrs", &want["xattrs"], xattrs(volume, inode.id, buf));
    if !diff.is_empty() {
        report.differences.push(format!("{path}:{diff}"));
    }
}

/// What looking up the spelling the manifest names (`{"name": ..}`) in `dir` finds, in
/// the manifest's form: `{"name": .., "found": <stored name or null>}`, or `null` when
/// the manifest has no spelling to try.
fn lookup(volume: &Volume, dir: InodeId, want: &Value) -> Value {
    let Some(name) = want["name"].as_str() else {
        return Value::Null;
    };
    let found: Value = match volume.lookup(dir, name.as_bytes()) {
        Ok(entry) => entry
            .map(|e| String::from_utf8_lossy(&e.name).into_owned())
            .into(),
        Err(err) => format!("error: {err}").into(),
    };
    json!({ "name": name, "found": found })
}

/// Each attribute's size and SHA-256, as the manifest records them.
fn xattrs(volume: &Volume, id: InodeId, buf: &mut [u8]) -> Value {
    let names = match volume.xattr_names(id) {
        Ok(names) => names,
        Err(err) => return format!("error: {err}").into(),
    };
    let mut out = Map::new();
    for name in names
        .iter()
        .filter(|n| !UNLISTED_XATTRS.contains(&n.as_slice()))
    {
        let mut size = 0u64;
        let sha256 = hash(buf, |offset, buf| {
            let n = volume.xattr_read(id, name, offset, buf)?;
            size += n as u64;
            Ok(n)
        });
        let entry = json!({ "size": size, "sha256": sha256 });
        out.insert(String::from_utf8_lossy(name).into_owned(), entry);
    }
    out.into()
}

/// The hex SHA-256 of what `read` returns from offset 0 on, read through `buf`, or the
/// error that stopped it.
fn hash(buf: &mut [u8], mut read: impl FnMut(u64, &mut [u8]) -> Result<usize>) -> String {
    let mut sha = Sha256::new();
    let mut offset = 0u64;
    loop {
        match read(offset, buf) {
            Ok(0) => break,
            Ok(n) => {
                sha.update(&buf[..n]);
                offset += n as u64;
            }
            Err(err) => return format!("error: {err}"),
        }
    }
    sha.finalize().iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}
