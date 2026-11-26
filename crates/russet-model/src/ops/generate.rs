//! Seeded sequences of operations, weighted towards the places writers break: names
//! that collide under the volume's rules, names at the length limit, writes that
//! straddle block boundaries, a rename of a file just created, a write after `fsync`.
//!
//! The same seed gives the same sequence on every platform: the generator uses only
//! integer arithmetic on its own SplitMix64 stream and ordered collections.

use russet_core::names::NameRule;
use russet_core::ondisk::catalog::{S_ISGID, UF_COMPRESSED};

use crate::content::{GOLDEN, splitmix64};
use crate::model::{Kind, Model, Node, NodeId, ROOT, Step};
use crate::names::{other_case, other_form};
use crate::ops::{NodeKind, Op};

/// `length` operations for a volume at `step`, starting from an empty case-insensitive
/// volume. Each is chosen against the state the ones before it reach.
pub fn generate(seed: u64, step: Step, length: usize) -> Vec<Op> {
    generate_from(&Model::new(NameRule::CaseInsensitive, step), seed, length)
}

/// `length` operations starting from `model`, at the model's step: on a fixture's
/// model, the pre-existing objects are targets too.
pub fn generate_from(model: &Model, seed: u64, length: usize) -> Vec<Op> {
    generate_from_subset(model, seed, length, &SHARED)
}

/// Generates the operations performed by macOS in a round trip. Its `symlink` syscall
/// can create targets of at most 1,023 bytes.
pub fn generate_from_macos(model: &Model, seed: u64, length: usize) -> Vec<Op> {
    generate_for(model, seed, length, &SHARED, true)
}

/// As `generate_from`, with weights for only the operations the caller supports.
pub fn generate_from_subset(
    model: &Model,
    seed: u64,
    length: usize,
    operations: &[Operation],
) -> Vec<Op> {
    generate_for(model, seed, length, operations, false)
}

fn generate_for(
    model: &Model,
    seed: u64,
    length: usize,
    operations: &[Operation],
    macos: bool,
) -> Vec<Op> {
    let d = model.step() >= Step::D;
    let mut weights = [
        14,
        6,
        4,
        18,
        5,
        6,
        3,
        3,
        3,
        8,
        6,
        3,
        u64::from(d) * 4,
        6,
        3,
        1,
        4,
        3,
        u64::from(d) * 3,
        // Last, so that steps without it draw what they did before it was added.
        u64::from(d) * 3,
    ];
    for (op, weight) in PICKS.iter().zip(&mut weights) {
        if !operations.contains(op) {
            *weight = 0;
        }
    }
    if weights.iter().all(|&weight| weight == 0) {
        return Vec::new();
    }
    let mut g = Generator {
        model: model.clone(),
        rng: Rng(seed),
        created: None,
        synced: None,
        weights,
        rename_after_create: operations.contains(&Operation::Rename),
        write_after_sync: operations.contains(&Operation::Write),
        macos,
    };
    (0..length)
        .map(|_| {
            let op = g.next();
            // The result is the model's business; the generator only follows the state.
            let _ = g.model.apply(&op);
            op
        })
        .collect()
}

