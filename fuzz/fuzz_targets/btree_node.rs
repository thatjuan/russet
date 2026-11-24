#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| russet_core::fuzz::btree_node(data));
russet_fuzz::checksum_mutator!();
