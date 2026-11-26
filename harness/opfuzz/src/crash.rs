//! Every crash state of every one- and two-operation step-A workload (#71), of step C's,
//! whose vocabulary adds deletes of pre-existing entries (#82), and of step D's, which adds
//! overwrites and the rewrite of compressed files (#87); seeded samples of three; and
//! `open_writer`, timed commits while a file stays open (#224).
//!
//! A workload runs once through the writer on a `RecordingDevice` over a copy of the
//! template, as the operation harness drives it, with `fsync` marks where each returns.
//! A `commit` operation commits as the mount's timer does. Its log is cut at every commit: a crash can only land between the state before a
//! commit and the state after it. Each piece is judged on its own with
//! `russet_write::crash::judge_log`, from the image the commits before it left and the
//! model as of its first operation.

use std::sync::Arc;

use russet_core::{BlockDevice, WritableDevice};
use russet_model::Model;
use russet_model::Op;
use russet_model::ops::NodeKind;
use russet_write::crash::{
    CrashPoint, Image, Overlay, Persistence, ReleaseReport, RunReport, judge_log_forbidding,
    release_order,
};
use russet_write::device::{Log, Op as DeviceOp, RecordingDevice};
use serde::{Deserialize, Serialize};

use crate::image::{Template, show};
use crate::writer::Writer;

/// The vocabulary: two directories, three names, two data sizes. On a case-insensitive
/// volume `a` and `A` are one name; on any volume the two spellings of `café` are.
const DIRS: [&str; 2] = ["", "empty"];
const NAMES: [&str; 3] = ["a", "A", "caf\u{e9}"];
const SIZES: [u64; 2] = [100, 20_000];
/// The symlinks' target, long and distinctive enough to search a crash state for: it is
/// stored in a catalog node, so on an encrypted volume it must never appear on disk.
const SYMLINK_TARGET: &str = "russet-crash-marker-symlink-target";
/// The length of the plaintext samples searched for.
const MARKER: usize = 32;

