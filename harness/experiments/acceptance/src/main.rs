//! `accept` commits hand-built create-only transactions to a copy of a fixture, in place,
//! for the acceptance experiment (issue 55). It is an experiment, not the writer: it reads
//! with russet-core, builds each commit in memory, and writes it through russet-write's
//! guard over russet-core's `FileDevice::open_rw`, in the order the design gives: new
//! blocks, flush, superblock, flush, then block 0.
//!
//!   accept <image> <variant> [write-log]
//!
//! The `base` variant can also record its write log, marking the successful fsync
//! right after the checkpoint superblock's flush.
//!
//! Variants:
//!   base      one commit: an empty file `russet-accept` in the root directory
//!   noblock0  base, leaving block 0 as it was
//!   nostamp   base, leaving `apfs_modified_by` as it was
//!   many      200 commits, each one empty file `many-NNN` in the root; no main-queue
//!             entry is ever released
//!   split     one commit: a directory `split` and empty files in it until the catalog's
//!             last leaf has split
//!   single    split, then a second commit removing all but one of the files whose inodes
//!             are in the last leaf, leaving it one record
//!   empty     split, then a second commit removing all of them, leaving it empty
//!   emptied   as empty, but the emptied leaf is taken out of the tree: its entry removed
//!             from its parent, its mapping removed and its block freed
//!
//! It prints each commit's xid and the blocks it wrote.

mod node;
mod ops;
mod tree;
mod tx;

use std::num::NonZeroU32;
use std::path::Path;
use std::process::ExitCode;

use russet_core::device::AlignedBuf;
use russet_core::{FileDevice, WritableDevice};
use russet_write::device::{Bitmap, GuardDevice, Log, RecordingDevice};

use tx::{Commit, Img, Options, Tx};

pub type Result<T> = std::result::Result<T, String>;

pub fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
pub fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap_or_default())
}
pub fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default())
}

const ROOT_DIR: u64 = 2;
const BASE_NAME: &str = "russet-accept";
const BASE_FSYNC: u64 = 1; // `create`, then `fsync` in the crash workload.
const FULL: Options = Options {
    block0: true,
    stamp: true,
};

/// Writes `c` to the image through the guard, and into `img`.
fn apply<D: WritableDevice>(
    dev: D,
    img: &mut Img,
    c: &Commit,
    synced: impl FnOnce(&D),
) -> Result<GuardDevice<D>> {
    let bs = img.bs;
    let blocks = (img.b.len() / bs) as u64;
    let mut bitmap = Bitmap::new(blocks);
    for b in 0..blocks.min(c.committed_bitmap.len() as u64 * 8) {
        if c.committed_bitmap[(b / 8) as usize] & (1 << (b % 8)) != 0 {
            bitmap.set(b);
        }
    }
    let allowed = c.fixed_writes.iter().map(|&b| b..b + 1).collect();
    let g = GuardDevice::new(
        dev,
        NonZeroU32::new(bs as u32).ok_or("block size")?,
        bitmap,
        allowed,
    );
    let write = |b: u64, data: &[u8]| -> Result<()> {
        let mut buf = AlignedBuf::zeroed(bs);
        buf.copy_from_slice(data);
        g.write_at(b * bs as u64, &buf)
            .map_err(|e| format!("block {b}: {e}"))
    };
    for (b, data) in &c.before_flush {
        write(*b, data)?;
    }
    g.flush().map_err(|e| e.to_string())?;
    write(c.superblock.0, &c.superblock.1)?;
    g.flush().map_err(|e| e.to_string())?;
    synced(g.inner());
    if let Some(b0) = &c.block0 {
        g.declare_unmount();
        write(0, b0)?;
        g.flush().map_err(|e| e.to_string())?;
    }
    for (b, data) in &c.before_flush {
        img.set(*b, data);
    }
    img.set(c.superblock.0, &c.superblock.1);
    if let Some(b0) = &c.block0 {
        img.set(0, b0);
    }
    println!(
        "xid {}: {} blocks, superblock at {}{}",
        c.xid,
        c.before_flush.len(),
        c.superblock.0,
        if c.block0.is_some() { ", block 0" } else { "" }
    );
    Ok(g)
}

/// One transaction: `ops` changes the catalog, then the commit is written.
fn commit(
    path: &str,
    img: &mut Img,
    opt: &Options,
    ops: impl FnOnce(&mut Tx) -> Result<()>,
) -> Result<()> {
    let c = prepare(img, opt, ops)?;
    let dev = FileDevice::open_rw(path).map_err(|e| e.to_string())?;
    apply(dev, img, &c, |_| {}).map(drop)
}