/// A step C workload that empties B-tree index nodes: a run of the largest directory's
/// files and symlinks, deleted in name order with a commit after each hundred, then
/// `length` operations as `generate_from_subset` draws them. The run starts at the
/// directory's first name or ends at its last and covers half of its entries or more,
/// so the catalog loses whole leaves of directory entries and of inode records, the
/// latter in the order a fixture made them.
pub fn generate_sweep(
    model: &Model,
    seed: u64,
    length: usize,
    operations: &[Operation],
) -> Vec<Op> {
    let mut rng = Rng(seed ^ SWEEP);
    let largest = model
        .paths()
        .into_iter()
        .chain([(String::new(), ROOT)])
        .filter_map(|(path, id)| match &model.node(id)?.kind {
            Kind::Dir(entries) => Some((entries.len(), path, entries)),
            _ => None,
        })
        .max_by_key(|(len, _, _)| *len);
    let mut ops = Vec::new();
    if let Some((_, dir, entries)) = largest {
        let names: Vec<_> = entries
            .values()
            .filter(|e| {
                model
                    .node(e.node)
                    .is_some_and(|n| matches!(n.kind, Kind::File(_) | Kind::Symlink(_)))
            })
            .map(|e| join(&dir, &e.name))
            .collect();
        let count = names.len();
        let take = count / 2 + usize::try_from(rng.below(count as u64 / 2 + 1)).unwrap_or(0);
        let start = if rng.chance(50) { 0 } else { count - take };
        for (i, path) in names.into_iter().skip(start).take(take).enumerate() {
            if i > 0 && i % 100 == 0 {
                ops.push(Op::Commit);
            }
            ops.push(Op::Unlink { path });
        }
        ops.push(Op::Commit);
    }
    let mut after = model.clone();
    for op in &ops {
        // The result is the model's business; the generator only follows the state.
        let _ = after.apply(op);
    }
    ops.extend(generate_from_subset(&after, seed, length, operations));
    ops
}

/// Sets the sweep's own stream apart from the sequence drawn after it.
const SWEEP: u64 = 0x5_eeb5;

/// SplitMix64: the state steps by `GOLDEN`, so neighbouring seeds give unrelated
/// streams.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let out = splitmix64(self.0);
        self.0 = self.0.wrapping_add(GOLDEN);
        out
    }

    /// A value in `0..n`; 0 when `n` is 0.
    fn below(&mut self, n: u64) -> u64 {
        self.next().checked_rem(n).unwrap_or(0)
    }

    /// True `percent` times in a hundred.
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        items.get(usize::try_from(self.below(items.len() as u64)).ok()?)
    }

    /// An index into `weights`, chosen in proportion to them.
    fn weighted(&mut self, weights: &[u64]) -> usize {
        let mut x = self.below(weights.iter().sum());
        for (i, w) in weights.iter().enumerate() {
            if x < *w {
                return i;
            }
            x -= w;
        }
        0
    }
}

struct Generator {
    model: Model,
    rng: Rng,
    /// The path of the object the last create made, for a rename right after.
    created: Option<String>,
    /// The file the last `fsync` was on, for a write right after.
    synced: Option<String>,
    weights: [u64; PICKS.len()],
    rename_after_create: bool,
    write_after_sync: bool,
    macos: bool,
}

/// The kinds of operation, in the order of `weights`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Create,
    Mkdir,
    Symlink,
    Write,
    Truncate,
    Setxattr,
    Removexattr,
    Chmod,
    Utimens,
    Rename,
    Unlink,
    Rmdir,
    Link,
    Fsync,
    Commit,
    Remount,
    Open,
    Close,
    Chown,
    Mknod,
}

use Operation as Pick;

/// What `generate` and `generate_from` draw from: the operations every harness of the
/// language applies, the macOS guest's included. Descriptors are left to callers that
/// ask for them by `generate_from_subset`.
const SHARED: [Pick; 18] = [
    Pick::Create,
    Pick::Mkdir,
    Pick::Symlink,
    Pick::Write,
    Pick::Truncate,
    Pick::Setxattr,
    Pick::Removexattr,
    Pick::Chmod,
    Pick::Utimens,
    Pick::Rename,
    Pick::Unlink,
    Pick::Rmdir,
    Pick::Link,
    Pick::Fsync,
    Pick::Commit,
    Pick::Remount,
    Pick::Chown,
    Pick::Mknod,
];

const PICKS: [Pick; 20] = [
    Pick::Create,
    Pick::Mkdir,
    Pick::Symlink,
    Pick::Write,
    Pick::Truncate,
    Pick::Setxattr,
    Pick::Removexattr,
    Pick::Chmod,
    Pick::Utimens,
    Pick::Rename,
    Pick::Unlink,
    Pick::Rmdir,
    Pick::Link,
    Pick::Fsync,
    Pick::Commit,
    Pick::Remount,
    Pick::Open,
    Pick::Close,
    Pick::Chown,
    Pick::Mknod,
];

