//! Shared by the fuzz targets: the mutator of the targets whose input is whole blocks.

pub use libfuzzer_sys;
pub use russet_core;

/// Defines the custom mutator: libFuzzer's own mutation, then, for half of the
/// mutations, `russet_core::fuzz::repair_checksums`. The other half keeps its broken
/// checksums, so the rejection path is fuzzed too.
#[macro_export]
macro_rules! checksum_mutator {
    () => {
        $crate::libfuzzer_sys::fuzz_mutator!(|data: &mut [u8],
                                              size: usize,
                                              max_size: usize,
                                              seed: u32| {
            let size = $crate::libfuzzer_sys::fuzzer_mutate(data, size, max_size);
            if seed & 1 == 0 {
                $crate::russet_core::fuzz::repair_checksums(&mut data[..size]);
            }
            size
        });
    };
}
