//! XTS-AES-128 decryption in 512-byte units, the transform APFS applies to keybags,
//! encrypted metadata and file data.

use aes::Aes128;
use aes::cipher::array::Array;
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

/// The XTS data unit, 512 bytes whatever the container's block size.
pub const UNIT: usize = 512;
const BLOCKS_PER_UNIT: usize = UNIT / 16;
/// Units decrypted per call into the cipher: 4 KiB, one block of most containers.
const BATCH: usize = 8;

/// An XTS-AES-128 key pair. Identical halves are accepted, since keybags use the UUID
/// as both keys. The expanded keys are zeroed on drop.
pub struct Xts {
    data: Aes128,
    tweak: Aes128,
}

impl Xts {
    pub fn new(key1: &[u8; 16], key2: &[u8; 16]) -> Xts {
        Xts {
            data: Aes128::new(&Array::from(*key1)),
            tweak: Aes128::new(&Array::from(*key2)),
        }
    }

    /// Decrypts `data` in place, unit `i` of it having unit number `first_unit + i`.
    /// `data` should be a whole number of units; a trailing partial unit is left as is.
    pub fn decrypt_units(&self, first_unit: u64, data: &mut [u8]) {
        let (units, _) = data.as_chunks_mut::<UNIT>();
        let mut unit_no = first_unit;
        for batch in units.chunks_mut(BATCH) {
            self.decrypt_batch(unit_no, batch);
            unit_no = unit_no.wrapping_add(batch.len() as u64);
        }
    }

    /// Up to `BATCH` consecutive units. Each tweak is the unit number, little-endian in
    /// the low half of the block, encrypted with key 2; all the tweaks, then all the
    /// cipher blocks, go through the cipher in one call each, because every call costs a
    /// fixed set-up (the VAES backend broadcasts the round keys) and keeps the pipeline
    /// full only for long runs.
    fn decrypt_batch(&self, first_unit: u64, units: &mut [[u8; UNIT]]) {
        let mut starts = [Array::default(); BATCH];
        let starts = starts.get_mut(..units.len()).unwrap_or_default();
        for (no, start) in (first_unit..).zip(starts.iter_mut()) {
            *start = Array::from(u128::from(no).to_le_bytes());
        }
        self.tweak.encrypt_blocks(starts);
        let mut tweaks = [0u128; BATCH * BLOCKS_PER_UNIT];
        for (start, slots) in starts
            .iter()
            .zip(tweaks.as_chunks_mut::<BLOCKS_PER_UNIT>().0)
        {
            let mut t = u128::from_le_bytes(start.0);
            for slot in slots {
                *slot = t;
                t = times_x(t);
            }
        }
        let (blocks, _) = units.as_flattened_mut().as_chunks_mut::<16>();
        xor_tweaks(blocks, &tweaks);
        self.data
            .decrypt_blocks(Array::cast_slice_from_core_mut(blocks));
        xor_tweaks(blocks, &tweaks);
    }
}

/// The unit number of the first 512-byte unit of block `block`.
pub fn first_unit(block: u64, block_size: u32) -> u64 {
    let units_per_block = block_size.checked_div(UNIT as u32).unwrap_or(0);
    block.wrapping_mul(u64::from(units_per_block))
}

/// Multiplies a tweak by x in GF(2^128), reduced by x^128 + x^7 + x^2 + x + 1, with
/// the little-endian bit order of IEEE 1619.
fn times_x(t: u128) -> u128 {
    let carry = t.wrapping_shr(127);
    t.wrapping_shl(1) ^ if carry != 0 { 0x87 } else { 0 }
}