/// Short names, likely to meet again.
const SHORT: [&str; 6] = ["a", "b", "c", "Doc", "file.txt", "x y"];
/// Names whose case or normalisation rules are easy to get wrong.
const TRICKY: [&str; 10] = [
    "caf\u{e9}",
    "cafe\u{301}",
    "\u{df}",
    "SS",
    "\u{3a3}\u{3af}\u{3c3}\u{3c5}\u{3c6}\u{3bf}\u{3c2}",
    "\u{1c5}",
    "\u{fb01}le",
    "\u{1f4c1}",
    "\u{130}stanbul",
    "\u{212b}ngstr\u{f6}m",
];
/// Lengths a write or attribute takes, around 4 KiB blocks.
const LENGTHS: [u64; 8] = [1, 2, 511, 4095, 4096, 4097, 8193, 65536];
/// Attribute names, passed to the volume as they are.
const XATTRS: [&str; 3] = ["user.a", "user.b", "user.long-name-of-an-attribute"];

impl Generator {
    fn next(&mut self) -> Op {
        // The boundaries the issue names, taken as soon as they arise.
        if let Some(path) = self.created.take()
            && self.rename_after_create
            && self.rng.chance(30)
        {
            return Op::Rename {
                to: self.new_path(),
                from: path,
            };
        }
        if let Some(path) = self.synced.take()
            && self.write_after_sync
            && self.rng.chance(50)
        {
            return self.write(path);
        }
        match PICKS
            .get(self.rng.weighted(&self.weights))
            .copied()
            .unwrap_or(Pick::Commit)
        {
            Pick::Create => {
                let path = self.new_path();
                self.created = Some(path.clone());
                Op::Create {
                    path,
                    mode: *self
                        .rng
                        .pick(&[0o644, 0o600, 0o755, 0o4755])
                        .unwrap_or(&0o644),
                }
            }
            Pick::Mkdir => Op::Mkdir {
                path: self.new_path(),
                mode: 0o755,
            },
            Pick::Mknod => {
                let kind = *self
                    .rng
                    .pick(&[
                        NodeKind::Fifo,
                        NodeKind::Socket,
                        NodeKind::Chardev,
                        NodeKind::Blockdev,
                    ])
                    .unwrap_or(&NodeKind::Fifo);
                let device = matches!(kind, NodeKind::Chardev | NodeKind::Blockdev);
                // Now and then a major macOS's dev_t cannot hold.
                let major = if device && self.rng.chance(5) {
                    256
                } else if device {
                    // Never 0, 0: macOS makes such a device, but its own fsck_apfs -W
                    // then warns of a zero device number (docs/format/census/mknod-chardev.md).
                    1 + self.rng.below(39) as u32
                } else {
                    0
                };
                let minor = if device {
                    *self.rng.pick(&[0, 1, 5, 255, 256, 70_000]).unwrap_or(&0)
                } else {
                    0
                };
                Op::Mknod {
                    path: self.new_path(),
                    kind,
                    mode: *self.rng.pick(&[0o644, 0o600, 0o666]).unwrap_or(&0o644),
                    major,
                    minor,
                }
            }
            Pick::Symlink => {
                let short = ["target", "../up", "/absolute/path"];
                let lengths: &[usize] = if self.macos {
                    &[1023, 4096]
                } else {
                    &[1023, 1024, 2000, 3803, 3804, 4096]
                };
                let pick = self.rng.below((short.len() + lengths.len()) as u64) as usize;
                let target = if let Some(short) = short.get(pick) {
                    (*short).to_owned()
                } else {
                    let len = lengths[pick - short.len()];
                    let mut long = "t/".repeat(len / 2);
                    if !len.is_multiple_of(2) {
                        long.push('t');
                    }
                    long
                };
                Op::Symlink {
                    path: self.new_path(),
                    target,
                }
            }
            Pick::Write => {
                let path = self.data_target();
                self.write(path)
            }
            Pick::Truncate => {
                // Step C truncates a pre-existing compressed file to zero (#160).
                if self.model.step() == Step::C && self.rng.chance(30) {
                    let compressed = self.paths_where(|node| node.flags & UF_COMPRESSED != 0);
                    if let Some(path) = self.rng.pick(&compressed) {
                        return Op::Truncate {
                            path: path.clone(),
                            size: 0,
                        };
                    }
                }
                let path = self.data_target();
                let size = if self.model.step() == Step::Overwrite && self.rng.chance(60) {
                    let edge = (self.data_size(&path) / 4096).saturating_sub(1) * 4096;
                    self.rng
                        .pick(&[0, edge.saturating_sub(1), edge, edge.saturating_add(1)])
                        .copied()
                        .unwrap_or_default()
                } else {
                    self.offset()
                };
                Op::Truncate { path, size }
            }
            Pick::Setxattr => {
                let len = if self.model.step() >= Step::D && self.rng.chance(25) {
                    // Streams, from the first value too large to embed to past Linux's
                    // limit.
                    *self
                        .rng
                        .pick(&[3805, 4096, 4097, 8192, 12289, 65536, 65537])
                        .unwrap_or(&4097)
                } else if self.rng.chance(20) {
                    // Around the largest value an embedded attribute holds.
                    3800 + self.rng.below(8)
                } else {
                    self.rng.below(64)
                };
                Op::Setxattr {
                    path: self.target(|k| matches!(k, Kind::File(_) | Kind::Dir(_))),
                    name: self.xattr_name(),
                    len,
                    seed: self.rng.next(),
                }
            }
            Pick::Removexattr => Op::Removexattr {
                path: self.target(|k| matches!(k, Kind::File(_) | Kind::Dir(_))),
                name: self.xattr_name(),
            },
            Pick::Chmod if self.model.step() >= Step::D && self.rng.chance(20) => Op::Chmod {
                path: self.target(|kind| matches!(kind, Kind::Dir(_))),
                mode: 0o755 | S_ISGID,
            },
            Pick::Chmod => Op::Chmod {
                path: self.target(|_| true),
                mode: *self
                    .rng
                    .pick(&[0o600, 0o644, 0o700, 0o1777])
                    .unwrap_or(&0o644),
            },
            Pick::Utimens => {
                let times = [
                    0,
                    1,
                    999_999_999,
                    1_000_000_000,
                    1_795_000_000_123_456_789,
                    4_102_444_800_000_000_000,
                ];
                Op::Utimens {
                    path: self.target(|_| true),
                    atime_ns: *self.rng.pick(&times).unwrap_or(&0),
                    mtime_ns: *self.rng.pick(&times).unwrap_or(&0),
                }
            }
            Pick::Chown => Op::Chown {
                path: self.target(|_| true),
                // Neither 99, which the comparisons take for any owner, nor always a
                // change: -1 leaves an id.
                uid: *self
                    .rng
                    .pick(&[None, Some(0), Some(501), Some(65534)])
                    .unwrap_or(&None),
                gid: *self
                    .rng
                    .pick(&[None, Some(0), Some(20), Some(65534)])
                    .unwrap_or(&None),
            },
            Pick::Rename => {
                let from = self.target(|_| true);
                let to = if self.rng.chance(30) {
                    // Onto something that exists, or onto another spelling of itself.
                    match self.rng.below(2) {
                        0 => self.target(|_| true),
                        _ => respell(&from),
                    }
                } else {
                    self.new_path()
                };
                Op::Rename { from, to }
            }
            Pick::Unlink => Op::Unlink {
                path: self.delete_target(false),
            },
            Pick::Rmdir => Op::Rmdir {
                path: self.delete_target(true),
            },
            Pick::Link => {
                // Special nodes are scarce in the fixtures, so give them a turn of their own.
                let special = self
                    .rng
                    .chance(25)
                    .then(|| self.paths(|kind| kind.can_link() && !matches!(kind, Kind::File(_))));
                let from = special
                    .as_ref()
                    .and_then(|paths| self.rng.pick(paths))
                    .cloned()
                    .unwrap_or_else(|| self.target(Kind::can_link));
                Op::Link {
                    from,
                    to: self.new_path(),
                }
            }
            Pick::Fsync => {
                let path = if self.model.step() == Step::Overwrite {
                    self.data_target()
                } else {
                    self.target(|k| matches!(k, Kind::File(_) | Kind::Dir(_)))
                };
                self.synced = Some(path.clone());
                Op::Fsync { path }
            }
            Pick::Commit => Op::Commit,
            Pick::Remount => Op::Remount,
            Pick::Open => Op::Open {
                path: self.target(|k| matches!(k, Kind::File(_))),
            },
            Pick::Close => {
                let open: Vec<_> = self.model.handles().collect();
                let handle = match self.rng.pick(&open) {
                    Some(&handle) if !self.rng.chance(5) => handle,
                    // Now and then one that is not open.
                    _ => u32::try_from(self.rng.below(8)).unwrap_or_default(),
                };
                Op::Close { handle }
            }
        }
    }

