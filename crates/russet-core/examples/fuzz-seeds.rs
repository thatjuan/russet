//! Writes the fuzz seeds that are cut from images into `fuzz/seeds/<target>/`, from the
//! tiny images in `fuzz/seeds/images/` (`fixtures/make.sh tiny`) and a few fixtures:
//!
//!   cargo run -p russet-core --example fuzz-seeds
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use russet_core::catalog::split_key;
use russet_core::crypto::keybag::Keybag;
use russet_core::fuzz::{self, BLOCK};
use russet_core::names::NameRule;
use russet_core::ondisk::ObjHeader;
use russet_core::ondisk::keybag::{TAG_VOLUME_UNLOCK_RECORDS, TYPE_CONTAINER_KEYBAG};
use russet_core::ondisk::object::{TYPE_BTREE, TYPE_BTREE_NODE};
use russet_core::{Container, InodeId, MemDevice, Volume, checksum};
use zerocopy::FromBytes;

const PASSPHRASE: &[u8] = b"tiny-passphrase";
/// Seeds of one kind taken from one image, at most.
const PER_IMAGE: usize = 24;
/// The largest `decmpfs` seed kept; the fixture's biggest forks would add megabytes.
const MAX_DECMPFS: usize = 128 << 10;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let seeds = root.join("fuzz/seeds");
    let tiny = |name: &str| std::fs::read(seeds.join(format!("images/{name}.img"))).unwrap();
    let (ci, cs, enc) = (tiny("tiny-ci"), tiny("tiny-cs"), tiny("tiny-enc"));

    let mut plain_enc = enc.clone();
    fuzz::plaintext_metadata(&mut plain_enc, PASSPHRASE).unwrap();
    let mut rewrapped = enc.clone();
    fuzz::rewrap_for_fuzzing(&mut rewrapped, PASSPHRASE).unwrap();
    write(&seeds, "catalog_walk", "tiny-enc-plaintext", &plain_enc);
    let mut unlock = rewrapped.clone();
    unlock.extend_from_slice(PASSPHRASE);
    write(&seeds, "unlock", "tiny-enc-rewrapped", &unlock);

    let compressed = gunzip(&root.join("fixtures/out/compressed.img.gz"));
    let images = [
        ("tiny-ci", &ci),
        ("tiny-cs", &cs),
        ("tiny-enc-plaintext", &plain_enc),
        ("compressed", &compressed),
    ];
    for (name, image) in images {
        btree_nodes(&seeds, name, image);
        // The plaintext copy opens only in a fuzzing build; its records match tiny-ci's.
        if name != "tiny-enc-plaintext" {
            records(&seeds, name, image);
        }
    }
    keybags(&seeds, &enc, &rewrapped);

    let gpt = gunzip(&root.join("fixtures/out/gpt.img.gz"));
    write(&seeds, "gpt", "gpt-34-sectors", &gpt[..34 * 512]);
}

/// Every B-tree node block with a valid checksum.
fn btree_nodes(seeds: &Path, name: &str, image: &[u8]) {
    let mut seen = HashSet::new();
    for (i, block) in image.as_chunks::<BLOCK>().0.iter().enumerate() {
        let Ok((header, _)) = ObjHeader::read_from_prefix(block) else {
            continue;
        };
        let kind = header.kind();
        if checksum::verify(block)
            && (kind == TYPE_BTREE || kind == TYPE_BTREE_NODE)
            && seen.len() < PER_IMAGE
            && seen.insert(block.to_vec())
        {
            write(seeds, "btree_node", &format!("{name}-{i}"), block);
        }
    }
}

/// Catalog records in `catalog_record`'s layout, a few of each type, and every
/// compressed file's attribute and fork for `decmpfs`.
fn records(seeds: &Path, name: &str, image: &[u8]) {
    let container = Arc::new(Container::open(Arc::new(MemDevice::new(image.to_vec()))).unwrap());
    let info = container.volumes().unwrap().remove(0);
    let volume = Volume::open(container, &info, None, None).unwrap();
    let rule = match volume.name_rule() {
        NameRule::Exact => 0x00,
        NameRule::NormalizationInsensitive => 0x10,
        NameRule::CaseInsensitive => 0x20,
    };
    let mut counts = [0usize; 16];
    let mut compressed = Vec::new();
    volume
        .catalog()
        .scan(&[], |key, val, _| {
            let Some((oid, kind, tail)) = split_key(key) else {
                return Ok(true);
            };
            let decoder = match kind {
                3 => 0,
                9 => 1,
                4 => 2,
                8 => 3,
                _ => 5,
            };
            if kind == 4 && tail.get(2..) == Some(&b"com.apple.decmpfs\0"[..]) {
                compressed.push(oid);
            }
            if counts[decoder] < PER_IMAGE {
                counts[decoder] += 1;
                let mut seed = vec![decoder as u8 | rule];
                seed.extend_from_slice(&(key.len() as u16).to_le_bytes());
                seed.extend_from_slice(key);
                seed.extend_from_slice(val);
                let n = counts[decoder];
                write(
                    seeds,
                    "catalog_record",
                    &format!("{name}-{decoder}-{n}"),
                    &seed,
                );
            }
            Ok(true)
        })
        .unwrap();
    for oid in compressed.into_iter().take(PER_IMAGE) {
        let seed = fuzz::decmpfs_seed(&volume, InodeId(oid)).unwrap();
        if let Some(seed) = seed.filter(|s| s.len() <= MAX_DECMPFS) {
            write(seeds, "decmpfs", &format!("{name}-{oid}"), &seed);
        }
    }
}

/// The container keybag and the volume keybag of the encrypted image, each as stored
/// with the UUID that decrypts it, and the volume keybag in plaintext from the
/// rewrapped copy.
fn keybags(seeds: &Path, enc: &[u8], rewrapped: &[u8]) {
    let container = Container::open(Arc::new(MemDevice::new(enc.to_vec()))).unwrap();
    let locker = container.keylocker();
    let bag = Keybag::read(
        container.blocks(),
        locker,
        &container.uuid(),
        TYPE_CONTAINER_KEYBAG,
    )
    .unwrap();
    let blocks = |image: &[u8], start: u64, count: u64| {
        let start = start as usize * BLOCK;
        image[start..start + count as usize * BLOCK].to_vec()
    };
    let mut seed = blocks(enc, locker.start.get(), locker.block_count.get());
    seed.extend_from_slice(&container.uuid());
    write(seeds, "keybag", "container", &seed);
    for (_, sb) in container.volume_superblocks().unwrap() {
        let Some(entry) = bag.get(&sb.uuid, TAG_VOLUME_UNLOCK_RECORDS) else {
            continue;
        };
        let (at, _) = russet_core::ondisk::Prange::read_from_prefix(entry).unwrap();
        let (start, count) = (at.start.get(), at.block_count.get());
        for (label, image) in [("volume", enc), ("volume-plaintext", rewrapped)] {
            let mut seed = blocks(image, start, count);
            seed.extend_from_slice(&sb.uuid);
            write(seeds, "keybag", label, &seed);
        }
    }
}

fn gunzip(path: &PathBuf) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn write(seeds: &Path, target: &str, name: &str, bytes: &[u8]) {
    let dir = seeds.join(target);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), bytes).unwrap();
}
