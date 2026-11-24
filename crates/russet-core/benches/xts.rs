//! Throughput of `Xts::decrypt_units` on 1 MiB buffers. DESIGN.md asks for 2 GB/s on
//! one core of spider.

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use russet_core::crypto::Xts;
use std::hint::black_box;

const LEN: usize = 1 << 20;

fn decrypt_units(c: &mut Criterion) {
    let xts = Xts::new(&[0x27; 16], &[0x31; 16]);
    let mut buf = vec![0x5a_u8; LEN];
    let mut group = c.benchmark_group("xts");
    group.throughput(Throughput::Bytes(LEN as u64));
    group.bench_function("decrypt_units 1 MiB", |b| {
        b.iter(|| xts.decrypt_units(black_box(1234), black_box(&mut buf)))
    });
    group.finish();
}

criterion_group!(benches, decrypt_units);
criterion_main!(benches);
