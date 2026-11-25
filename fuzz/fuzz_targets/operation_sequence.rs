#![no_main]

use std::sync::OnceLock;

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use russet_model::Op;
use russet_opfuzz::{Fixture, Suite};

#[derive(Arbitrary, Debug)]
struct Input {
    seed: u64,
    fixture: u8,
    length: u8,
    damage: u8,
    edits: Vec<Edit>,
}

#[derive(Arbitrary, Debug)]
enum Edit {
    Drop(u8),
    Sync(u8),
    Remount(u8),
    Range(u8, u16, u16),
}

fuzz_target!(|input: Input| {
    static SUITE: OnceLock<Suite> = OnceLock::new();
    let suite = SUITE.get_or_init(Suite::default);
    let fixture = Fixture::ALL[usize::from(input.fixture) % Fixture::ALL.len()];
    let damaged = input.damage.is_multiple_of(8);
    let mut case = suite
        .generate(
            input.seed,
            fixture,
            usize::from(input.length) % 72 + 1,
            damaged,
            false,
        )
        .expect("load the operation fixtures");
    for edit in input.edits.into_iter().take(64) {
        if case.ops.is_empty() {
            break;
        }
        let index = |n: u8| usize::from(n) % case.ops.len();
        match edit {
            Edit::Drop(at) => {
                case.ops.remove(index(at));
            }
            Edit::Sync(at) => case.ops.insert(index(at), Op::Commit),
            Edit::Remount(at) => case.ops.insert(index(at), Op::Remount),
            Edit::Range(at, start, size) => {
                let i = index(at);
                if let Op::Write { offset, len, .. } = &mut case.ops[i] {
                    *offset = u64::from(start);
                    *len = u64::from(size);
                }
            }
        }
    }
    if let Err(err) = suite.run(&case) {
        panic!("{err}\n{case:?}");
    }
});
