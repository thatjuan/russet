//! The model: a tree of nodes with the fields a manifest compares, and what each
//! operation does to it.

use std::collections::BTreeMap;
use std::sync::Arc;

use russet_core::names::NameRule;
use russet_core::ondisk::catalog::{UF_COMPRESSED, UF_TRACKED};

use crate::content::{Base, Change, Content, data, sha256_hex};
use crate::manifest::Header;
use crate::names::{NAME_MAX, key};
use crate::ops::{NodeKind, Op};

/// A node's identity inside the model. It is not the inode number on the volume.
pub type NodeId = u64;

/// The step of the write design a mount is at: what it lets a session change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    /// Create-only: objects that existed before the mount are not changed.
    A,
    /// Step A on encrypted volumes; the same rules.
    B,
    /// Adds unlink of regular files and symlinks, and rmdir of empty directories.
    C,
    /// Adds data updates on existing files, including clones (#84).
    Overwrite,
    /// Adds rename of anything over any name, hard links to regular files, and mode,
    /// time and attribute changes on everything, large attributes in streams (#85).
    D,
}

/// The errors the volume must answer with, by their Linux names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(clippy::upper_case_acronyms)]
pub enum Errno {
    EPERM,
    ENOENT,
    E2BIG,
    EEXIST,
    ENOTDIR,
    EISDIR,
    EINVAL,
    ENAMETOOLONG,
    ENOTEMPTY,
    ELOOP,
    ENODATA,
    EOPNOTSUPP,
    EBADF,
}

impl Errno {
    /// The Linux number.
    pub fn code(self) -> i32 {
        match self {
            Errno::EPERM => 1,
            Errno::ENOENT => 2,
            Errno::E2BIG => 7,
            Errno::EEXIST => 17,
            Errno::ENOTDIR => 20,
            Errno::EISDIR => 21,
            Errno::EINVAL => 22,
            Errno::ENAMETOOLONG => 36,
            Errno::ENOTEMPTY => 39,
            Errno::ELOOP => 40,
            Errno::ENODATA => 61,
            Errno::EOPNOTSUPP => 95,
            Errno::EBADF => 9,
        }
    }

    /// The errno with Linux number `code`, if the model knows it.
    pub fn from_code(code: i32) -> Option<Errno> {
        use Errno::*;
        [
            EPERM,
            ENOENT,
            E2BIG,
            EEXIST,
            ENOTDIR,
            EISDIR,
            EINVAL,
            ENAMETOOLONG,
            ENOTEMPTY,
            ELOOP,
            ENODATA,
            EOPNOTSUPP,
            EBADF,
        ]
        .into_iter()
        .find(|e| e.code() == code)
    }
}

/// The owner and group stored on everything the writer creates.
pub const NEW_OWNER: u32 = 99;
/// The mode of a new symlink, as macOS stores it.
pub const SYMLINK_MODE: u16 = 0o755;
/// The largest attribute value steps A and B store; a larger one needs an attribute
/// stream, which they do not write.
pub const EMBEDDED_XATTR_MAX: u64 = 3804;
/// The longest symlink target Linux passes on.
const TARGET_MAX: usize = 4095;
/// The file's data lives elsewhere, as in the writer's eligibility checks.
const SF_DATALESS: u32 = 0x4000_0000;
/// The largest attribute value Linux passes on.
const XATTR_SIZE_MAX: u64 = 65536;

/// Times in nanoseconds since 1970. `None` is a time the volume sets for itself while
/// the operations run, which the model does not predict.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Times {
    pub atime_ns: Option<i64>,
    pub mtime_ns: Option<i64>,
    pub ctime_ns: Option<i64>,
    pub btime_ns: Option<i64>,
}

/// A directory entry: the name as stored, and what it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub node: NodeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    File(Content),
    /// Entries by their key under the volume's name rule.
    Dir(BTreeMap<Vec<char>, Entry>),
    Symlink(String),
    Fifo,
    Socket,
    /// A character device node: its major and minor numbers.
    CharDev(u32, u32),
    /// A block device node: its major and minor numbers.
    BlockDev(u32, u32),
}