    fn write(&mut self, path: String) -> Op {
        if self.model.step() == Step::Overwrite && self.rng.chance(60) {
            let size = self.data_size(&path);
            let (offset, len) = if path == "sparse/8m-hole" && size > 4 << 20 {
                ((4 << 20) + 1, 1)
            } else if path.starts_with("clones/") && self.rng.chance(65) {
                // The diverged clone's private middle extent spans 64 to 128 KiB.
                self.rng
                    .pick(&[(65535, 1), (65535, 65538), (8193, 1)])
                    .copied()
                    .unwrap_or((8193, 1))
            } else {
                self.rng
                    .pick(&[(size, 1), (size, 4097), (8193, 1), (4095, 1)])
                    .copied()
                    .unwrap_or((4095, 1))
            };
            return Op::Write {
                path,
                offset,
                len,
                seed: self.rng.next(),
            };
        }
        Op::Write {
            path,
            offset: self.offset(),
            len: *self.rng.pick(&LENGTHS).unwrap_or(&1),
            seed: self.rng.next(),
        }
    }

    fn data_size(&self, path: &str) -> u64 {
        self.model
            .resolve(path)
            .ok()
            .and_then(|id| self.model.node(id))
            .and_then(|node| match &node.kind {
                Kind::File(content) => Some(content.size()),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn data_target(&mut self) -> String {
        if self.model.step() == Step::Overwrite {
            let sparse = "sparse/8m-hole";
            if self.rng.chance(5) && self.data_size(sparse) > 4 << 20 {
                return sparse.to_owned();
            }
            let files =
                self.paths(|kind| matches!(kind, Kind::File(content) if content.size() > 0));
            if self.rng.chance(60) {
                let clones: Vec<_> = files
                    .iter()
                    .filter(|path| path.starts_with("clones/"))
                    .collect();
                if let Some(path) = self.rng.pick(&clones) {
                    return (*path).clone();
                }
            }
            if let Some(path) = self.rng.pick(&files) {
                return path.clone();
            }
        }
        self.target(|kind| matches!(kind, Kind::File(_)))
    }

    /// An offset at, just before or just after a 4 KiB boundary, below 1 MiB.
    fn offset(&mut self) -> u64 {
        let block = self.rng.below(257) * 4096;
        match self.rng.below(4) {
            0 => block,
            1 => block.saturating_sub(1),
            2 => block + 1,
            _ => self.rng.below(1 << 20),
        }
    }

    fn xattr_name(&mut self) -> String {
        // From step D, now and then the fixtures' own streamed attribute.
        if self.model.step() >= Step::D && self.rng.chance(15) {
            return "user.big".to_owned();
        }
        self.rng
            .pick(&XATTRS)
            .copied()
            .unwrap_or("user.a")
            .to_owned()
    }

    /// A path for a new object: a name under some directory, often one that collides
    /// with a sibling under the volume's rules.
    fn new_path(&mut self) -> String {
        let dirs = self.paths(|k| matches!(k, Kind::Dir(_)));
        let dir = if self.rng.chance(25) {
            String::new()
        } else {
            self.rng.pick(&dirs).cloned().unwrap_or_default()
        };
        let id = match dir.as_str() {
            "" => Some(ROOT),
            dir => self.model.resolve(dir).ok(),
        };
        let siblings = id.map(|id| self.names_in(id)).unwrap_or_default();
        let name = match self.rng.below(100) {
            0..40 => self.rng.pick(&SHORT).copied().unwrap_or("a").to_owned(),
            40..55 => match self.rng.pick(&siblings) {
                Some(sibling) => respell(sibling),
                None => "Doc".to_owned(),
            },
            55..70 => self.rng.pick(&TRICKY).copied().unwrap_or("a").to_owned(),
            70..80 => match self.rng.below(4) {
                0 => "n".repeat(255),
                1 => format!("{}x", "\u{e9}".repeat(127)),
                2 => "N".repeat(255),
                _ => "n".repeat(256),
            },
            _ => format!("f{}", self.rng.below(1000)),
        };
        join(&dir, &name)
    }

    /// The path of an existing object of a kind `want` accepts. Before step D most are
    /// objects this session created, since changing the others is refused; one in five
    /// is pre-existing, to see the refusal.
    fn target(&mut self, want: impl Fn(&Kind) -> bool) -> String {
        let fresh = self.model.step() < Step::D && !self.rng.chance(20);
        let all = self.paths_where(|n| want(&n.kind) && (!fresh || n.created));
        match self.rng.pick(&all) {
            Some(path) => path.clone(),
            None => self.new_path(),
        }
    }

    fn delete_target(&mut self, directory: bool) -> String {
        if self.model.step() != Step::C {
            return self.target(|kind| matches!(kind, Kind::Dir(_)) == directory);
        }
        let known = if directory {
            self.paths(|kind| matches!(kind, Kind::Dir(entries) if entries.is_empty()))
        } else {
            // The large fixture mostly contains empty files. Pick sharing and
            // data-bearing inodes more often so their stream counts are exercised,
            // and now and then a special file, of which a fixture holds one.
            let shared = self.rng.chance(25);
            let with_data = self.rng.chance(50);
            let special = self.rng.chance(5);
            self.paths_where(|node| match &node.kind {
                _ if special => matches!(node.kind, Kind::Fifo),
                Kind::File(content) => {
                    (!shared || node.nlink > 1) && (!with_data || content.size() != 0)
                }
                Kind::Symlink(_) => !shared && !with_data,
                _ => false,
            })
        };
        self.rng
            .pick(&known)
            .cloned()
            .unwrap_or_else(|| self.target(|kind| matches!(kind, Kind::Dir(_)) == directory))
    }

    fn paths(&self, want: impl Fn(&Kind) -> bool) -> Vec<String> {
        self.paths_where(|n| want(&n.kind))
    }

    fn paths_where(&self, want: impl Fn(&Node) -> bool) -> Vec<String> {
        self.model
            .paths()
            .into_iter()
            .filter(|(_, id)| self.model.node(*id).is_some_and(&want))
            .map(|(path, _)| path)
            .collect()
    }

    fn names_in(&self, dir: NodeId) -> Vec<String> {
        match self.model.node(dir).map(|n| &n.kind) {
            Some(Kind::Dir(entries)) => entries.values().map(|e| e.name.clone()).collect(),
            _ => Vec::new(),
        }
    }
}

/// The last component of `path` in its other case, else its other normalisation form,
/// else with a suffix.
fn respell(path: &str) -> String {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let name = other_case(name)
        .or_else(|| other_form(name))
        .unwrap_or_else(|| format!("{name}2"));
    join(dir, &name)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}
