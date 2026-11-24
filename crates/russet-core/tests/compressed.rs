//! Compressed files of the `compressed` fixture, read through `Volume::read`.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic
)]

mod common;

use std::sync::Arc;

use common::{fixture, manifest};
use russet_core::checksum::fletcher64;
use russet_core::{
    BlockDevice, Container, Error, FileDevice, InodeId, MemDevice, Unsupported, Volume,
};
use sha2::{Digest, Sha256};

const CHUNK: usize = 64 << 10;

fn open(dev: Arc<dyn BlockDevice>) -> Volume {
    let container = Arc::new(Container::open(dev).unwrap());
    let volume = common::first_volume(&container);
    Volume::open(container, &volume, None, None).unwrap()
}

fn resolve(v: &Volume, path: &str) -> InodeId {
    let mut id = v.root();
    for part in path.split('/') {
        id = v.lookup(id, part.as_bytes()).unwrap().unwrap().id;
    }
    id
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Reads the whole file in steps of `step` bytes.
fn read_in_steps(v: &Volume, id: InodeId, size: usize, step: usize) -> Vec<u8> {
    let mut out = vec![0; size];
    for (i, part) in out.chunks_mut(step).enumerate() {
        assert_eq!(v.read(id, (i * step) as u64, part).unwrap(), part.len());
    }
    out
}

#[test]
fn every_codec_reads_the_same_in_any_steps() {
    let v = open(Arc::new(FileDevice::open(fixture("compressed")).unwrap()));
    let m = manifest("compressed");
    let mut rng = 0x9e37_79b9_7f4a_7c15u64; // xorshift
    let mut next = |below: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng % below as u64) as usize
    };
    for dir in ["aa-zlib", "aa-lzvn", "aa-lzfse", "aa-lzbitmap", "aa-copy"] {
        let path = format!("{dir}/text-5m");
        let want = m["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["path"] == path.as_str())
            .unwrap();
        let id = resolve(&v, &path);
        let inode = v.inode(id).unwrap();
        assert_eq!(Some(inode.size), want["size"].as_u64());
        assert_eq!(
            inode.compression.map(u64::from),
            want["decmpfs_type"].as_u64()
        );
        let size = inode.size as usize;

        // One call, with room to spare past the end.
        let mut whole = vec![0; size + 100];
        assert_eq!(v.read(id, 0, &mut whole).unwrap(), size, "{path}");
        whole.truncate(size);
        assert_eq!(sha256(&whole), want["sha256"].as_str().unwrap(), "{path}");
        assert_eq!(
            v.read(id, size as u64 + 1, &mut [0; 16]).unwrap(),
            0,
            "{path}"
        );

        assert_eq!(
            read_in_steps(&v, id, size, 1 << 20),
            whole,
            "{path} by 1 MiB"
        );
        assert_eq!(read_in_steps(&v, id, size, 4096), whole, "{path} by 4 KiB");
        // From the middle of one chunk to the middle of the next.
        let mut buf = vec![0; CHUNK];
        let start = 3 * CHUNK + CHUNK / 2;
        assert_eq!(v.read(id, start as u64, &mut buf).unwrap(), CHUNK);
        assert_eq!(buf, &whole[start..start + CHUNK], "{path} across chunks");
        for _ in 0..100 {
            let offset = next(size + 10);
            let mut buf = vec![0; next(3 * CHUNK)];
            let n = v.read(id, offset as u64, &mut buf).unwrap();
            let end = (offset + buf.len()).min(size).max(offset);
            assert_eq!(n, end - offset, "{path} at {offset}");
            assert_eq!(
                &buf[..n],
                &whole[offset.min(size)..end],
                "{path} at {offset}"
            );
        }
    }
}

#[test]
fn compressed_files_hide_their_decmpfs_attributes() {
    let v = open(Arc::new(FileDevice::open(fixture("compressed")).unwrap()));
    // Resource-fork and inline payloads.
    for path in ["aa-lzfse/text-5m", "aa-lzfse/text-3k"] {
        let id = resolve(&v, path);
        let inode = v.inode(id).unwrap();
        // The payload rounded up to blocks: one block inline, far less than 5 MB in the fork.
        assert!(
            inode.allocated > 0 && inode.allocated.is_multiple_of(4096),
            "{path}"
        );
        assert!(inode.allocated <= inode.size.max(4096), "{path}");
        assert_eq!(
            v.xattr_names(id).unwrap(),
            [b"com.apple.provenance".to_vec()]
        );
        for name in [&b"com.apple.decmpfs"[..], b"com.apple.ResourceFork"] {
            assert_eq!(v.xattr(id, name).unwrap(), None, "{path}");
            assert!(matches!(
                v.xattr_read(id, name, 0, &mut [0; 16]),
                Err(Error::NotFound)
            ));
        }
    }
}

/// Changes the type of `ditto/sub/text-64k`, the only file of type 8 and 65,536 bytes,
/// to 99 in every catalog node that holds its header, and repairs their checksums.
#[test]
fn an_unknown_type_lists_but_does_not_read() {
    let mut image = std::fs::read(fixture("compressed")).unwrap();
    let mut header = b"fpmc".to_vec();
    header.extend(8u32.to_le_bytes());
    header.extend(65_536u64.to_le_bytes());
    let found: Vec<usize> = image
        .windows(header.len())
        .enumerate()
        .filter_map(|(i, w)| (w == header).then_some(i))
        .collect();
    assert!(!found.is_empty());
    for at in found {
        image[at + 4..at + 8].copy_from_slice(&99u32.to_le_bytes());
        let block = &mut image[at / 4096 * 4096..][..4096];
        let sum = fletcher64(&block[8..]);
        block[..8].copy_from_slice(&sum.to_le_bytes());
    }
    let v = open(Arc::new(MemDevice::new(image)));
    let dir = resolve(&v, "ditto/sub");
    let mut names = Vec::new();
    v.read_dir(dir, None, &mut |e, _| {
        names.push(e.name.clone());
        true
    })
    .unwrap();
    assert_eq!(names, [b"text-64k".to_vec()]);
    let id = resolve(&v, "ditto/sub/text-64k");
    let inode = v.inode(id).unwrap();
    assert_eq!((inode.size, inode.compression), (65_536, Some(99)));
    let err = v.read(id, 0, &mut [0; 16]).unwrap_err();
    assert!(
        matches!(err, Error::Unsupported(Unsupported::CompressionType(99))),
        "{err}"
    );
    assert!(err.to_string().contains("99"));
}