/// An attribute value, by size and hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xattr {
    pub size: u64,
    pub sha256: String,
}

/// An inode as a manifest sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub kind: Kind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    /// BSD flags.
    pub flags: u32,
    /// Links to a non-directory. A directory's count is its entries plus two.
    pub nlink: u32,
    /// The inode number on the volume, when the model knows it.
    pub inode: Option<u64>,
    pub times: Times,
    pub xattrs: BTreeMap<String, Xattr>,
    pub decmpfs_type: Option<u32>,
    /// Created in this mount session.
    pub created: bool,
}

impl Node {
    fn new(kind: Kind, mode: u16) -> Self {
        Self {
            kind,
            mode: mode & 0o7777,
            uid: NEW_OWNER,
            gid: NEW_OWNER,
            flags: 0,
            nlink: 1,
            inode: None,
            times: Times::default(),
            xattrs: BTreeMap::new(),
            decmpfs_type: None,
            created: true,
        }
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.kind, Kind::Dir(_))
    }

    /// The link count a manifest reports.
    pub fn link_count(&self) -> u32 {
        match &self.kind {
            Kind::Dir(entries) => u32::try_from(entries.len())
                .unwrap_or(u32::MAX)
                .saturating_add(2),
            _ => self.nlink,
        }
    }

    /// Marks a change of the inode: the change time moves.
    fn changed(&mut self) {
        self.times.ctime_ns = None;
    }

    /// Marks a change of the content or of a directory's entries.
    fn modified(&mut self) {
        self.times.mtime_ns = None;
        self.times.ctime_ns = None;
    }
}

/// The expected tree and contents of a volume, and the rules of the step it is mounted
/// at. Build one with `Model::new` or `Model::from_manifest`, change it with `apply`.
#[derive(Clone, Debug)]
pub struct Model {
    pub header: Header,
    pub(crate) rule: NameRule,
    step: Step,
    /// Whether `chown` stores the ids it is given, as under `--owner=disk` and on macOS,
    /// or leaves the stored ids alone, as by default. New objects keep `NEW_OWNER` either
    /// way: the owner a creator gets is the mount's and macOS's to decide, and 99 matches
    /// any owner in the comparisons.
    stores_owner: bool,
    nodes: BTreeMap<NodeId, Node>,
    next: NodeId,
    /// Open descriptors by number and the node each holds. A node that loses its last
    /// name stays reachable through them, though not in the tree.
    handles: BTreeMap<u32, NodeId>,
    next_handle: u32,
}

/// The root directory's node.
pub const ROOT: NodeId = 0;

impl Model {
    /// An empty volume whose names compare by `rule`.
    pub fn new(rule: NameRule, step: Step) -> Self {
        let mut root = Node::new(Kind::Dir(BTreeMap::new()), 0o755);
        root.created = false;
        Self {
            header: Header::default(),
            rule,
            step,
            stores_owner: false,
            nodes: BTreeMap::from([(ROOT, root)]),
            next: ROOT + 1,
            handles: BTreeMap::new(),
            next_handle: 0,
        }
    }

    pub fn rule(&self) -> NameRule {
        self.rule
    }