/// What a workload writes in plaintext, which no crash state of an encrypted volume may
/// show: the symlink target, and of each write's data the first `MARKER` bytes of every
/// block it starts in.
pub fn markers(ops: &[Op]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            Op::Symlink { target, .. } => out.push(target.as_bytes().to_vec()),
            Op::Write {
                offset, len, seed, ..
            } => {
                let bytes = russet_model::content::data(*seed, *len);
                let mut at = 0usize;
                while at < bytes.len() {
                    let end = (at + MARKER).min(bytes.len());
                    if end - at == MARKER {
                        out.push(bytes[at..end].to_vec());
                    }
                    // The next block start of the file, as an offset into the write.
                    let file = *offset + at as u64;
                    at += (4096 - (file % 4096)) as usize;
                }
            }
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The step C vocabulary's deletes of entries every full fixture holds (`gpt`,
/// `plain-cs` and the encrypted ones): data in one and two blocks, the primary and the
/// other name of a hard link, an original and a diverged clone, a long symlink, a
/// streamed attribute, a resource fork, a sparse file, a FIFO and an empty directory.
const PREEXISTING: [&str; 10] = [
    "files/size-4097",
    "links/a/file",
    "links/b/file",
    "clones/original",
    "clones/diverged",
    "symlinks/long",
    "xattrs/big",
    "rsrc/file",
    "sparse/8m-hole",
    "special/fifo",
];

/// What a campaign's workloads may do, and how the writer runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
pub enum Mode {
    /// Step A: creation and writes to what the workload made.
    Create,
    /// Step C: also deletes of what existed before the mount, with queue release.
    Delete,
    /// Step D's data changes: also writes and truncates of what existed before the
    /// mount (#87).
    Overwrite,
    /// All of step D: also renames over names, links, mode, time and attribute changes of
    /// what existed before the mount (#85).
    Metadata,
}

impl Mode {
    pub fn delete(self) -> bool {
        self != Mode::Create
    }

    pub fn overwrite(self) -> bool {
        matches!(self, Mode::Overwrite | Mode::Metadata)
    }

    /// The step whose rules the writer follows.
    pub fn step(self) -> russet_model::Step {
        match self {
            Mode::Create => russet_model::Step::A,
            Mode::Delete => russet_model::Step::C,
            Mode::Overwrite => russet_model::Step::Overwrite,
            Mode::Metadata => russet_model::Step::D,
        }
    }

    fn of(recorded: &Recorded) -> Self {
        match (recorded.metadata, recorded.overwrite, recorded.delete) {
            (true, _, _) => Mode::Metadata,
            (_, true, _) => Mode::Overwrite,
            (_, _, true) => Mode::Delete,
            _ => Mode::Create,
        }
    }
}

/// Step D's changes to pre-existing files every full fixture holds: a write across a block
/// boundary, writes inside a clone and its original, a write into a sparse file's hole,
/// a shrink and a growth.
fn overwrites() -> Vec<Op> {
    let write = |path: &str, offset, len, seed| Op::Write {
        path: path.into(),
        offset,
        len,
        seed,
    };
    let truncate = |path: &str, size| Op::Truncate {
        path: path.into(),
        size,
    };
    vec![
        write("files/size-4097", 4095, 2, 11),
        write("clones/clone", 65_535, 20, 12),
        write("clones/original", 0, 1, 13),
        write("sparse/8m-hole", 4 << 20, 4096, 14),
        truncate("files/size-4097", 1),
        truncate("files/size-1", 9000),
    ]
}

/// #85's changes to pre-existing objects every full fixture holds: a rename over another
/// pre-existing file, a hard link, a rename of a linked name, a mode, time and owner
/// change (#184), a large attribute replacing a small one, a streamed attribute's
/// removal, a FIFO and a character device (#187, and #193 on encrypted volumes), and a
/// hard link to the fixture's FIFO (#203).
fn metadata_changes() -> Vec<Op> {
    vec![
        Op::Rename {
            from: "files/size-1".into(),
            to: "files/size-0".into(),
        },
        Op::Link {
            from: "files/size-4097".into(),
            to: "links/c".into(),
        },
        Op::Rename {
            from: "links/a/file".into(),
            to: "links/b/renamed".into(),
        },
        Op::Chmod {
            path: "files/size-4097".into(),
            mode: 0o600,
        },
        Op::Utimens {
            path: "files/size-1".into(),
            atime_ns: 1,
            mtime_ns: 2,
        },
        Op::Chown {
            path: "files/size-4097".into(),
            uid: Some(501),
            gid: Some(20),
        },
        Op::Setxattr {
            path: "xattrs/small".into(),
            name: "user.small".into(),
            len: 5000,
            seed: 31,
        },
        Op::Removexattr {
            path: "xattrs/big".into(),
            name: "user.big".into(),
        },
        Op::Mknod {
            path: "links/fifo".into(),
            kind: NodeKind::Fifo,
            mode: 0o644,
            major: 0,
            minor: 0,
        },
        Op::Link {
            from: "special/fifo".into(),
            to: "links/fifo-link".into(),
        },
        Op::Mknod {
            path: "links/tty".into(),
            kind: NodeKind::Chardev,
            mode: 0o600,
            major: 3,
            minor: 2,
        },
    ]
}

/// Step D's changes to the `compressed` fixture's files: appends and writes that rewrite
/// fork- and inline-form files as ordinary ones, a cut, a truncate to zero and a
/// same-size truncate, which keeps the file compressed, and one unlink.
fn conversions() -> Vec<Op> {
    vec![
        Op::Write {
            path: "aa-zlib/text-200k".into(),
            offset: 204_800,
            len: 1,
            seed: 21,
        },
        Op::Write {
            path: "aa-lzvn/text-3k".into(),
            offset: 1000,
            len: 10,
            seed: 22,
        },
        Op::Truncate {
            path: "aa-lzfse/text-200k".into(),
            size: 100,
        },
        Op::Truncate {
            path: "aa-lzbitmap/text-3k".into(),
            size: 0,
        },
        Op::Truncate {
            path: "aa-copy/text-3k".into(),
            size: 3072,
        },
        Op::Unlink {
            path: "aa-zlib/text-3k".into(),
        },
    ]
}

/// Every operation of `mode`'s vocabulary: step A's; at step C its deletes too, of
/// pre-existing entries and of the names step A's operations make; at step D its
/// overwrites too, or on the `compressed` fixture (`compressed`) its conversions.
pub fn vocabulary(mode: Mode, compressed: bool) -> Vec<Op> {
    let mut ops = Vec::new();
    if mode.overwrite() {
        ops.extend(if compressed {
            conversions()
        } else {
            overwrites()
        });
    }
    if mode == Mode::Metadata && !compressed {
        ops.extend(metadata_changes());
    }
    if mode.delete() {
        if !compressed {
            ops.extend(PREEXISTING.map(|path| Op::Unlink { path: path.into() }));
        }
        ops.push(Op::Rmdir {
            path: "empty".into(),
        });
        for path in ["a", "empty/a"] {
            ops.push(Op::Unlink { path: path.into() });
            ops.push(Op::Rmdir { path: path.into() });
        }
    }
    for dir in DIRS {
        for name in NAMES {
            let path = if dir.is_empty() {
                name.to_owned()
            } else {
                format!("{dir}/{name}")
            };
            ops.push(Op::Create {
                path: path.clone(),
                mode: 0o644,
            });
            ops.push(Op::Mkdir {
                path: path.clone(),
                mode: 0o755,
            });
            ops.push(Op::Symlink {
                path: path.clone(),
                target: SYMLINK_TARGET.into(),
            });
            for (seed, len) in (1..).zip(SIZES) {
                ops.push(Op::Write {
                    path: path.clone(),
                    offset: 0,
                    len,
                    seed,
                });
            }
        }
    }
    ops
}

fn fsync(op: &Op) -> Op {
    Op::Fsync {
        path: op.path().unwrap_or_default().to_owned(),
    }
}

/// Every workload of one operation, alone and followed by an `fsync` of its path, and
/// of two, with and without an `fsync` of the first one's path between them.
pub fn workloads(mode: Mode, compressed: bool) -> Vec<Vec<Op>> {
    let vocabulary = vocabulary(mode, compressed);
    let mut out = Vec::new();
    for a in &vocabulary {
        out.push(vec![a.clone()]);
        out.push(vec![a.clone(), fsync(a)]);
    }
    for a in &vocabulary {
        for b in &vocabulary {
            out.push(vec![a.clone(), b.clone()]);
            out.push(vec![a.clone(), fsync(a), b.clone()]);
        }
    }
    out
}

/// A copy that keeps one file open across two timed commits and a group `fsync` (#224):
/// the held file gets data, three other files are written and closed, and the timer
/// commits. A patch of the held file's first, now committed, block and a fourth closed
/// file follow, published by the fourth's `fsync`; then the held file grows and closes.
/// Each commit publishes the held file as written so far.
pub fn open_writer() -> Vec<Op> {
    let held = "held-open";
    let create = |path: &str| Op::Create {
        path: path.into(),
        mode: 0o644,
    };
    let open = |path: &str| Op::Open { path: path.into() };
    let write = |path: &str, offset, len, seed| Op::Write {
        path: path.into(),
        offset,
        len,
        seed,
    };
    // Descriptors are numbered in the order they open: the held file's is 0.
    let closed = |handle: u32| {
        let path = format!("closed-{handle}");
        [
            create(&path),
            open(&path),
            write(&path, 0, 100, u64::from(handle) + 1),
            Op::Close { handle },
        ]
    };
    let mut ops = vec![create(held), open(held), write(held, 0, 4097, 1)];
    ops.extend((1..=3).flat_map(closed));
    ops.extend([Op::Commit, write(held, 0, 2, 5)]);
    ops.extend(closed(4));
    ops.extend([
        Op::Fsync {
            path: "closed-4".into(),
        },
        write(held, 4097, 20_000, 7),
        Op::Close { handle: 0 },
    ]);
    ops
}

/// `count` workloads of three operations drawn from the vocabulary by `seed`, each
/// followed by an `fsync` of its path one time in three.
pub fn triples(mode: Mode, compressed: bool, count: usize, seed: u64) -> Vec<Vec<Op>> {
    let vocabulary = vocabulary(mode, compressed);
    let mut state = seed;
    let mut next = || {
        state = russet_model::content::splitmix64(state);
        state
    };
    (0..count)
        .map(|_| {
            let mut ops = Vec::new();
            for _ in 0..3 {
                let pick = usize::try_from(next() % vocabulary.len() as u64).unwrap_or(0);
                let op = vocabulary[pick].clone();
                let synced = next().is_multiple_of(3);
                if synced {
                    ops.extend([op.clone(), fsync(&op)]);
                } else {
                    ops.push(op);
                }
            }
            ops
        })
        .collect()
}

/// One workload's run: its whole log and where each commit's piece begins.
#[derive(Debug, Deserialize, Serialize)]
pub struct Recorded {
    pub ops: Vec<Op>,
    #[serde(skip)]
    pub log: Log,
    /// Each piece as its first log entry and its first operation. The last piece runs
    /// to the end of the log, the unmount's write of block 0 included.
    pub pieces: Vec<(usize, usize)>,
    /// Whether the writer ran with step C's deletes and queue release.
    #[serde(default)]
    pub delete: bool,
    /// Whether it could also overwrite existing files, as step D does.
    #[serde(default)]
    pub overwrite: bool,
    /// Whether it followed all of step D's rules, renames and links included.
    #[serde(default)]
    pub metadata: bool,
}

/// Runs `ops` on a recording copy of `template` and returns the log, cut at commits.
/// Every errno must be the model's. With `delete` the writer deletes pre-existing
/// entries and releases main-queue entries as step C does, and the model is step C's;
/// with `overwrite` too it changes existing files, and the model knows their content.
pub(crate) fn record(template: &Template, ops: &[Op], mode: Mode) -> Result<Recorded, String> {
    let device = Arc::new(RecordingDevice::new(template.image.overlay()));
    let mut writer = Writer::mount_with_options(
        device.clone(),
        template.floor,
        template.waive_floor,
        russet_write::commit::Options {
            release_session_blocks: mode.delete(),
        },
        template.key(),
        mode.step(),
    )?;
    if writer.read_only().is_some() {
        return Err("the template mounts read-only".into());
    }
    let mut model = model_for(template, mode)?;
    let mut pieces = vec![(0, 0)];
    let mut cut = |device: &RecordingDevice<Overlay>, next_op: usize| {
        let at = device.log().ops.len();
        if pieces.last().is_some_and(|&(start, _)| start < at) {
            pieces.push((at, next_op));
        }
    };
    for (i, op) in ops.iter().enumerate() {
        let result = writer.apply(op, false)?;
        let mut committed = writer.committed_early();
        // A successful fsync ends its piece even when it has nothing to commit, such as
        // after a chown to the same owner: its promise holds in every later state of its
        // piece, so the piece must not take in later changes to the same path.
        let synced = result.is_ok() && matches!(op, Op::Fsync { .. });
        if synced || matches!(op, Op::Commit) {
            committed |= writer.commit().map_err(show)?;
        }
        if synced {
            device.mark_synced(i as u64);
        }
        let expected = model.apply(op).map_err(|e| e.code());
        if result != expected {
            return Err(format!(
                "operation {i}: expected {expected:?}, got {result:?}\n{op}"
            ));
        }
        if committed || synced {
            cut(&device, i + 1);
        }
    }
    writer.commit().map_err(show)?;
    writer.close()?;
    drop(writer);
    let log = device.log();
    Ok(Recorded {
        ops: ops.to_vec(),
        log,
        pieces,
        delete: mode.delete(),
        overwrite: mode.overwrite(),
        metadata: mode == Mode::Metadata,
    })
}

/// The template's model, at step C for a delete workload, and at the overwrite step with
/// the fixture's file contents for an overwrite one.
fn model_for(template: &Template, mode: Mode) -> Result<Model, String> {
    let mut model = if mode.overwrite() {
        template.overwrite_model()?.clone()
    } else {
        template.model.clone()
    };
    model.set_step(mode.step());
    Ok(model)
}

/// One commit's piece of a recording: its log, the image and model before it, and the
/// operations it commits.
pub(crate) struct Piece<'a> {
    pub log: Log,
    pub image: Image,
    pub before: Model,
    pub ops: &'a [Op],
}

