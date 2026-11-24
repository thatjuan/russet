#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| russet_core::fuzz::catalog_record(data));
