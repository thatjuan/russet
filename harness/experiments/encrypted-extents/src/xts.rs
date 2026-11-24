//! XTS-AES-128 encryption in 512-byte units (IEEE 1619), the inverse of russet-core's
//! `Xts::decrypt_units`. Kept here: russet-core only reads, and the writer's own
//! encryption belongs to russet-write when step B is built.

use aes::Aes128;
use aes::cipher::array::Array;
use aes::cipher::{BlockCipherEncrypt, KeyInit};

const UNIT: usize = 512;

pub struct XtsEncrypt {
    data: Aes128,
    tweak: Aes128,
}

impl XtsEncrypt {
    /// From a volume key: key 1 is the first 16 bytes, key 2 the last 16.
    pub fn new(key: &[u8; 32]) -> XtsEncrypt {
        let (k1, k2) = key.split_at(16);
        let half = |k: &[u8]| Array::from(<[u8; 16]>::try_from(k).unwrap_or_default());
        XtsEncrypt {
            data: Aes128::new(&half(k1)),
            tweak: Aes128::new(&half(k2)),
        }
    }

    /// Encrypts `data` in place, unit `i` having unit number `first_unit + i`.
    pub fn encrypt_units(&self, first_unit: u64, data: &mut [u8]) {
        for (i, unit) in data.as_chunks_mut::<UNIT>().0.iter_mut().enumerate() {
            let mut t = Array::from(u128::from(first_unit + i as u64).to_le_bytes());
            self.tweak.encrypt_block(&mut t);
            let mut t = u128::from_le_bytes(t.0);
            for block in unit.as_chunks_mut::<16>().0 {
                let x = u128::from_le_bytes(*block) ^ t;
                let mut b = Array::from(x.to_le_bytes());
                self.data.encrypt_block(&mut b);
                block.copy_from_slice(&(u128::from_le_bytes(b.0) ^ t).to_le_bytes());
                let carry = t >> 127;
                t = (t << 1) ^ if carry != 0 { 0x87 } else { 0 };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russet_core::crypto::xts::Xts;

    #[test]
    fn decrypts_back_with_russet_core() {
        let key: [u8; 32] = std::array::from_fn(|i| i as u8 * 7 + 1);
        let plain: Vec<u8> = (0..4096).map(|i| (i * 31 % 251) as u8).collect();
        let mut buf = plain.clone();
        XtsEncrypt::new(&key).encrypt_units(800, &mut buf);
        assert_ne!(buf, plain);
        let (k1, k2) = key.split_at(16);
        Xts::new(k1.try_into().unwrap(), k2.try_into().unwrap()).decrypt_units(800, &mut buf);
        assert_eq!(buf, plain);
    }
}
