//! Decodes the 64 KiB compressible chunk of each codec: `cargo bench -p russet-codecs`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use russet_codecs::{Codec, decode};

fn bench(c: &mut Criterion) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/codecs");
    let mut group = c.benchmark_group("decode-64KiB");
    group.throughput(Throughput::Bytes(0x10000));
    for (name, codec) in [
        ("zlib", Codec::Zlib),
        ("lzvn", Codec::Lzvn),
        ("lzfse", Codec::Lzfse),
        ("lzbitmap", Codec::Lzbitmap),
    ] {
        let src = std::fs::read(dir.join(format!("{name}-1.bin"))).unwrap();
        let mut dst = vec![0; 0x10000];
        group.bench_function(name, |b| {
            b.iter(|| decode(codec, &src, &mut dst).unwrap());
        });
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