/// The pieces of `recorded`, each starting where the commits before it left the image.
pub(crate) fn pieces<'a>(
    template: &Template,
    recorded: &'a Recorded,
) -> Result<Vec<Piece<'a>>, String> {
    let mut model = model_for(template, Mode::of(recorded))?;
    let mut image = template.image.clone();
    let mut out = Vec::new();
    for (k, &(start, first)) in recorded.pieces.iter().enumerate() {
        let (end, last) = recorded
            .pieces
            .get(k + 1)
            .copied()
            .unwrap_or((recorded.log.ops.len(), recorded.ops.len()));
        let ops = recorded
            .ops
            .get(first..last)
            .ok_or("piece outside the workload")?;
        let log = Log {
            ops: recorded
                .log
                .ops
                .get(start..end)
                .ok_or("piece outside the log")?
                .iter()
                .map(|op| match op {
                    // A mark names its operation within the piece.
                    DeviceOp::Synced { op } => DeviceOp::Synced {
                        op: op - first as u64,
                    },
                    op => op.clone(),
                })
                .collect(),
        };
        let next = image.after(&log).map_err(show)?;
        let mut after = model.clone();
        for op in ops {
            let _ = after.apply(op);
        }
        out.push(Piece {
            log,
            image,
            before: model,
            ops,
        });
        image = next;
        model = after;
    }
    Ok(out)
}