fn xor_tweaks(blocks: &mut [[u8; 16]], tweaks: &[u128]) {
    for (block, t) in blocks.iter_mut().zip(tweaks) {
        *block = (u128::from_le_bytes(*block) ^ t).to_le_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn key(s: &str) -> [u8; 16] {
        hex(s).try_into().unwrap()
    }

    /// Decrypts `ctx` as the start of one unit. XTS treats each 16-byte block on its
    /// own, so a vector shorter than a unit checks the first blocks of the unit.
    fn decrypt(key1: &str, key2: &str, unit: u64, ctx: &str) -> Vec<u8> {
        let ctx = hex(ctx);
        let mut buf = vec![0u8; UNIT.max(ctx.len())];
        buf[..ctx.len()].copy_from_slice(&ctx);
        Xts::new(&key(key1), &key(key2)).decrypt_units(unit, &mut buf);
        buf.truncate(ctx.len());
        buf
    }

    // IEEE 1619-2007, Annex B, XTS-AES-128 vectors 1 to 3.
    #[test]
    fn ieee_1619_vector_1_identical_zero_keys() {
        let ptx = decrypt(
            "00000000000000000000000000000000",
            "00000000000000000000000000000000",
            0,
            "917cf69ebd68b2ec9b9fe9a3eadda692cd43d2f59598ed858c02c2652fbf922e",
        );
        assert_eq!(ptx, [0u8; 32]);
    }

    #[test]
    fn ieee_1619_vector_2() {
        let ptx = decrypt(
            "11111111111111111111111111111111",
            "22222222222222222222222222222222",
            0x33_3333_3333,
            "c454185e6a16936e39334038acef838bfb186fff7480adc4289382ecd6d394f0",
        );
        assert_eq!(ptx, [0x44u8; 32]);
    }

    #[test]
    fn ieee_1619_vector_3() {
        let ptx = decrypt(
            "fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0",
            "22222222222222222222222222222222",
            0x33_3333_3333,
            "af85336b597afc1a900b2eb21ec949d292df4c047e0b21532186a5971a227a89",
        );
        assert_eq!(ptx, [0x44u8; 32]);
    }

    /// Vector 4 is a whole 512-byte unit, so it checks the tweak doubling across all
    /// 32 blocks.
    #[test]
    fn ieee_1619_vector_4_whole_unit() {
        let ptx = decrypt(
            "27182818284590452353602874713526",
            "31415926535897932384626433832795",
            0,
            VECTOR_4_CTX,
        );
        let want: Vec<u8> = (0..512).map(|i| i as u8).collect();
        assert_eq!(ptx, want);
    }

    #[test]
    fn consecutive_units_use_consecutive_tweaks() {
        let xts = Xts::new(&[7; 16], &[9; 16]);
        let mut two = vec![0x5au8; 2 * UNIT];
        xts.decrypt_units(41, &mut two);
        let mut second = vec![0x5au8; UNIT];
        xts.decrypt_units(42, &mut second);
        assert_eq!(&two[UNIT..], &second[..]);
        assert_ne!(&two[..UNIT], &second[..]);
    }

    #[test]
    fn batches_match_unit_by_unit_decryption() {
        let xts = Xts::new(&[3; 16], &[4; 16]);
        let units = BATCH + 3;
        let ctx: Vec<u8> = (0..units * UNIT).map(|i| (i * 7) as u8).collect();
        let mut all = ctx.clone();
        xts.decrypt_units(1000, &mut all);
        for (i, want) in all.chunks(UNIT).enumerate() {
            let mut one = ctx[i * UNIT..(i + 1) * UNIT].to_vec();
            xts.decrypt_units(1000 + i as u64, &mut one);
            assert_eq!(one, want, "unit {i}");
        }
    }

    #[test]
    fn first_unit_counts_512_byte_units() {
        assert_eq!(first_unit(179, 4096), 179 * 8);
        assert_eq!(first_unit(3, 16384), 96);
    }

    const VECTOR_4_CTX: &str = concat!(
        "27a7479befa1d476489f308cd4cfa6e2a96e4bbe3208ff25287dd3819616e89c",
        "c78cf7f5e543445f8333d8fa7f56000005279fa5d8b5e4ad40e736ddb4d35412",
        "328063fd2aab53e5ea1e0a9f332500a5df9487d07a5c92cc512c8866c7e860ce",
        "93fdf166a24912b422976146ae20ce846bb7dc9ba94a767aaef20c0d61ad0265",
        "5ea92dc4c4e41a8952c651d33174be51a10c421110e6d81588ede82103a252d8",
        "a750e8768defffed9122810aaeb99f9172af82b604dc4b8e51bcb08235a6f434",
        "1332e4ca60482a4ba1a03b3e65008fc5da76b70bf1690db4eae29c5f1badd03c",
        "5ccf2a55d705ddcd86d449511ceb7ec30bf12b1fa35b913f9f747a8afd1b130e",
        "94bff94effd01a91735ca1726acd0b197c4e5b03393697e126826fb6bbde8ecc",
        "1e08298516e2c9ed03ff3c1b7860f6de76d4cecd94c8119855ef5297ca67e9f3",
        "e7ff72b1e99785ca0a7e7720c5b36dc6d72cac9574c8cbbc2f801e23e56fd344",
        "b07f22154beba0f08ce8891e643ed995c94d9a69c9f1b5f499027a78572aeebd",
        "74d20cc39881c213ee770b1010e4bea718846977ae119f7a023ab58cca0ad752",
        "afe656bb3c17256a9f6e9bf19fdd5a38fc82bbe872c5539edb609ef4f79c203e",
        "bb140f2e583cb2ad15b4aa5b655016a8449277dbd477ef2c8d6c017db738b18d",
        "eb4a427d1923ce3ff262735779a418f20a282df920147beabe421ee5319d0568",
    );
}
