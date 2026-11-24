#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| russet_core::fuzz::unlock(data));
russet_fuzz::checksum_mutator!();