/// Proves the release order of `recorded`'s whole session, and so of all its crash
/// states: `russet_write::crash::release_order`.
pub(crate) fn release(template: &Template, recorded: &Recorded) -> Result<ReleaseReport, String> {
    release_order(&recorded.log, &template.image, &template.keys())
}

/// Judges every crash state of every piece of `recorded`. On an encrypted fixture a
/// state that shows any of the workload's plaintext (`markers`) also fails.
pub(crate) fn judge(template: &Template, recorded: &Recorded) -> Result<Vec<RunReport>, String> {
    let markers = if template.key().is_some() {
        markers(&recorded.ops)
    } else {
        Vec::new()
    };
    // The search covers what each state wrote; the template itself must hold none.
    if let Some(m) = find_any(&template.image, &markers)? {
        return Err(format!("the template already holds the marker {m:?}"));
    }
    pieces(template, recorded)?
        .iter()
        .map(|p| {
            judge_log_forbidding(
                &p.log,
                &p.image,
                &p.before,
                p.ops,
                &template.keys(),
                &markers,
            )
        })
        .collect()
}

/// The first of `markers` that `image` holds anywhere, read a MiB at a time.
fn find_any<'m>(image: &Image, markers: &'m [Vec<u8>]) -> Result<Option<&'m Vec<u8>>, String> {
    const WINDOW: u64 = 1 << 20;
    let Some(overlap) = markers.iter().map(|m| m.len() as u64).max() else {
        return Ok(None);
    };
    let finders: Vec<_> = markers.iter().map(memchr::memmem::Finder::new).collect();
    let mut buf = Vec::new();
    // Each window reaches into the next by a marker's length, so none is missed at an edge.
    for start in (0..image.len()).step_by(WINDOW as usize) {
        let end = (start + WINDOW + overlap).min(image.len());
        buf.resize((end - start) as usize, 0);
        image.read_at(start, &mut buf).map_err(show)?;
        if let Some(i) = finders.iter().position(|f| f.find(&buf).is_some()) {
            return Ok(markers.get(i));
        }
    }
    Ok(None)
}

