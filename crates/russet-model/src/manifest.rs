//! Manifests (`fixtures/README.md`, "Manifests"), read into a model and written from
//! one in the exact text `fixtures/manifest.py` writes.

use std::collections::{BTreeMap, HashMap};
use std::io;

use russet_core::names::NameRule;
use serde::{Deserialize, Serialize};
use serde_json::ser::Formatter;

use crate::content::{Base, Content};
use crate::model::{Kind, Model, Node, NodeId, ROOT, Step, Times, Xattr};
use crate::names::{other_case, other_form};

/// What a manifest says of the image and volume it was walked from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub image: String,
    pub macos: String,
    pub container_offset: u64,
    pub volume: Volume,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
    pub name: String,
    pub uuid: String,
    pub case_sensitive: bool,
    pub encrypted: bool,
    pub passphrase: Option<String>,
}

/// One manifest entry, its fields in `manifest.py`'s order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub inode: Option<u64>,
    pub size: Option<u64>,
    pub mtime_ns: Option<i64>,
    #[serde(default)]
    pub atime_ns: Option<i64>,
    #[serde(default)]
    pub ctime_ns: Option<i64>,
    #[serde(default)]
    pub btime_ns: Option<i64>,
    #[serde(default)]
    pub flags: u32,
    pub sha256: Option<String>,
    pub symlink_target: Option<String>,
    pub decmpfs_type: Option<u32>,
    pub xattrs: BTreeMap<String, XattrEntry>,
    #[serde(default)]
    pub other_case: Option<Lookup>,
    #[serde(default)]
    pub other_form: Option<Lookup>,
    /// A device node's major and minor numbers; absent for anything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rdev: Option<[u32; 2]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XattrEntry {
    pub size: u64,
    pub sha256: String,
}

/// What looking up another spelling of an entry's name found: the stored name, or none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lookup {
    pub name: String,
    pub found: Option<String>,
}

