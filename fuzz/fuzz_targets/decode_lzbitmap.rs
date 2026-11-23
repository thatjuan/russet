#![no_main]

use libfuzzer_sys::fuzz_target;
use russet_codecs::{Codec, decode};

fuzz_target!(|data: &[u8]| {
    let mut dst = vec![0; 0x10000];
    if let Ok(n) = decode(Codec::Lzbitmap, data, &mut dst) {
        assert!(n <= dst.len());
    }
});
