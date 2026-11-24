//! Names as the volume compares them, and the other spellings a manifest looks up.

use russet_core::names::NameRule;
use unicode_normalization::UnicodeNormalization;

/// The longest name a directory entry holds, in bytes of UTF-8.
pub const NAME_MAX: usize = 255;

/// What two names must share to be the same name under `rule`.
pub fn key(rule: NameRule, name: &str) -> Vec<char> {
    match rule {
        NameRule::Exact => name.chars().collect(),
        _ => rule
            .canonical(name.as_bytes())
            .unwrap_or_else(|| name.chars().collect()),
    }
}

/// The name in upper case, or in lower case if it is upper case already; `None` if
/// neither differs. `fixtures/manifest.py` computes the same.
pub fn other_case(name: &str) -> Option<String> {
    let upper = name.to_uppercase();
    let other = if upper != name {
        upper
    } else {
        name.to_lowercase()
    };
    (other != name).then_some(other)
}

/// The name in NFD, or in NFC if it is NFD already; `None` if neither differs.
pub fn other_form(name: &str) -> Option<String> {
    let nfd: String = name.nfd().collect();
    let other = if nfd != name {
        nfd
    } else {
        name.nfc().collect()
    };
    (other != name).then_some(other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings() {
        assert_eq!(other_case("Case.txt").as_deref(), Some("CASE.TXT"));
        assert_eq!(other_case("ABC").as_deref(), Some("abc"));
        assert_eq!(other_case("123"), None);
        assert_eq!(other_form("caf\u{e9}").as_deref(), Some("cafe\u{301}"));
        assert_eq!(other_form("cafe\u{301}").as_deref(), Some("caf\u{e9}"));
        assert_eq!(other_form("plain"), None);
    }

    #[test]
    fn keys_follow_the_rule() {
        let ci = NameRule::CaseInsensitive;
        let ni = NameRule::NormalizationInsensitive;
        assert_eq!(key(ci, "Caf\u{e9}"), key(ci, "cafe\u{301}"));
        assert_ne!(key(ni, "Case"), key(ni, "case"));
        assert_eq!(key(ni, "caf\u{e9}"), key(ni, "cafe\u{301}"));
        assert_ne!(
            key(NameRule::Exact, "caf\u{e9}"),
            key(NameRule::Exact, "cafe\u{301}")
        );
    }
}
