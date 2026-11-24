//! The Fletcher-64 checksum stored in the first 8 bytes of every object header.

const MOD: u64 = 0xFFFF_FFFF;

/// The checksum of `data` (an object without its first 8 bytes), read as little-endian
/// 32-bit words. A trailing partial word is ignored; objects are whole blocks.
///
/// The sums are reduced once per `RUN` words rather than after each one, which gives
/// the same result: reduction commutes with addition, and `RUN` keeps both sums below
/// 2^64 in between.
// sum1 stays below (RUN + 1) * 2^32 and sum2 below (RUN + 1)^2 * 2^32, both far from 2^64.
#[allow(clippy::arithmetic_side_effects)]
pub fn fletcher64(data: &[u8]) -> u64 {
    const RUN: usize = 1024;
    let (mut sum1, mut sum2) = (0u64, 0u64);
    for run in data.as_chunks::<4>().0.chunks(RUN) {
        for word in run {
            sum1 += u64::from(u32::from_le_bytes(*word));
            sum2 += sum1;
        }
        sum1 %= MOD;
        sum2 %= MOD;
    }
    let c1 = MOD - ((sum1 + sum2) % MOD);
    let c2 = MOD - ((sum1 + c1) % MOD);
    (c2 << 32) | c1
}

/// Whether `object` carries a valid checksum. An all-zero block, and a stored checksum
/// of zero or all ones, never count as valid.
pub fn verify(object: &[u8]) -> bool {
    let Some((stored, rest)) = object.split_first_chunk::<8>() else {
        return false;
    };
    let stored = u64::from_le_bytes(*stored);
    stored != 0 && stored != u64::MAX && fletcher64(rest) == stored
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zeros_and_short_input() {
        assert!(!verify(&[0; 4096]));
        assert!(!verify(&[0xff; 4096]));
        assert!(!verify(&[1, 2, 3]));
    }

    /// The definition: both sums reduced after every word.
    fn fletcher64_per_word(data: &[u8]) -> u64 {
        let (mut sum1, mut sum2) = (0u64, 0u64);
        for word in data.as_chunks::<4>().0 {
            sum1 = (sum1 + u64::from(u32::from_le_bytes(*word))) % MOD;
            sum2 = (sum2 + sum1) % MOD;
        }
        let c1 = MOD - ((sum1 + sum2) % MOD);
        let c2 = MOD - ((sum1 + c1) % MOD);
        (c2 << 32) | c1
    }

    #[test]
    fn matches_the_per_word_definition() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut bytes = vec![0u8; 3 * 65536 + 7];
        for b in &mut bytes {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *b = state as u8;
        }
        for len in [0, 4, 4092, 4096, 65528, bytes.len()] {
            assert_eq!(
                fletcher64(&bytes[..len]),
                fletcher64_per_word(&bytes[..len])
            );
        }
        let ones = vec![0xff; 65536];
        assert_eq!(fletcher64(&ones), fletcher64_per_word(&ones));
    }

    #[test]
    fn round_trips_a_stamped_block() {
        let mut block = vec![0u8; 4096];
        block[8..16].copy_from_slice(&7u64.to_le_bytes());
        let sum = fletcher64(&block[8..]);
        block[..8].copy_from_slice(&sum.to_le_bytes());
        assert!(verify(&block));
        block[100] ^= 1;
        assert!(!verify(&block));
    }
}