    /// The numbers of the open descriptors.
    pub fn handles(&self) -> impl Iterator<Item = u32> + '_ {
        self.handles.keys().copied()
    }

    pub fn step(&self) -> Step {
        self.step
    }

    /// Moves the model to another step's rules, as for generating what macOS, which has
    /// none of a step's limits, may do to the same state.
    pub fn set_step(&mut self, step: Step) {
        self.step = step;
    }

    pub fn stores_owner(&self) -> bool {
        self.stores_owner
    }

    /// Switches to the rules of a mount that stores owners, or of one that does not.
    pub fn set_stores_owner(&mut self, stores: bool) {
        self.stores_owner = stores;
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    /// Every path below the root and the node it names, sorted by path as manifests are.
    pub fn paths(&self) -> Vec<(String, NodeId)> {
        let mut out = Vec::new();
        let mut stack = vec![(String::new(), ROOT)];
        while let Some((prefix, dir)) = stack.pop() {
            let Some(Kind::Dir(entries)) = self.nodes.get(&dir).map(|n| &n.kind) else {
                continue;
            };
            for entry in entries.values() {
                let path = if prefix.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{prefix}/{}", entry.name)
                };
                if self.nodes.get(&entry.node).is_some_and(Node::is_dir) {
                    stack.push((path.clone(), entry.node));
                }
                out.push((path, entry.node));
            }
        }
        out.sort();
        out
    }

    /// The entry `name` finds in directory `dir` under the volume's rule.
    pub fn lookup(&self, dir: NodeId, name: &str) -> Option<&Entry> {
        match &self.nodes.get(&dir)?.kind {
            Kind::Dir(entries) => entries.get(&key(self.rule, name)),
            _ => None,
        }
    }

    /// The node `path` names.
    pub fn resolve(&self, path: &str) -> Result<NodeId, Errno> {
        let (parent, name) = self.split(path)?;
        self.lookup(parent, name)
            .map(|e| e.node)
            .ok_or(Errno::ENOENT)
    }

    /// The directory holding the last component of `path`, and that component.
    fn split<'p>(&self, path: &'p str) -> Result<(NodeId, &'p str), Errno> {
        if path.is_empty() {
            return Err(Errno::ENOENT);
        }
        let mut dir = ROOT;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            check_name(part)?;
            if parts.peek().is_none() {
                return Ok((dir, part));
            }
            let entry = self.lookup(dir, part).ok_or(Errno::ENOENT)?;
            if !self.nodes.get(&entry.node).is_some_and(Node::is_dir) {
                return Err(Errno::ENOTDIR);
            }
            dir = entry.node;
        }
        Err(Errno::ENOENT)
    }

    fn entries_mut(&mut self, dir: NodeId) -> Option<&mut BTreeMap<Vec<char>, Entry>> {
        match &mut self.nodes.get_mut(&dir)?.kind {
            Kind::Dir(entries) => Some(entries),
            _ => None,
        }
    }

    fn node_mut(&mut self, id: NodeId) -> Result<&mut Node, Errno> {
        self.nodes.get_mut(&id).ok_or(Errno::ENOENT)
    }

    /// Whether the session may change the object: in step D anything but a dataless
    /// one, before it only what the session created.
    fn may_modify(&self, id: NodeId) -> bool {
        self.nodes.get(&id).is_some_and(|node| {
            if self.step >= Step::D {
                node.flags & SF_DATALESS == 0
            } else {
                node.created
            }
        })
    }

    /// Whether the session may delete the object: from step C anything but a dataless
    /// one, before it only what the session created. The manifest exposes the BSD
    /// dataless flag. Private directory and purge records are covered by the actual
    /// writer and the on-disk fixture tests.
    fn may_remove(&self, id: NodeId) -> bool {
        self.nodes.get(&id).is_some_and(|node| {
            node.flags & SF_DATALESS == 0 && (self.step >= Step::C || node.created)
        })
    }

    /// Applies `op`. On success the model is in the state the volume must be in; on an
    /// error it is unchanged and the volume must answer with that error.
    pub fn apply(&mut self, op: &Op) -> Result<(), Errno> {
        match op {
            Op::Create { path, mode } => self.make(path, Kind::File(Content::empty()), *mode),
            Op::Mkdir { path, mode } => self.make(path, Kind::Dir(BTreeMap::new()), *mode),
            Op::Mknod {
                path,
                kind,
                mode,
                major,
                minor,
            } => {
                // macOS's dev_t has an 8-bit major and a 24-bit minor; the mount refuses
                // a device it cannot store.
                let device = |make: fn(u32, u32) -> Kind| {
                    if *major > 0xff || *minor > 0x00ff_ffff {
                        Err(Errno::EINVAL)
                    } else {
                        Ok(make(*major, *minor))
                    }
                };
                let kind = match kind {
                    NodeKind::Fifo => Kind::Fifo,
                    NodeKind::Socket => Kind::Socket,
                    NodeKind::Chardev => device(Kind::CharDev)?,
                    NodeKind::Blockdev => device(Kind::BlockDev)?,
                };
                // The writer makes these on plain volumes only, as captured, and refuses
                // them on an encrypted one once the name is known to be free.
                if self.header.volume.encrypted {
                    let (dir, name) = self.split(path)?;
                    return Err(if self.lookup(dir, name).is_some() {
                        Errno::EEXIST
                    } else {
                        Errno::EPERM
                    });
                }
                self.make(path, kind, *mode)
            }
            Op::Symlink { path, target } => {
                // Linux copies the target in before it looks up the new path: an
                // empty target or one of PATH_MAX bytes fails first.
                if target.is_empty() {
                    return Err(Errno::ENOENT);
                }
                if target.len() > TARGET_MAX {
                    return Err(Errno::ENAMETOOLONG);
                }
                let (dir, name) = self.split(path)?;
                if self.lookup(dir, name).is_some() {
                    return Err(Errno::EEXIST);
                }
                // Steps A and B store the target and its NUL as an embedded attribute,
                // a limit of the filesystem's own, met after the lookup.
                if self.step < Step::D && target.len() as u64 >= EMBEDDED_XATTR_MAX {
                    return Err(Errno::ENAMETOOLONG);
                }
                self.make(path, Kind::Symlink(target.clone()), SYMLINK_MODE)
            }
            Op::Write {
                path,
                offset,
                len,
                seed,
            } => {
                offset.checked_add(*len).ok_or(Errno::EINVAL)?;
                let change = Change::Write {
                    offset: *offset,
                    len: *len,
                    seed: *seed,
                };
                self.change_content(path, (*len > 0).then_some(change))
            }
            Op::Truncate { path, size } => self.change_content(path, Some(Change::Truncate(*size))),
            Op::Setxattr {
                path,
                name,
                len,
                seed,
            } => {
                // Linux copies the value in, and refuses one over its limit, before the
                // lookup; the embedded limit of steps A to C is the filesystem's own.
                if *len > XATTR_SIZE_MAX {
                    return Err(Errno::E2BIG);
                }
                let id = self.xattr_target(path)?;
                if self.step < Step::D && *len > EMBEDDED_XATTR_MAX {
                    return Err(Errno::E2BIG);
                }
                let value = Xattr {
                    size: *len,
                    sha256: sha256_hex(&data(*seed, *len)),
                };
                let node = self.node_mut(id)?;
                node.xattrs.insert(name.clone(), value);
                node.changed();
                Ok(())
            }
            Op::Removexattr { path, name } => {
                let id = self.xattr_target(path)?;
                let node = self.node_mut(id)?;
                node.xattrs.remove(name).ok_or(Errno::ENODATA)?;
                node.changed();
                Ok(())
            }
            Op::Chmod { path, mode } => {
                let id = self.resolve(path)?;
                if matches!(self.node_mut(id)?.kind, Kind::Symlink(_)) {
                    return Err(Errno::EOPNOTSUPP);
                }
                self.modifiable(id)?;
                let node = self.node_mut(id)?;
                node.mode = mode & 0o7777;
                node.changed();
                Ok(())
            }
            Op::Utimens {
                path,
                atime_ns,
                mtime_ns,
            } => {
                let id = self.resolve(path)?;
                self.modifiable(id)?;
                let node = self.node_mut(id)?;
                node.times.atime_ns = Some(*atime_ns);
                node.times.mtime_ns = Some(*mtime_ns);
                // macOS moves the creation time back to a modification time set
                // before it (docs/format/census/utimens.md); unknown stays unknown.
                if node.times.btime_ns.is_some_and(|b| *mtime_ns < b) {
                    node.times.btime_ns = Some(*mtime_ns);
                }
                node.changed();
                Ok(())
            }
            Op::Chown { path, uid, gid } => {
                let id = self.resolve(path)?;
                if self.step < Step::D {
                    self.modifiable(id)?;
                }
                let stores = self.stores_owner && (uid.is_some() || gid.is_some());
                let node = self.node_mut(id)?;
                // Linux drops set-user-ID, and set-group-ID with group execute, from
                // anything but a directory on every chown, root's included; FUSE passes
                // that on as a mode change.
                let mode = if node.is_dir() {
                    node.mode
                } else {
                    let mode = node.mode & !0o4000;
                    if mode & 0o2010 == 0o2010 {
                        mode & !0o2000
                    } else {
                        mode
                    }
                };
                if mode == node.mode && !stores {
                    return Ok(());
                }
                self.modifiable(id)?;
                let node = self.node_mut(id)?;
                node.mode = mode;
                if stores {
                    node.uid = uid.unwrap_or(node.uid);
                    node.gid = gid.unwrap_or(node.gid);
                }
                node.changed();
                Ok(())
            }
            Op::Rename { from, to } => self.rename(from, to),
            Op::Unlink { path } => {
                let (dir, name) = self.split(path)?;
                let id = self.lookup(dir, name).ok_or(Errno::ENOENT)?.node;
                if self.node_mut(id)?.is_dir() {
                    return Err(Errno::EISDIR);
                }
                if !self.may_remove(id) {
                    return Err(Errno::EPERM);
                }
                self.remove_entry(dir, name);
                Ok(())
            }
            Op::Rmdir { path } => {
                let (dir, name) = self.split(path)?;
                let id = self.lookup(dir, name).ok_or(Errno::ENOENT)?.node;
                let Kind::Dir(entries) = &self.node_mut(id)?.kind else {
                    return Err(Errno::ENOTDIR);
                };
                let empty = entries.is_empty();
                if !self.may_remove(id) {
                    return Err(Errno::EPERM);
                }
                if !empty {
                    return Err(Errno::ENOTEMPTY);
                }
                self.remove_entry(dir, name);
                Ok(())
            }
            Op::Link { from, to } => {
                let id = self.resolve(from)?;
                let (dir, name) = self.split(to)?;
                if self.lookup(dir, name).is_some() {
                    return Err(Errno::EEXIST);
                }
                // The writer links regular files only, as the link census shows them.
                if self.step < Step::D
                    || !matches!(self.node_mut(id)?.kind, Kind::File(_))
                    || !self.may_modify(id)
                {
                    return Err(Errno::EPERM);
                }
                let node = self.node_mut(id)?;
                node.nlink = node.nlink.saturating_add(1);
                node.changed();
                self.insert_entry(dir, name, id);
                Ok(())
            }
            Op::Fsync { path } => match self.node_mut(self.resolve(path)?)?.kind {
                Kind::Symlink(_) => Err(Errno::ELOOP),
                _ => Ok(()),
            },
            Op::Open { path } => {
                let id = self.resolve(path)?;
                if matches!(self.node_mut(id)?.kind, Kind::Symlink(_)) {
                    return Err(Errno::ELOOP);
                }
                self.handles.insert(self.next_handle, id);
                self.next_handle = self.next_handle.wrapping_add(1);
                Ok(())
            }
            Op::Close { handle } => self.handles.remove(handle).map(drop).ok_or(Errno::EBADF),
            Op::Commit => Ok(()),
            Op::Remount => {
                self.nodes.values_mut().for_each(|n| n.created = false);
                self.handles.clear();
                self.next_handle = 0;
                Ok(())
            }
        }
    }

    /// `EPERM` unless the session may change `id`.
    fn modifiable(&self, id: NodeId) -> Result<(), Errno> {
        if self.may_modify(id) {
            Ok(())
        } else {
            Err(Errno::EPERM)
        }
    }

    /// Creates a node of `kind` at `path` (with `O_EXCL`: an existing name is `EEXIST`).
    fn make(&mut self, path: &str, kind: Kind, mode: u16) -> Result<(), Errno> {
        let (dir, name) = self.split(path)?;
        if self.lookup(dir, name).is_some() {
            return Err(Errno::EEXIST);
        }
        let id = self.add_node(Node::new(kind, mode));
        self.insert_entry(dir, name, id);
        Ok(())
    }

    /// Adds an entry as an operation does: the directory's times move.
    fn insert_entry(&mut self, dir: NodeId, name: &str, id: NodeId) {
        self.add_entry(dir, name, id);
        if let Some(parent) = self.nodes.get_mut(&dir) {
            parent.modified();
        }
    }

    /// Removes the entry `name` from `dir`, and the node with its last link.
    fn remove_entry(&mut self, dir: NodeId, name: &str) {
        let k = key(self.rule, name);
        let Some(entry) = self.entries_mut(dir).and_then(|e| e.remove(&k)) else {
            return;
        };
        if let Some(parent) = self.nodes.get_mut(&dir) {
            parent.modified();
        }
        if let Some(node) = self.nodes.get_mut(&entry.node) {
            node.nlink = node.nlink.saturating_sub(1);
            node.changed();
            if node.is_dir() || node.nlink == 0 {
                self.nodes.remove(&entry.node);
            }
        }
    }

    /// Supplies a fixture's initial file bytes once they match its recorded digest.
    pub fn capture_file_data(&mut self, id: NodeId, bytes: Arc<[u8]>) -> Result<(), Errno> {
        let Kind::File(content) = &mut self.node_mut(id)?.kind else {
            return Err(Errno::EINVAL);
        };
        let sha256 = sha256_hex(&bytes);
        if content.size() != bytes.len() as u64
            || content.sha256().as_ref() != Some(&sha256)
            || !content.changes.is_empty()
        {
            return Err(Errno::EINVAL);
        }
        content.base = Base::Captured { bytes, sha256 };
        Ok(())
    }

    /// Writes or truncates the file at `path`; `None` changes nothing (a write of no
    /// bytes) but is checked all the same.
    fn change_content(&mut self, path: &str, change: Option<Change>) -> Result<(), Errno> {
        let id = self.resolve(path)?;
        match self.node_mut(id)?.kind {
            Kind::File(_) => {}
            Kind::Dir(_) => return Err(Errno::EISDIR),
            Kind::Symlink(_) => return Err(Errno::ELOOP),
            Kind::Fifo | Kind::Socket | Kind::CharDev(..) | Kind::BlockDev(..) => {
                return Err(Errno::EINVAL);
            }
        }
        // Step C truncates a pre-existing compressed file to zero without decoding it
        // (#160); other changes to what existed before the mount wait for step D.
        let compressed_to_zero = self.step >= Step::C
            && matches!(change, Some(Change::Truncate(0)))
            && self
                .nodes
                .get(&id)
                .is_some_and(|n| n.flags & UF_COMPRESSED != 0);
        if self.step < Step::Overwrite && !compressed_to_zero {
            self.modifiable(id)?;
        }
        let check_flags = self.step >= Step::Overwrite;
        let node = self.node_mut(id)?;
        if check_flags && node.flags & SF_DATALESS != 0 {
            return Err(Errno::EPERM);
        }
        // A content change rewrites a compressed file as an ordinary one; an empty write
        // or a same-size truncate leaves it compressed.
        if let (Kind::File(content), Some(change)) = (&mut node.kind, change) {
            if matches!(change, Change::Truncate(size) if size == content.size()) {
                return Ok(());
            }
            content.changes.push(change);
            node.decmpfs_type = None;
            node.flags &= !UF_COMPRESSED;
            node.modified();
        }
        Ok(())
    }

    /// The file or directory at `path`, if the session may change its attributes. Linux
    /// refuses user attributes on anything else.
    fn xattr_target(&self, path: &str) -> Result<NodeId, Errno> {
        let id = self.resolve(path)?;
        match self.nodes.get(&id).map(|n| &n.kind) {
            Some(Kind::File(_) | Kind::Dir(_)) => {}
            _ => return Err(Errno::EPERM),
        }
        self.modifiable(id)?;
        Ok(id)
    }

    /// Whether directory `dir` is `ancestor` or below it.
    fn is_within(&self, dir: NodeId, ancestor: NodeId) -> bool {
        let mut stack = vec![ancestor];
        while let Some(id) = stack.pop() {
            if id == dir {
                return true;
            }
            if let Some(Kind::Dir(entries)) = self.nodes.get(&id).map(|n| &n.kind) {
                stack.extend(
                    entries
                        .values()
                        .map(|e| e.node)
                        .filter(|n| self.nodes.get(n).is_some_and(Node::is_dir)),
                );
            }
        }
        false
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), Errno> {
        let (src_dir, src_name) = self.split(from)?;
        let src = self.lookup(src_dir, src_name).ok_or(Errno::ENOENT)?.node;
        let (dst_dir, dst_name) = self.split(to)?;
        let dst = self.lookup(dst_dir, dst_name).map(|e| e.node);
        let src_is_dir = self.node_mut(src)?.is_dir();
        if src_is_dir && self.is_within(dst_dir, src) {
            return Err(Errno::EINVAL);
        }
        if let Some(dst) = dst {
            // Two names of one inode, including a name and its other spelling on the
            // same entry: Linux returns success and changes nothing.
            if dst == src {
                return Ok(());
            }
            match (src_is_dir, self.node_mut(dst)?.is_dir()) {
                (true, false) => return Err(Errno::ENOTDIR),
                (false, true) => return Err(Errno::EISDIR),
                _ => {}
            }
        }
        self.modifiable(src)?;
        if let Some(dst) = dst {
            let replaceable = if self.step >= Step::D {
                self.may_remove(dst)
            } else {
                self.nodes.get(&dst).is_some_and(|n| n.created)
            };
            if !replaceable {
                return Err(Errno::EPERM);
            }
            if let Kind::Dir(entries) = &self.node_mut(dst)?.kind
                && !entries.is_empty()
            {
                return Err(Errno::ENOTEMPTY);
            }
            // A file replacing one with a document id takes the id, which the model sees
            // as `UF_TRACKED`, and a target that keeps another name gives it up. The
            // shapes macOS was not captured in are refused (docs/format/document-ids.md).
            let tracked = |id| {
                self.nodes
                    .get(&id)
                    .is_some_and(|n| n.flags & UF_TRACKED != 0)
            };
            let (from, over) = (tracked(src), tracked(dst));
            let survives = self
                .nodes
                .get(&dst)
                .is_some_and(|n| !n.is_dir() && n.nlink > 1);
            if (src_is_dir && (from || over)) || (from && over && survives) {
                return Err(Errno::EOPNOTSUPP);
            }
            if over && !from {
                self.node_mut(src)?.flags |= UF_TRACKED;
                self.node_mut(dst)?.flags &= !UF_TRACKED;
            }
            self.remove_entry(dst_dir, dst_name);
        }
        let k = key(self.rule, src_name);
        if let Some(entries) = self.entries_mut(src_dir) {
            entries.remove(&k);
        }
        if let Some(parent) = self.nodes.get_mut(&src_dir) {
            parent.modified();
        }
        self.insert_entry(dst_dir, dst_name, src);
        self.node_mut(src)?.changed();
        Ok(())
    }

    /// Adds `node` to the model, in no directory yet; for `Model::from_manifest`.
    pub(crate) fn add_node(&mut self, node: Node) -> NodeId {
        let id = self.next;
        self.next = self.next.saturating_add(1);
        self.nodes.insert(id, node);
        id
    }

    /// Adds the entry `name` for `id` to `dir`, changing nothing else; for
    /// `Model::from_manifest`.
    pub(crate) fn add_entry(&mut self, dir: NodeId, name: &str, id: NodeId) {
        let k = key(self.rule, name);
        if let Some(entries) = self.entries_mut(dir) {
            let name = name.to_owned();
            entries.insert(k, Entry { name, node: id });
        }
    }
}

/// `EINVAL` for a name no directory can hold, `ENAMETOOLONG` for one too long.
fn check_name(name: &str) -> Result<(), Errno> {
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return Err(Errno::EINVAL);
    }
    if name.len() > NAME_MAX {
        return Err(Errno::ENAMETOOLONG);
    }
    Ok(())
}
