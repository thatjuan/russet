//! Fixture images and manifests, shared by the integration tests of russet-core and
//! russet (which includes this file by path).
#![allow(dead_code, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The raw image of fixture `name`, decompressed once from `fixtures/out/<name>.img.gz`
/// into `<target>/fixtures/`.
pub fn fixture(name: &str) -> PathBuf {
    let gz = workspace().join(format!("fixtures/out/{name}.img.gz"));
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).parent().unwrap();
    let dir = target.join("fixtures");
    let img = dir.join(format!("{name}.img"));
    let fresh = |img: &Path| {
        let (img, gz) = (img.metadata().ok()?, gz.metadata().ok()?);
        Some(img.modified().ok()? >= gz.modified().ok()?)
    };
    // Tests run on threads of one process; decompress each image once.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap();
    if fresh(&img) != Some(true) {
        std::fs::create_dir_all(&dir).unwrap();
        // Write to a per-process file and rename, so concurrent test runs do not race.
        let tmp = dir.join(format!("{name}.img.{}", std::process::id()));
        let mut input = flate2::read::GzDecoder::new(std::fs::File::open(&gz).unwrap());
        std::io::copy(&mut input, &mut std::fs::File::create(&tmp).unwrap()).unwrap();
        std::fs::rename(&tmp, &img).unwrap();
    }
    img
}

pub fn manifest(name: &str) -> serde_json::Value {
    let path = workspace().join(format!("fixtures/out/{name}.manifest.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// The first volume of `container`.
pub fn first_volume(container: &russet_core::Container) -> russet_core::VolumeInfo {
    container.volumes().unwrap().remove(0)
}

/// Forging fixtures in memory: every fixture has 4096-byte blocks.
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
pub mod forge {
    use russet_core::checksum::fletcher64;

    pub const BLOCK: usize = 4096;

    /// The bytes of `block`.
    pub fn block(image: &mut [u8], block: u64) -> &mut [u8] {
        &mut image[block as usize * BLOCK..][..BLOCK]
    }

    /// Recomputes the Fletcher-64 checksum of the one-block object at `block`.
    pub fn restamp(image: &mut [u8], at: u64) {
        let object = block(image, at);
        let sum = fletcher64(&object[8..]);
        object[..8].copy_from_slice(&sum.to_le_bytes());
    }

    /// Replaces the little-endian `u64` at `offset` of `at` with `f` of it and restamps.
    pub fn patch_u64(image: &mut [u8], at: u64, offset: usize, f: impl Fn(u64) -> u64) {
        let field = &mut block(image, at)[offset..offset + 8];
        let value = f(u64::from_le_bytes(field.try_into().unwrap()));
        field.copy_from_slice(&value.to_le_bytes());
        restamp(image, at);
    }

    /// `patch_u64` for a `u32` field.
    pub fn patch_u32(image: &mut [u8], at: u64, offset: usize, f: impl Fn(u32) -> u32) {
        let field = &mut block(image, at)[offset..offset + 4];
        let value = f(u32::from_le_bytes(field.try_into().unwrap()));
        field.copy_from_slice(&value.to_le_bytes());
        restamp(image, at);
    }

    /// A key of the snapshot metadata tree: identifier, type, and a name's length
    /// (NUL included) and bytes for a name record.
    pub fn snap_key(oid: u64, kind: u8, name: Option<&str>) -> Vec<u8> {
        let mut key = ((u64::from(kind) << 60) | (oid & 0x0fff_ffff_ffff_ffff))
            .to_le_bytes()
            .to_vec();
        if let Some(name) = name {
            key.extend((name.len() as u16 + 1).to_le_bytes());
            key.extend(name.as_bytes());
            key.push(0);
        }
        key
    }

    /// A snapshot metadata value (`j_snap_metadata_val_t`) naming the volume superblock
    /// at `sblock`.
    pub fn snap_meta(sblock: u64, created: u64, flags: u32, name: &str) -> Vec<u8> {
        let mut val = Vec::new();
        for field in [0, sblock, created, created, 0] {
            val.extend(field.to_le_bytes());
        }
        val.extend(0u32.to_le_bytes());
        val.extend(flags.to_le_bytes());
        val.extend((name.len() as u16 + 1).to_le_bytes());
        val.extend(name.as_bytes());
        val.push(0);
        val
    }

    /// A one-node tree (root and leaf) of variable-size entries, sorted as given, with the
    /// object header fields of `like`, the node it replaces. Keys follow the table of
    /// contents; values grow down from the info footer.
    pub fn var_leaf(like: &[u8], entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        const HEADER: usize = 56;
        const INFO: usize = 40;
        let mut node = vec![0u8; BLOCK];
        node[8..32].copy_from_slice(&like[8..32]);
        let toc_len = 8 * entries.len();
        let key_start = HEADER + toc_len;
        let value_end = BLOCK - INFO;
        let (mut k_off, mut v_off) = (0usize, 0usize);
        for (i, (k, v)) in entries.iter().enumerate() {
            v_off += v.len();
            let toc = [k_off, k.len(), v_off, v.len()].map(|n| n as u16);
            for (j, n) in toc.iter().enumerate() {
                node[HEADER + 8 * i + 2 * j..][..2].copy_from_slice(&n.to_le_bytes());
            }
            node[key_start + k_off..][..k.len()].copy_from_slice(k);
            node[value_end - v_off..][..v.len()].copy_from_slice(v);
            k_off += k.len();
        }
        let free = value_end - key_start - k_off - v_off;
        let header = [3u16, 0]; // root and leaf, level 0
        node[32..34].copy_from_slice(&header[0].to_le_bytes());
        node[36..40].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        for (at, n) in [
            (40, 0),
            (42, toc_len),
            (44, k_off),
            (46, free),
            (48, 0xffff),
            (50, 0),
        ]
        .into_iter()
        .chain([(52, 0xffff), (54, 0)])
        {
            node[at..at + 2].copy_from_slice(&(n as u16).to_le_bytes());
        }
        let longest_key = entries.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
        let longest_val = entries.iter().map(|(_, v)| v.len()).max().unwrap_or(0);
        let info = &mut node[value_end..];
        for (at, n) in [(0, 0u32), (4, BLOCK as u32), (8, 0), (12, 0)]
            .into_iter()
            .chain([(16, longest_key as u32), (20, longest_val as u32)])
        {
            info[at..at + 4].copy_from_slice(&n.to_le_bytes());
        }
        info[24..32].copy_from_slice(&(entries.len() as u64).to_le_bytes());
        info[32..40].copy_from_slice(&1u64.to_le_bytes());
        let sum = fletcher64(&node[8..]);
        node[..8].copy_from_slice(&sum.to_le_bytes());
        node
    }
}
