use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::sync::Arc;

use russet_core::device::AlignedBuf;
use russet_core::names::NameRule;
use russet_core::{Container, FileKind, Inode, InodeId, MemDevice, Volume, VolumeKey, check};
use russet_model::{Kind, ManifestEntry, Model, NodeId, ROOT};
use sha2::{Digest, Sha256};

use super::CrashState;

#[derive(Debug)]
pub enum Verdict {
    Before,
    After,
    /// Both models describe the same observed state, as in a no-op commit.
    Both,
    Replay(io::Error),
    Read(String),
    Check(check::Report),
    Tree {
        before: String,
        after: String,
    },
    LostSync {
        path: String,
    },
    /// A marker the workload wrote as plaintext is in the state's bytes at `offset`: on
    /// an encrypted volume, plaintext reached the disk.
    Plaintext {
        offset: u64,
    },
}

impl Verdict {
    pub fn passed(&self) -> bool {
        matches!(self, Self::Before | Self::After | Self::Both)
    }
}

/// Judges one state on an unencrypted volume. `synced` lists paths whose fsync has
/// returned at this cut, with their promised content taken from `after`. For a log
/// with workload markers, the runner supplies the content at each actual return.
pub fn judge(state: &CrashState<'_>, before: &Model, after: &Model, synced: &[&str]) -> Verdict {
    Judge::new(before, after).judge(state, synced)
}

/// Prepared expectations for repeated comparisons of the same candidate commit.
pub struct Judge<'a> {
    before: ExpectedTree,
    after: ExpectedTree,
    candidate: &'a Model,
    keys: &'a [(usize, VolumeKey)],
}

impl<'a> Judge<'a> {
    pub fn new(before: &Model, after: &'a Model) -> Self {
        Self {
            before: ExpectedTree::new(before),
            after: ExpectedTree::new(after),
            candidate: after,
            keys: &[],
        }
    }

    pub fn with_keys(mut self, keys: &'a [(usize, VolumeKey)]) -> Self {
        self.keys = keys;
        self
    }

    pub fn judge(&self, state: &CrashState<'_>, synced: &[&str]) -> Verdict {
        let mut promises = Vec::new();
        for path in synced {
            let Some(promise) = Promise::new(self.candidate, path) else {
                return Verdict::LostSync {
                    path: (*path).to_owned(),
                };
            };
            promises.push(promise);
        }
        self.judge_device(state.materialize(), &promises)
    }

    pub(super) fn judge_device<'p>(
        &self,
        device: io::Result<Arc<MemDevice>>,
        promises: impl IntoIterator<Item = &'p Promise>,
    ) -> Verdict {
        let device = match device {
            Ok(device) => device,
            Err(err) => return Verdict::Replay(err),
        };
        let container = match Container::open(device) {
            Ok(container) => Arc::new(container),
            Err(err) => return Verdict::Read(err.to_string()),
        };
        let report = check::full(&container, self.keys);
        if !report.is_clean() || !report.notes.is_empty() {
            return Verdict::Check(report);
        }
        let infos = match container.volumes() {
            Ok(infos) => infos,
            Err(err) => return Verdict::Read(err.to_string()),
        };
        let [info] = infos.as_slice() else {
            return Verdict::Read(format!("expected one volume, found {}", infos.len()));
        };
        let key = self
            .keys
            .iter()
            .find(|(index, _)| *index == info.index)
            .map(|(_, key)| VolumeKey::from_bytes(*key.bytes()));
        let volume = match Volume::open(container, info, key, None) {
            Ok(volume) => volume,
            Err(err) => return Verdict::Read(err.to_string()),
        };
        let found = match Observed::walk(&volume) {
            Ok(found) => found,
            Err(err) => return Verdict::Read(err),
        };
        let tree = match (self.before.compare(&found), self.after.compare(&found)) {
            (None, Some(_)) => Verdict::Before,
            (Some(_), None) => Verdict::After,
            (None, None) => Verdict::Both,
            (Some(before), Some(after)) => return Verdict::Tree { before, after },
        };
        if let Some(promise) = promises.into_iter().find(|p| !p.holds_in(&found)) {
            return Verdict::LostSync {
                path: promise.path.clone(),
            };
        }
        tree
    }
}

/// A model projected to the tree the reader must observe, shared by test harnesses.
pub struct ExpectedTree {
    rule: NameRule,
    entries: Vec<(ManifestEntry, NodeId)>,
}

impl ExpectedTree {
    pub fn new(model: &Model) -> Self {
        Self {
            rule: model.rule(),
            entries: model
                .entries()
                .into_iter()
                .zip(model.paths())
                .map(|(entry, (_, id))| (entry, id))
                .collect(),
        }
    }