/// Whether a crash state lies around its commit's superblock: past the flush that
/// makes the checkpoint's other blocks durable, but short of the whole commit and the
/// unmount's block 0. The superblock is then missing, torn, or written with block 0
/// still stale or torn. The writer writes the superblock alone between two flushes, so
/// no state holds it without a checkpoint block; these are the states that come
/// closest, and the macOS sample favours them. `block0` is the container's first byte
/// on the device, whose superblock copy at unmount is not a checkpoint's.
pub(crate) fn around_superblock(log: &Log, point: &CrashPoint, block0: u64) -> bool {
    let Some(superblock) = log.ops.iter().position(|op| {
        matches!(op, DeviceOp::Write { offset, data }
            if *offset != block0 && data.get(32..36) == Some(b"NXSB".as_slice()))
    }) else {
        return false;
    };
    let Some(flush) = log
        .ops
        .iter()
        .take(superblock)
        .rposition(|op| matches!(op, DeviceOp::Flush))
    else {
        return false;
    };
    let whole = matches!(point.persistence, Persistence::Prefix) && point.cut == log.ops.len();
    point.cut > flush + 1 && !whole
}

/// One crash state of the macOS sample.
#[derive(Debug, Deserialize, Serialize)]
pub struct Sampled {
    pub id: usize,
    pub workload: usize,
    pub piece: usize,
    pub point: String,
    pub around_superblock: bool,
    /// For a torn state, what the torn write held: `block 0`, `ring superblock` (a
    /// checkpoint's superblock in the descriptor area), `ring map` (a checkpoint-map
    /// block) or `other`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub torn: Option<String>,
    /// Whether the torn write's unwritten sectors hold garbage rather than old data.
    #[serde(default)]
    pub garbage: bool,
    /// Whether the crash came before the commit's first flush completed, so that none of
    /// its checkpoint is durable and only some of its first writes reached the disk.
    #[serde(default)]
    pub before_flush: bool,
}

