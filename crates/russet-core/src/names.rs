//! File names as directory lookups see them: the normalised form a volume compares, and
//! the 22-bit hash stored in hashed directory-entry keys. See `docs/format/names.md`.

use unicode_normalization::UnicodeNormalization;

/// How a volume compares names, from its incompatible-feature bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRule {
    /// Byte-for-byte; directory keys carry no hash.
    Exact,
    /// Equal after NFD; keys are hashed.
    NormalizationInsensitive,
    /// Equal after NFD and case folding; keys are hashed.
    CaseInsensitive,
}

impl NameRule {
    pub fn hashed(self) -> bool {
        self != NameRule::Exact
    }

    /// The code points this rule compares, or `None` for a name that is not UTF-8 (no
    /// hashed lookup can find one). `Exact` volumes compare bytes and do not call this.
    pub fn canonical(self, name: &[u8]) -> Option<Vec<char>> {
        let name = std::str::from_utf8(name).ok()?;
        Some(match self {
            NameRule::CaseInsensitive => {
                caseless::default_case_fold_str(&name.nfd().collect::<String>())
                    .nfd()
                    .collect()
            }
            NameRule::Exact | NameRule::NormalizationInsensitive => name.nfd().collect(),
        })
    }
}

/// The hash of a canonical name: CRC-32C over its code points as little-endian 32-bit
/// values, complemented, low 22 bits.
pub fn hash(canonical: &[char]) -> u32 {
    let crc = canonical.iter().fold(0, |crc, &c| {
        crc32c::crc32c_append(crc, &u32::from(c).to_le_bytes())
    });
    !crc & 0x003f_ffff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfc_and_nfd_spellings_hash_alike() {
        let rule = NameRule::NormalizationInsensitive;
        let nfc = rule.canonical("caf\u{e9}".as_bytes()).unwrap();
        let nfd = rule.canonical("cafe\u{301}".as_bytes()).unwrap();
        assert_eq!(nfc, nfd);
        assert_eq!(hash(&nfc), hash(&nfd));
    }

    #[test]
    fn case_folds_only_when_insensitive() {
        let ci = NameRule::CaseInsensitive;
        assert_eq!(ci.canonical(b"CASE.TXT"), ci.canonical(b"case.txt"));
        let ni = NameRule::NormalizationInsensitive;
        assert_ne!(ni.canonical(b"CASE.TXT"), ni.canonical(b"case.txt"));
        assert_eq!(ci.canonical(b"\xff"), None);
    }
}