    pub fn check(&self, volume: &Volume) -> Result<(), String> {
        let found = Observed::walk(volume)?;
        self.compare(&found).map_or(Ok(()), Err)
    }

    /// The first difference, including the equivalence classes of hard-linked names.
    fn compare(&self, found: &Observed) -> Option<String> {
        if self.rule != found.rule {
            return Some("the volume's name rule differs".into());
        }
        if self.entries.len() != found.paths.len() {
            return Some(format!(
                "expected {} paths, found {}",
                self.entries.len(),
                found.paths.len()
            ));
        }
        let mut disk_ids = HashMap::new();
        let mut model_ids = HashMap::new();
        for (want, node) in &self.entries {
            let Some(have) = found.at(want.path.as_bytes()) else {
                return Some(format!("{}: missing", want.path));
            };
            if disk_ids
                .insert(*node, have.inode.id)
                .is_some_and(|id| id != have.inode.id)
                || model_ids
                    .insert(have.inode.id, *node)
                    .is_some_and(|id| id != *node)
            {
                return Some(format!("{}: hard links differ", want.path));
            }
            if let Some(field) = have.difference(want) {
                return Some(format!("{}: {field}", want.path));
            }
        }
        None
    }
}

struct Observed {
    rule: NameRule,
    paths: BTreeMap<Vec<u8>, InodeId>,
    inodes: HashMap<InodeId, ObservedInode>,
}

impl Observed {
    fn walk(volume: &Volume) -> Result<Self, String> {
        let mut paths = BTreeMap::new();
        let mut inodes = HashMap::new();
        let mut dirs = HashSet::new();
        let mut pending = vec![(volume.root(), Vec::<u8>::new())];
        let mut buf = AlignedBuf::zeroed(64 * 1024);
        while let Some((dir, prefix)) = pending.pop() {
            if !dirs.insert(dir) {
                return Err(format!("directory {} is reachable more than once", dir.0));
            }
            let mut entries = Vec::new();
            volume
                .read_dir(dir, None, &mut |entry, _| {
                    entries.push(entry.clone());
                    true
                })
                .map_err(|err| err.to_string())?;
            for entry in entries {
                let mut path = prefix.clone();
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(&entry.name);
                if let std::collections::hash_map::Entry::Vacant(slot) = inodes.entry(entry.id) {
                    let inode = ObservedInode::read(volume, entry.id, &mut buf)
                        .map_err(|err| format!("{}: {err}", String::from_utf8_lossy(&path)))?;
                    slot.insert(inode);
                }
                if entry.kind == FileKind::Dir {
                    pending.push((entry.id, path.clone()));
                }
                if paths.insert(path, entry.id).is_some() {
                    return Err(format!(
                        "duplicate directory entry for inode {}",
                        entry.id.0
                    ));
                }
            }
        }
        Ok(Self {
            rule: volume.name_rule(),
            paths,
            inodes,
        })
    }

    fn at(&self, path: &[u8]) -> Option<&ObservedInode> {
        self.inodes.get(self.paths.get(path)?)
    }
}

struct ObservedInode {
    inode: Inode,
    sha256: Option<String>,
    target: Option<Vec<u8>>,
    xattrs: BTreeMap<Vec<u8>, (u64, String)>,
}

impl ObservedInode {
    fn read(volume: &Volume, id: InodeId, buf: &mut [u8]) -> russet_core::Result<Self> {
        let inode = volume.inode(id)?;
        let sha256 = if inode.kind == FileKind::File {
            let (_, sha256) = hash(buf, |offset, buf| volume.read(id, offset, buf))?;
            Some(sha256)
        } else {
            None
        };
        let target = (inode.kind == FileKind::Symlink)
            .then(|| volume.read_link(id))
            .transpose()?;
        let mut xattrs = BTreeMap::new();
        for name in volume.xattr_names(id)? {
            // The fixture manifests project listxattr, as in `russet verify`.
            if name != b"com.apple.system.Security" {
                let value = hash(buf, |offset, buf| volume.xattr_read(id, &name, offset, buf))?;
                xattrs.insert(name, value);
            }
        }
        Ok(Self {
            inode,
            sha256,
            target,
            xattrs,
        })
    }

