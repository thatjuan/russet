//! Decodes the vectors in `fixtures/codecs/` (see `extract.py` there) and checks the
//! error contract on them.
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::fs;
use std::path::{Path, PathBuf};

use russet_codecs::{Codec, DecodeError, decode};
use sha2::{Digest, Sha256};

struct Vector {
    name: String,
    codec: Codec,
    kind: String,
    data: Vec<u8>,
    len: usize,
    sha256: String,
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/codecs")
}

/// Reads `index.txt` in `dir`: one `name length sha256 [kind origin]` line per vector.
fn load(dir: &Path, codec: impl Fn(&str) -> Codec) -> Vec<Vector> {
    let index = fs::read_to_string(dir.join("index.txt")).unwrap();
    index
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            Vector {
                name: fields[0].to_owned(),
                codec: codec(fields[0]),
                kind: fields.get(3).unwrap_or(&"reference").to_string(),
                data: fs::read(dir.join(fields[0])).unwrap(),
                len: fields[1].parse().unwrap(),
                sha256: fields[2].to_owned(),
            }
        })
        .collect()
}

/// The vectors macOS wrote, plus libzbitmap's own test files.
fn vectors() -> Vec<Vector> {
    let mut all = load(&fixtures(), |name| match name.split('-').next().unwrap() {
        "zlib" => Codec::Zlib,
        "lzvn" => Codec::Lzvn,
        "lzfse" => Codec::Lzfse,
        "lzbitmap" => Codec::Lzbitmap,
        other => panic!("unknown codec {other}"),
    });
    all.extend(load(&fixtures().join("libzbitmap"), |_| Codec::Lzbitmap));
    assert_eq!(all.len(), 16 + 17);
    all
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn every_vector_decodes_to_its_hash() {
    for v in vectors() {
        let mut dst = vec![0; v.len + 100];
        let n = decode(v.codec, &v.data, &mut dst).unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert_eq!(n, v.len, "{}", v.name);
        assert_eq!(hex(&Sha256::digest(&dst[..n])), v.sha256, "{}", v.name);
    }
}

#[test]
fn exact_output_buffer_is_enough() {
    for v in vectors() {
        let mut dst = vec![0; v.len];
        assert_eq!(decode(v.codec, &v.data, &mut dst), Ok(v.len), "{}", v.name);
    }
}

#[test]
fn one_byte_short_is_output_too_small() {
    for v in vectors().into_iter().filter(|v| v.len > 0) {
        let mut dst = vec![0; v.len - 1];
        let got = decode(v.codec, &v.data, &mut dst);
        assert_eq!(got, Err(DecodeError::OutputTooSmall), "{}", v.name);
    }
}

#[test]
fn every_prefix_is_truncated_or_corrupt() {
    // The short compressed vectors: a final chunk and an inline payload per codec.
    for v in vectors()
        .into_iter()
        .filter(|v| v.kind == "final" || v.kind == "inline")
    {
        let mut dst = vec![0; v.len];
        for cut in 0..v.data.len() {
            let got = decode(v.codec, &v.data[..cut], &mut dst);
            assert!(
                matches!(got, Err(DecodeError::Truncated | DecodeError::Corrupt)),
                "{} cut at {cut}: {got:?}",
                v.name
            );
        }
    }
}

#[test]
fn a_failed_decode_does_not_disturb_the_next() {
    // LZFSE keeps a decoder per thread; the others are stateless.
    for v in vectors() {
        let mut dst = vec![0; v.len];
        let _ = decode(v.codec, &v.data[..v.data.len() / 2], &mut dst);
        assert_eq!(decode(v.codec, &v.data, &mut dst), Ok(v.len), "{}", v.name);
    }
}
