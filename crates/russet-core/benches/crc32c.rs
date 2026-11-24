//! Throughput of CRC-32C, which name hashes use, on 1 MiB. The SSE4.2 path the `crc32c`
//! crate picks at run time is about ten times its table fallback, so this shows which
//! one a build gets.

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;

const LEN: usize = 1 << 20;

fn crc32c(c: &mut Criterion) {
    let buf = vec![0x5a_u8; LEN];
    let mut group = c.benchmark_group("crc32c");
    group.throughput(Throughput::Bytes(LEN as u64));
    group.bench_function("1 MiB", |b| b.iter(|| crc32c::crc32c(black_box(&buf))));
    group.finish();
}

criterion_group!(benches, crc32c);
criterion_main!(benches);