fn prepare(img: &Img, opt: &Options, ops: impl FnOnce(&mut Tx) -> Result<()>) -> Result<Commit> {
    let mut tx = Tx::open(img)?;
    ops(&mut tx)?;
    tx.finish(img, opt)
}

fn base(tx: &mut Tx) -> Result<()> {
    ops::create(tx, ROOT_DIR, BASE_NAME, false).map(drop)
}

fn image(path: &Path) -> Result<Img> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Img { b, bs: 4096 })
}

fn record_base(path: &Path) -> Result<Log> {
    let mut img = image(path)?;
    let c = prepare(&img, &FULL, base)?;
    let dev = FileDevice::open_rw(path).map_err(|e| e.to_string())?;
    let guard = apply(RecordingDevice::new(dev), &mut img, &c, |dev| {
        dev.mark_synced(BASE_FSYNC);
    })?;
    Ok(guard.inner().log())
}

fn run(path: &str, variant: &str) -> Result<()> {
    let mut img = image(Path::new(path))?;
    match variant {
        "base" => commit(path, &mut img, &FULL, base),
        "noblock0" => commit(
            path,
            &mut img,
            &Options {
                block0: false,
                stamp: true,
            },
            base,
        ),
        "nostamp" => commit(
            path,
            &mut img,
            &Options {
                block0: true,
                stamp: false,
            },
            base,
        ),
        "many" => {
            for i in 0..200 {
                commit(path, &mut img, &FULL, |tx| {
                    ops::create(tx, ROOT_DIR, &format!("many-{i:03}"), false).map(drop)
                })?;
            }
            Ok(())
        }
        "split" | "single" | "empty" | "emptied" => {
            let mut files: Vec<(String, u64)> = Vec::new();
            let mut dir = 0;
            commit(path, &mut img, &FULL, |tx| {
                dir = ops::create(tx, ROOT_DIR, "split", true)?;
                let nodes = tx.catalog.nodes.len();
                let mut i = 0;
                // Until the last leaf has split, and as many again so that the new last
                // leaf holds file inodes only.
                let mut after = None;
                while after.is_none_or(|n| i < n) {
                    let name = format!("f{i:04}");
                    files.push((name.clone(), ops::create(tx, dir, &name, false)?));
                    i += 1;
                    if after.is_none() && tx.catalog.nodes.len() > nodes {
                        after = Some(i * 2);
                    }
                    if i > 5000 {
                        return Err("no split after 5000 files".into());
                    }
                }
                let (leaf, inodes, n) = ops::last_leaf_inodes(tx);
                println!(
                    "split: {i} files; the last leaf, node {leaf}, holds {n} records, {} of them inodes",
                    inodes.len()
                );
                Ok(())
            })?;
            if variant == "split" {
                return Ok(());
            }
            commit(path, &mut img, &FULL, |tx| {
                tx.catalog.drop_empty = variant == "emptied";
                let (leaf, inodes, n) = ops::last_leaf_inodes(tx);
                if inodes.len() != n {
                    return Err(format!("the last leaf holds {n} records, not only inodes"));
                }
                let keep = usize::from(variant == "single");
                for &(ref name, id) in files
                    .iter()
                    .filter(|(_, id)| inodes.contains(id))
                    .skip(keep)
                {
                    ops::remove_file(tx, dir, name, id)?;
                }
                match tx.catalog.nodes.get(&leaf) {
                    Some(n) => println!(
                        "{variant}: the last leaf, node {leaf}, now holds {} records",
                        n.entries.len()
                    ),
                    None => {
                        println!("{variant}: the last leaf, node {leaf}, was taken out of the tree")
                    }
                }
                Ok(())
            })
        }
        _ => Err(format!("unknown variant {variant}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [path, variant] => run(path, variant),
        [path, variant, log] if variant == "base" => save_log(Path::new(path), Path::new(log)),
        _ => {
            eprintln!(
                "usage: accept <image> base|noblock0|nostamp|many|split|single|empty|emptied"
            );
            eprintln!("       accept <image> base <write-log>");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("accept: {e}");
            ExitCode::FAILURE
        }
    }
}

fn save_log(path: &Path, log: &Path) -> Result<()> {
    let out = std::fs::File::create_new(log).map_err(|e| format!("{}: {e}", log.display()))?;
    record_base(path)?
        .save(out)
        .map_err(|e| format!("{}: {e}", log.display()))
}

#[cfg(test)]
mod crash;
