//! `encpatch` lists and patches the file-extent records of the first volume of a raw image
//! whose container starts at byte 0, unlocking it with a passphrase, for the encrypted-extent
//! experiment (issue 50):
//!
//!   encpatch <image> <passphrase> list
//!   encpatch <image> <passphrase> cat <path>
//!   encpatch <image> <passphrase> set-crypto <path> <logical> <crypto_id> [--reencrypt]
//!   encpatch <image> <passphrase> flag <path> <logical> on|off
//!
//! `list` prints every file extent as JSON with the path of the file that owns it (an
//! attribute stream shows as `#<its identifier>`); `cat` prints a file's content as russet
//! reads it. `set-crypto` stores another `crypto_id` in one extent; with
//! `--reencrypt` it also decrypts the extent's blocks with the old tweak and encrypts them with
//! the new one. `flag` sets or clears flag 0x01 in the top byte of `len_and_flags`. A patch
//! decrypts the catalog leaf that holds the record, changes the record, recomputes the
//! checksum over the plaintext and encrypts the leaf again at its own address, in place in
//! the image.

mod xts;

use std::collections::HashMap;
use std::error::Error;
use std::fs::OpenOptions;
use std::os::unix::fs::FileExt;
use std::process::ExitCode;
use std::sync::Arc;

use russet_core::catalog::{key_header, split_key};
use russet_core::checksum::{fletcher64, verify};
use russet_core::crypto::xts::first_unit;
use russet_core::ondisk::catalog::{FILE_EXTENT_LEN_MASK, FileExtentVal, TYPE_FILE_EXTENT};
use russet_core::{Container, FileDevice, FileKind, Volume, unlock};
use serde_json::json;
use zerocopy::FromBytes;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const FLAG_SHIFT: u32 = 56;

struct Opened {
    volume: Volume,
    key: [u8; 32],
    bs: u64,
}

fn open(image: &str, passphrase: &str) -> Result<Opened> {
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(image)?))?);
    let info = container.volumes()?.into_iter().next().ok_or("no volume")?;
    let sb = container.volume_superblock_at(info.index)?;
    let key = unlock(&container, &sb, passphrase.as_bytes(), None)?;
    let raw = *key.bytes();
    let bs = u64::from(container.block_size());
    let volume = Volume::open(container, &info, Some(key), None)?;
    Ok(Opened {
        volume,
        key: raw,
        bs,
    })
}

