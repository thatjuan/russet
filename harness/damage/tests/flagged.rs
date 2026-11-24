//! Every fault, applied to `plain-cs`, is flagged by the checker with the invariant it
//! was built for.

use std::io::Read;
use std::sync::Arc;

use russet_core::check;
use russet_core::{Container, MemDevice};
use russet_damage::{Fault, damage};

fn plain_cs() -> Vec<u8> {
    let gz = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/out/plain-cs.img.gz"
    );
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(gz).unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

#[test]
fn every_fault_is_flagged_with_its_invariant() {
    let image = plain_cs();
    let clean = check::full(
        &Container::open(Arc::new(MemDevice::new(image.clone()))).unwrap(),
        &[],
    );
    assert!(clean.is_clean(), "{:?}", clean.findings);
    let mut missed = Vec::new();
    for fault in Fault::ALL {
        let damaged = damage(&image, fault).unwrap_or_else(|e| panic!("{}: {e}", fault.name()));
        let container = Container::open(Arc::new(MemDevice::new(damaged))).unwrap();
        let report = check::full(&container, &[]);
        eprintln!("== {} ({})", fault.name(), fault.invariant().name());
        for finding in &report.findings {
            eprintln!("   {finding}");
        }
        if !report.flags(fault.invariant()) {
            missed.push(fault.name());
        }
    }
    assert!(
        missed.is_empty(),
        "not flagged with their invariant: {missed:?}"
    );
}
