#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| russet_core::fuzz::container_open(data));
russet_fuzz::checksum_mutator!();