/// Every file's path by its private identifier (the owner of its data stream's extents).
fn paths(v: &Volume) -> Result<HashMap<u64, String>> {
    let mut out = HashMap::new();
    let mut stack = vec![(v.root(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let mut entries = Vec::new();
        v.read_dir(dir, None, &mut |e, _| {
            entries.push(e.clone());
            true
        })?;
        for e in entries {
            let path = format!("{prefix}/{}", String::from_utf8_lossy(&e.name));
            let inode = v.inode(e.id)?;
            out.insert(inode.private_id, path.clone());
            if e.kind == FileKind::Dir {
                stack.push((e.id, path));
            }
        }
    }
    Ok(out)
}

/// One file-extent record as stored, with the leaf that holds it.
struct Record {
    owner: u64,
    logical: u64,
    val: FileExtentVal,
    leaf: u64,
}

fn records(v: &Volume) -> Result<Vec<Record>> {
    let mut out = Vec::new();
    v.catalog().scan(&key_header(0, 0), |k, val, leaf| {
        if let Some((owner, TYPE_FILE_EXTENT, tail)) = split_key(k) {
            let logical = u64::from_le_bytes(tail.first_chunk::<8>().copied().unwrap_or_default());
            if let Ok((val, _)) = FileExtentVal::read_from_prefix(val) {
                out.push(Record {
                    owner,
                    logical,
                    val,
                    leaf,
                });
            }
        }
        Ok(true)
    })?;
    Ok(out)
}

fn list(o: &Opened) -> Result<()> {
    let names = paths(&o.volume)?;
    let recs = records(&o.volume)?;
    let rows: Vec<_> = recs
        .iter()
        .map(|r| {
            let lf = r.val.len_and_flags.get();
            let path = names
                .get(&r.owner)
                .cloned()
                .unwrap_or_else(|| format!("#{}", r.owner));
            json!({
                "owner": r.owner, "path": path, "logical": r.logical,
                "len": lf & FILE_EXTENT_LEN_MASK, "flags": lf >> FLAG_SHIFT,
                "phys": r.val.phys_block_num.get(), "crypto_id": r.val.crypto_id.get(),
                "leaf": r.leaf,
            })
        })
        .collect();
    println!("{:#}", json!(rows));
    Ok(())
}

/// Writes the content of `path`, as russet reads it, to stdout.
fn cat(o: &Opened, path: &str) -> Result<()> {
    let mut id = o.volume.root();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        id = o
            .volume
            .lookup(id, part.as_bytes())?
            .ok_or_else(|| format!("no {path}"))?
            .id;
    }
    let size = o.volume.inode(id)?.size;
    let mut buf = vec![0u8; size as usize];
    let n = o.volume.read(id, 0, &mut buf)?;
    std::io::Write::write_all(&mut std::io::stdout(), &buf[..n])?;
    Ok(())
}

/// Finds the record of `path` at `logical`.
fn find(o: &Opened, path: &str, logical: u64) -> Result<Record> {
    let names = paths(&o.volume)?;
    let owner = names
        .iter()
        .find(|(_, p)| p.as_str() == path)
        .map(|(id, _)| *id)
        .ok_or_else(|| format!("no file {path}"))?;
    records(&o.volume)?
        .into_iter()
        .find(|r| r.owner == owner && r.logical == logical)
        .ok_or_else(|| format!("no extent of {path} at {logical}").into())
}

/// Rewrites the value of `rec` in its catalog leaf as `new`, in the image file.
fn rewrite(image: &str, o: &Opened, rec: &Record, new: &FileExtentVal) -> Result<()> {
    let f = OpenOptions::new().read(true).write(true).open(image)?;
    let mut block = vec![0u8; o.bs as usize];
    f.read_exact_at(&mut block, rec.leaf * o.bs)?;
    let unit = first_unit(rec.leaf, o.bs as u32);
    let enc = xts::XtsEncrypt::new(&o.key);
    let dec = o.volume_xts();
    dec.decrypt_units(unit, &mut block);
    if !verify(&block) {
        return Err(format!("leaf {} does not decrypt to a valid node", rec.leaf).into());
    }
    let old = zerocopy::IntoBytes::as_bytes(&rec.val).to_vec();
    let at: Vec<usize> = block
        .windows(old.len())
        .enumerate()
        .filter(|(_, w)| *w == old.as_slice())
        .map(|(i, _)| i)
        .collect();
    let [at] = at.as_slice() else {
        return Err(format!(
            "the record's value occurs {} times in leaf {}",
            at.len(),
            rec.leaf
        )
        .into());
    };
    block[*at..*at + old.len()].copy_from_slice(zerocopy::IntoBytes::as_bytes(new));
    let sum = fletcher64(&block[8..]);
    block[..8].copy_from_slice(&sum.to_le_bytes());
    enc.encrypt_units(unit, &mut block);
    f.write_all_at(&block, rec.leaf * o.bs)?;
    Ok(())
}

impl Opened {
    fn volume_xts(&self) -> russet_core::crypto::xts::Xts {
        let (k1, k2) = self.key.split_at(16);
        russet_core::crypto::xts::Xts::new(
            k1.try_into().unwrap_or(&[0; 16]),
            k2.try_into().unwrap_or(&[0; 16]),
        )
    }
}

/// Decrypts the extent's blocks with the tweak of `from` and encrypts them with `to`.
fn reencrypt(image: &str, o: &Opened, rec: &Record, from: u64, to: u64) -> Result<()> {
    let f = OpenOptions::new().read(true).write(true).open(image)?;
    let len = rec.val.len_and_flags.get() & FILE_EXTENT_LEN_MASK;
    let blocks = len.div_ceil(o.bs);
    let (dec, enc) = (o.volume_xts(), xts::XtsEncrypt::new(&o.key));
    let mut buf = vec![0u8; o.bs as usize];
    for i in 0..blocks {
        let at = (rec.val.phys_block_num.get() + i) * o.bs;
        f.read_exact_at(&mut buf, at)?;
        dec.decrypt_units(first_unit(from + i, o.bs as u32), &mut buf);
        enc.encrypt_units(first_unit(to + i, o.bs as u32), &mut buf);
        f.write_all_at(&buf, at)?;
    }
    Ok(())
}

fn run(args: &[String]) -> Result<()> {
    let [image, pass, rest @ ..] = args else {
        return Err("usage: encpatch <image> <passphrase> list | set-crypto ... | flag ...".into());
    };
    let o = open(image, pass)?;
    match rest
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["list"] => list(&o),
        ["cat", path] => cat(&o, path),
        ["set-crypto", path, logical, id, more @ ..] => {
            let rec = find(&o, path, logical.parse()?)?;
            let to: u64 = id.parse()?;
            let mut new = rec.val;
            new.crypto_id = to.into();
            if more == ["--reencrypt"] {
                reencrypt(image, &o, &rec, rec.val.crypto_id.get(), to)?;
            }
            rewrite(image, &o, &rec, &new)
        }
        ["flag", path, logical, state @ ("on" | "off")] => {
            let rec = find(&o, path, logical.parse()?)?;
            let mut new = rec.val;
            let lf = rec.val.len_and_flags.get();
            let bit = 1u64 << FLAG_SHIFT;
            new.len_and_flags = (if *state == "on" { lf | bit } else { lf & !bit }).into();
            rewrite(image, &o, &rec, &new)
        }
        _ => Err("unknown command".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("encpatch: {e}");
            ExitCode::FAILURE
        }
    }
}