    fn difference(&self, want: &ManifestEntry) -> Option<&'static str> {
        let inode = &self.inode;
        let kind = match inode.kind {
            FileKind::File => "file",
            FileKind::Dir => "dir",
            FileKind::Symlink => "symlink",
            FileKind::Fifo => "fifo",
            FileKind::Socket => "socket",
            FileKind::CharDev => "chardev",
            FileKind::BlockDev => "blockdev",
        };
        let same_time = |time: Option<i64>, actual| time.is_none_or(|t| t == actual);
        let xattrs_match = self.xattrs.len() == want.xattrs.len()
            && want.xattrs.iter().all(|(name, attr)| {
                self.xattrs
                    .get(name.as_bytes())
                    .is_some_and(|(size, sha256)| *size == attr.size && *sha256 == attr.sha256)
            });
        let rdev = inode
            .rdev
            .map(russet_core::catalog::device_numbers)
            .map(|(major, minor)| [major, minor]);
        let fields = [
            (kind == want.kind, "type differs"),
            (rdev == want.rdev, "device number differs"),
            (inode.mode & 0o7777 == want.mode, "mode differs"),
            (
                inode.uid == want.uid && inode.gid == want.gid,
                "ownership differs",
            ),
            (inode.nlink == want.nlink, "link count differs"),
            (
                want.inode.is_none_or(|id| id == inode.id.0),
                "inode number differs",
            ),
            (same_time(want.atime_ns, inode.atime_ns), "atime differs"),
            (same_time(want.mtime_ns, inode.mtime_ns), "mtime differs"),
            (same_time(want.ctime_ns, inode.ctime_ns), "ctime differs"),
            (
                same_time(want.btime_ns, inode.crtime_ns),
                "creation time differs",
            ),
            (want.flags == inode.bsd_flags, "BSD flags differ"),
            (
                want.decmpfs_type == inode.compression,
                "compression differs",
            ),
            (
                self.target.as_deref() == want.symlink_target.as_deref().map(str::as_bytes),
                "symlink target differs",
            ),
            (xattrs_match, "extended attributes differ"),
        ];
        if let Some((_, field)) = fields.into_iter().find(|(same, _)| !same) {
            return Some(field);
        }
        if inode.kind == FileKind::File {
            if want.sha256.is_none() {
                return Some("the model has no content hash");
            }
            if want.size != Some(inode.size) || want.sha256 != self.sha256 {
                return Some("file content differs");
            }
        }
        None
    }
}

fn hash(
    buf: &mut [u8],
    mut read: impl FnMut(u64, &mut [u8]) -> russet_core::Result<usize>,
) -> russet_core::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut offset = 0u64;
    loop {
        let n = read(offset, buf)?;
        if n == 0 {
            let mut hex = String::with_capacity(64);
            for byte in hash.finalize() {
                for digit in [byte >> 4, byte & 0xf] {
                    if let Some(ch) = b"0123456789abcdef".get(usize::from(digit)) {
                        hex.push(char::from(*ch));
                    }
                }
            }
            return Ok((offset, hex));
        }
        let invalid_read = || io::Error::from(io::ErrorKind::InvalidData);
        hash.update(buf.get(..n).ok_or_else(invalid_read)?);
        offset = offset.checked_add(n as u64).ok_or_else(invalid_read)?;
    }
}

/// Data that one successful fsync promised, frozen when applying its model operation.
pub(super) struct Promise {
    pub(super) path: String,
    data: SyncedData,
}

enum SyncedData {
    File(u64, Option<String>),
    Dir(BTreeSet<Vec<u8>>),
    Fifo,
}

impl Promise {
    pub(super) fn new(model: &Model, path: &str) -> Option<Self> {
        let mut id = ROOT;
        let mut stored = Vec::new();
        for part in path.split('/') {
            let entry = model.lookup(id, part)?;
            stored.push(entry.name.as_str());
            id = entry.node;
        }
        let data = match &model.node(id)?.kind {
            Kind::File(content) => SyncedData::File(content.size(), content.sha256()),
            Kind::Dir(entries) => SyncedData::Dir(
                entries
                    .values()
                    .map(|e| e.name.as_bytes().to_vec())
                    .collect(),
            ),
            Kind::Fifo | Kind::Socket | Kind::CharDev(..) | Kind::BlockDev(..) => SyncedData::Fifo,
            Kind::Symlink(_) => return None,
        };
        Some(Self {
            path: stored.join("/"),
            data,
        })
    }

    fn holds_in(&self, found: &Observed) -> bool {
        let Some(node) = found.at(self.path.as_bytes()) else {
            return false;
        };
        match (&self.data, node.inode.kind) {
            (SyncedData::File(size, sha), FileKind::File) => {
                *size == node.inode.size && sha.is_some() && *sha == node.sha256
            }
            (SyncedData::Dir(names), FileKind::Dir) => {
                let mut prefix = self.path.as_bytes().to_vec();
                prefix.push(b'/');
                let children = found
                    .paths
                    .range(prefix.clone()..)
                    .map(|(path, _)| path)
                    .map_while(|path| path.strip_prefix(prefix.as_slice()))
                    .filter(|name| !name.contains(&b'/'));
                names.iter().map(Vec::as_slice).eq(children)
            }
            (
                SyncedData::Fifo,
                FileKind::Fifo | FileKind::Socket | FileKind::CharDev | FileKind::BlockDev,
            ) => true,
            _ => false,
        }
    }
}