#[derive(Debug)]
pub enum ManifestError {
    Json(serde_json::Error),
    /// An entry whose directory has no entry before it, or is not a directory.
    NoParent(String),
    /// Two entries one directory cannot hold both of under the volume's rule.
    Duplicate(String),
    UnknownType(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::Json(err) => write!(f, "manifest: {err}"),
            ManifestError::NoParent(path) => write!(f, "manifest: {path}: no parent directory"),
            ManifestError::Duplicate(path) => write!(f, "manifest: {path}: name taken twice"),
            ManifestError::UnknownType(path) => write!(f, "manifest: {path}: unknown type"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl From<serde_json::Error> for ManifestError {
    fn from(err: serde_json::Error) -> Self {
        ManifestError::Json(err)
    }
}

#[derive(Deserialize)]
struct Document {
    #[serde(flatten)]
    header: Header,
    entries: Vec<ManifestEntry>,
}

impl Model {
    /// The model of a walked volume, at `step`. Every object in it is pre-existing. A
    /// case-sensitive volume compares names after normalisation only, as every volume
    /// macOS formats now does.
    pub fn from_manifest(text: &str, step: Step) -> Result<Self, ManifestError> {
        let doc: Document = serde_json::from_str(text)?;
        Self::from_entries(doc.header, doc.entries, step)
    }

    /// Builds a model from manifest entries already decoded by the caller.
    pub fn from_entries(
        header: Header,
        entries: Vec<ManifestEntry>,
        step: Step,
    ) -> Result<Self, ManifestError> {
        let rule = if header.volume.case_sensitive {
            NameRule::NormalizationInsensitive
        } else {
            NameRule::CaseInsensitive
        };
        let mut model = Model::new(rule, step);
        model.header = header;
        let mut dirs: HashMap<String, NodeId> = HashMap::from([(String::new(), ROOT)]);
        let mut inodes: HashMap<u64, NodeId> = HashMap::new();
        for entry in entries {
            let (parent, name) = match entry.path.rsplit_once('/') {
                Some((parent, name)) => (parent, name),
                None => ("", entry.path.as_str()),
            };
            let dir = *dirs
                .get(parent)
                .ok_or_else(|| ManifestError::NoParent(entry.path.clone()))?;
            if model.lookup(dir, name).is_some() {
                return Err(ManifestError::Duplicate(entry.path.clone()));
            }
            // A second name of a file already seen is a hard link to its node.
            let link = entry
                .inode
                .filter(|_| entry.kind != "dir")
                .and_then(|ino| inodes.get(&ino).copied());
            let id = match link {
                Some(id) => id,
                None => model.add_node(node_from(&entry)?),
            };
            model.add_entry(dir, name, id);
            if let Some(ino) = entry.inode {
                inodes.entry(ino).or_insert(id);
            }
            if entry.kind == "dir" {
                dirs.insert(entry.path.clone(), id);
            }
        }
        Ok(model)
    }

    /// The manifest of the model, in `manifest.py`'s text: a header line per field, then
    /// one entry per line, sorted by path. What the model does not know is `null`.
    pub fn to_manifest(&self) -> String {
        let mut out = String::from("{\n");
        let h = &self.header;
        let mut field = |name: &str, value: String| {
            out.push_str(&format!(" {}: {value},\n", py_json(&name)));
        };
        field("image", py_json(&h.image));
        field("macos", py_json(&h.macos));
        field("container_offset", py_json(&h.container_offset));
        field("volume", py_json(&h.volume));
        if let Some(snapshot) = &h.snapshot {
            field("snapshot", py_json(snapshot));
        }
        out.push_str(" \"entries\": [\n");
        let lines: Vec<String> = self
            .entries()
            .iter()
            .map(|e| format!("  {}", py_json(e)))
            .collect();
        out.push_str(&lines.join(",\n"));
        out.push_str("\n ]\n}\n");
        out
    }

    /// The manifest entries of the model, sorted by path.
    pub fn entries(&self) -> Vec<ManifestEntry> {
        self.paths()
            .into_iter()
            .filter_map(|(path, id)| Some(self.entry(path, self.node(id)?)))
            .collect()
    }

    fn entry(&self, path: String, node: &Node) -> ManifestEntry {
        let (kind, size, sha256, target) = match &node.kind {
            Kind::File(content) => ("file", Some(content.size()), content.sha256(), None),
            Kind::Dir(_) => ("dir", None, None, None),
            Kind::Symlink(t) => ("symlink", Some(t.len() as u64), None, Some(t.clone())),
            Kind::Fifo => ("fifo", None, None, None),
            Kind::Socket => ("socket", None, None, None),
            Kind::CharDev(..) => ("chardev", None, None, None),
            Kind::BlockDev(..) => ("blockdev", None, None, None),
        };
        let (dir, name) = match path.rsplit_once('/') {
            Some((parent, name)) => (self.resolve(parent).unwrap_or(ROOT), name.to_owned()),
            None => (ROOT, path.clone()),
        };
        let lookup = |spelling: Option<String>| {
            spelling.map(|s| Lookup {
                found: self.lookup(dir, &s).map(|e| e.name.clone()),
                name: s,
            })
        };
        ManifestEntry {
            other_case: lookup(other_case(&name)),
            other_form: lookup(other_form(&name)),
            path,
            kind: kind.into(),
            mode: node.mode,
            uid: node.uid,
            gid: node.gid,
            nlink: node.link_count(),
            inode: node.inode,
            size,
            mtime_ns: node.times.mtime_ns,
            atime_ns: node.times.atime_ns,
            ctime_ns: node.times.ctime_ns,
            btime_ns: node.times.btime_ns,
            flags: node.flags,
            sha256,
            symlink_target: target,
            decmpfs_type: node.decmpfs_type,
            rdev: match node.kind {
                Kind::CharDev(major, minor) | Kind::BlockDev(major, minor) => Some([major, minor]),
                _ => None,
            },
            xattrs: node
                .xattrs
                .iter()
                .map(|(k, v)| {
                    let entry = XattrEntry {
                        size: v.size,
                        sha256: v.sha256.clone(),
                    };
                    (k.clone(), entry)
                })
                .collect(),
        }
    }
}

/// The node an entry describes, pre-existing.
fn node_from(entry: &ManifestEntry) -> Result<Node, ManifestError> {
    let kind = match entry.kind.as_str() {
        "file" => Kind::File(Content {
            base: Base::Recorded {
                size: entry.size.unwrap_or(0),
                sha256: entry.sha256.clone(),
            },
            changes: Vec::new(),
        }),
        "dir" => Kind::Dir(BTreeMap::new()),
        "symlink" => Kind::Symlink(entry.symlink_target.clone().unwrap_or_default()),
        "fifo" => Kind::Fifo,
        "socket" => Kind::Socket,
        "chardev" | "blockdev" => {
            let [major, minor] = entry
                .rdev
                .ok_or_else(|| ManifestError::UnknownType(entry.path.clone()))?;
            if entry.kind == "chardev" {
                Kind::CharDev(major, minor)
            } else {
                Kind::BlockDev(major, minor)
            }
        }
        _ => return Err(ManifestError::UnknownType(entry.path.clone())),
    };
    Ok(Node {
        kind,
        mode: entry.mode,
        uid: entry.uid,
        gid: entry.gid,
        flags: entry.flags,
        nlink: entry.nlink,
        inode: entry.inode,
        times: Times {
            atime_ns: entry.atime_ns,
            mtime_ns: entry.mtime_ns,
            ctime_ns: entry.ctime_ns,
            btime_ns: entry.btime_ns,
        },
        xattrs: entry
            .xattrs
            .iter()
            .map(|(k, v)| {
                let x = Xattr {
                    size: v.size,
                    sha256: v.sha256.clone(),
                };
                (k.clone(), x)
            })
            .collect(),
        decmpfs_type: entry.decmpfs_type,
        created: false,
    })
}

/// `value` as Python's `json.dumps(value, ensure_ascii=True)` writes it.
fn py_json(value: &impl Serialize) -> String {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, PyFormatter);
    if value.serialize(&mut ser).is_err() {
        return String::new();
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Python's separators (`", "` and `": "`) and `ensure_ascii` escapes (`\uXXXX`, by
/// UTF-16 unit, for every character past ASCII).
struct PyFormatter;

impl Formatter for PyFormatter {
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        for c in fragment.chars() {
            if c.is_ascii() {
                w.write_all(&[c as u8])?;
            } else {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    write!(w, "\\u{unit:04x}")?;
                }
            }
        }
        Ok(())
    }
}
