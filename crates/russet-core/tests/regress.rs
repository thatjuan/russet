//! Replays each input under `tests/regress/<target>/`, one that made a fuzz target
//! panic, hang or run out of memory, through that target. Each must now return.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;
use std::time::{Duration, Instant};

use russet_core::fuzz::TARGETS;

/// Far above what any input should take, well below libFuzzer's 10-second timeout.
const SLOW: Duration = Duration::from_secs(5);

#[test]
fn every_fixed_input_returns() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/regress");
    for dir in std::fs::read_dir(&root).unwrap() {
        let dir = dir.unwrap().path();
        if !dir.is_dir() {
            continue;
        }
        let name = dir.file_name().unwrap().to_str().unwrap();
        let (_, target) = TARGETS
            .iter()
            .find(|(t, _)| *t == name)
            .unwrap_or_else(|| panic!("no fuzz target {name}"));
        for input in std::fs::read_dir(&dir).unwrap() {
            let input = input.unwrap().path();
            let bytes = std::fs::read(&input).unwrap();
            let start = Instant::now();
            target(&bytes);
            let took = start.elapsed();
            assert!(took < SLOW, "{} took {took:?}", input.display());
        }
    }
}