/// Whether `point` lies before the first flush of `log` completed.
fn before_first_flush(log: &Log, point: &CrashPoint) -> bool {
    let Some(flush) = log.ops.iter().position(|op| matches!(op, DeviceOp::Flush)) else {
        return false;
    };
    match point.persistence {
        Persistence::Torn { write, .. } => write < flush,
        Persistence::Prefix | Persistence::Subset(_) => point.cut <= flush,
    }
}

/// What the torn write of a torn state held, for the macOS verdicts.
fn torn_kind(log: &Log, point: &CrashPoint, block0: u64) -> (Option<String>, bool) {
    let Persistence::Torn { write, garbage, .. } = point.persistence else {
        return (None, false);
    };
    let kind = match log.ops.get(write) {
        Some(DeviceOp::Write { offset, data }) if data.get(32..36) == Some(b"NXSB".as_slice()) => {
            if *offset == block0 {
                "block 0"
            } else {
                "ring superblock"
            }
        }
        // o_type's low half: OBJECT_TYPE_CHECKPOINT_MAP.
        Some(DeviceOp::Write { data, .. }) if data.get(24..26) == Some([0x0c, 0].as_slice()) => {
            "ring map"
        }
        _ => "other",
    };
    (Some(kind.into()), garbage)
}

/// Runs `ops` through the writer on `device`, a copy of `template` on a real block
/// device, behind a `RecordingDevice`, and returns what the recording saw. The
/// dm-log-writes cross-check compares it with what reached the kernel.
pub(crate) fn record_on<D: WritableDevice + 'static>(
    template: &Template,
    device: D,
    ops: &[Op],
) -> Result<Log, String> {
    let device = Arc::new(RecordingDevice::new(device));
    let mut writer = Writer::mount(
        device.clone(),
        template.floor,
        template.waive_floor,
        template.key(),
    )?;
    for (i, op) in ops.iter().enumerate() {
        let result = writer.apply(op, false)?;
        let synced = result.is_ok() && matches!(op, Op::Fsync { .. });
        if synced || matches!(op, Op::Commit) {
            writer.commit().map_err(show)?;
        }
        if synced {
            device.mark_synced(i as u64);
        }
    }
    writer.commit().map_err(show)?;
    writer.close()?;
    drop(writer);
    Ok(device.log())
}

/// Picks `count` crash states of the gate's workloads for macOS, half of them, where
/// there are enough, around their commit's superblock (`around_superblock`), and
/// writes the sample to `out`: `template.img`, each state as the 4 KiB blocks where it
/// differs from the template in `states.bin`, its description in `states.jsonl`, and
/// the manifests each commit's earlier and later states must match in `expected/`.
///
/// `states.bin` is `RCS1`, then for each state its id and block count as little-endian
/// `u32`, and each block as its byte offset, a little-endian `u64`, and its 4096 bytes.
pub(crate) fn sample(
    template: &Template,
    count: usize,
    seed: u64,
    mode: Mode,
    out: &std::path::Path,
) -> Result<String, String> {
    sample_of(template, &workloads(mode, false), count, seed, mode, out)
}

/// `sample` of the crash states of `workloads`, recorded under `mode`'s rules.
pub(crate) fn sample_of(
    template: &Template,
    workloads: &[Vec<Op>],
    count: usize,
    seed: u64,
    mode: Mode,
    out: &std::path::Path,
) -> Result<String, String> {
    use rayon::prelude::*;
    use russet_model::content::splitmix64;
    use std::io::Write;

    // Every state of every piece, by workload, piece and position, with its kind.
    let all: Vec<(usize, usize, usize, bool)> = workloads
        .par_iter()
        .enumerate()
        .map(|(w, ops)| -> Result<Vec<_>, String> {
            let recorded = record(template, ops, mode)?;
            let mut found = Vec::new();
            for (k, piece) in pieces(template, &recorded)?.iter().enumerate() {
                for (i, state) in russet_write::crash::states(&piece.log, &piece.image).enumerate()
                {
                    let favoured = around_superblock(&piece.log, state.point(), template.offset);
                    found.push((w, k, i, favoured));
                }
            }
            Ok(found)
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    let (mut favoured, mut rest): (Vec<_>, Vec<_>) = all.iter().partition(|s| s.3);
    let mut seed = seed;
    let mut shuffle = |v: &mut Vec<&(usize, usize, usize, bool)>| {
        for end in (1..v.len()).rev() {
            seed = splitmix64(seed);
            v.swap(end, (seed % (end as u64 + 1)) as usize);
        }
    };
    shuffle(&mut favoured);
    shuffle(&mut rest);
    let take = favoured.len().min(count / 2);
    let mut chosen: Vec<_> = favoured
        .iter()
        .take(take)
        .chain(rest.iter().take(count - take))
        .map(|&&s| s)
        .collect();
    chosen.sort_unstable();

    std::fs::create_dir_all(out.join("expected")).map_err(show)?;
    write_sparse(&template.image, &out.join("template.img"))?;
    let mut bin =
        std::io::BufWriter::new(std::fs::File::create(out.join("states.bin")).map_err(show)?);
    let mut jsonl =
        std::io::BufWriter::new(std::fs::File::create(out.join("states.jsonl")).map_err(show)?);
    bin.write_all(b"RCS1").map_err(show)?;
    let mut id = 0usize;
    for (w, group) in chosen.chunk_by(|a, b| a.0 == b.0).map(|g| (g[0].0, g)) {
        let recorded = record(template, &workloads[w], mode)?;
        let pieces = pieces(template, &recorded)?;
        for (k, piece) in pieces.iter().enumerate() {
            // What the earlier pieces wrote, which every state of this one holds.
            let start = recorded.pieces.get(k).map_or(0, |p| p.0);
            let earlier: Vec<_> = recorded.log.ops[..start]
                .iter()
                .filter_map(|op| match op {
                    DeviceOp::Write { offset, data } => Some((*offset, data.len())),
                    _ => None,
                })
                .collect();
            let wanted: Vec<usize> = group.iter().filter(|s| s.1 == k).map(|s| s.2).collect();
            if wanted.is_empty() {
                continue;
            }
            let mut after = piece.before.clone();
            for op in piece.ops {
                let _ = after.apply(op);
            }
            let name = |side: &str| out.join("expected").join(format!("{w}-{k}-{side}.json"));
            std::fs::write(name("before"), piece.before.to_manifest()).map_err(show)?;
            std::fs::write(name("after"), after.to_manifest()).map_err(show)?;
            for (i, state) in russet_write::crash::states(&piece.log, &piece.image).enumerate() {
                if !wanted.contains(&i) {
                    continue;
                }
                let image = state.materialize().map_err(show)?;
                let blocks = changed_blocks(
                    &template.image,
                    &*image,
                    earlier.iter().copied().chain(state.written()),
                )?;
                bin.write_all(&(id as u32).to_le_bytes()).map_err(show)?;
                bin.write_all(&(blocks.len() as u32).to_le_bytes())
                    .map_err(show)?;
                for (offset, data) in blocks {
                    bin.write_all(&offset.to_le_bytes()).map_err(show)?;
                    bin.write_all(&data).map_err(show)?;
                }
                let (torn, garbage) = torn_kind(&piece.log, state.point(), template.offset);
                let sampled = Sampled {
                    id,
                    workload: w,
                    piece: k,
                    point: format!("{:?}", state.point()),
                    torn,
                    garbage,
                    before_flush: before_first_flush(&piece.log, state.point()),
                    around_superblock: around_superblock(
                        &piece.log,
                        state.point(),
                        template.offset,
                    ),
                };
                serde_json::to_writer(&mut jsonl, &sampled).map_err(show)?;
                jsonl.write_all(b"\n").map_err(show)?;
                id += 1;
            }
        }
    }
    bin.flush().map_err(show)?;
    jsonl.flush().map_err(show)?;
    Ok(format!(
        "{id} states of {} ({} around the superblock, {take} of them taken)",
        all.len(),
        favoured.len()
    ))
}

/// The 4 KiB blocks of `ranges` where `state` differs from `template`, by byte offset in
/// order, with the state's bytes.
fn changed_blocks(
    template: &Image,
    state: &dyn BlockDevice,
    ranges: impl IntoIterator<Item = (u64, usize)>,
) -> Result<Vec<(u64, Vec<u8>)>, String> {
    let blocks: std::collections::BTreeSet<u64> = ranges
        .into_iter()
        .flat_map(|(offset, len)| offset / 4096..(offset + len as u64).div_ceil(4096))
        .collect();
    let (mut old, mut new) = (vec![0; 4096], vec![0; 4096]);
    let mut out = Vec::new();
    for block in blocks {
        template.read_at(block * 4096, &mut old).map_err(show)?;
        state.read_at(block * 4096, &mut new).map_err(show)?;
        if old != new {
            out.push((block * 4096, new.clone()));
        }
    }
    Ok(out)
}

/// Writes `image` to `path` as a sparse file: the MiB runs that hold only zeros are
/// left as holes, so a 2 TB container takes the space of what it holds.
fn write_sparse(image: &Image, path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::FileExt;
    const RUN: u64 = 1 << 20;
    let file = std::fs::File::create(path).map_err(show)?;
    let mut buf = Vec::new();
    for start in (0..image.len()).step_by(RUN as usize) {
        buf.resize(RUN.min(image.len() - start) as usize, 0);
        image.read_at(start, &mut buf).map_err(show)?;
        if buf.iter().any(|&b| b != 0) {
            file.write_all_at(&buf, start).map_err(show)?;
        }
    }
    file.set_len(image.len()).map_err(show)
}
