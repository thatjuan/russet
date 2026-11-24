//! A minimal reader for the tag-length-value elements of key blobs: single-byte tags,
//! short-form lengths and long-form lengths of up to four bytes. Key blobs use nothing
//! else of DER.

/// One element: its tag, its contents, and its whole encoding with tag and length.
#[derive(Clone, Copy)]
pub struct Tlv<'a> {
    pub tag: u8,
    pub value: &'a [u8],
    pub raw: &'a [u8],
}

/// Bit 5 of a tag: the contents are themselves elements.
pub const CONSTRUCTED: u8 = 0x20;

/// Splits `bytes` into consecutive elements, or `None` when one runs past the end or
/// uses a multi-byte tag or an indefinite length.
pub fn elements(bytes: &[u8]) -> Option<Vec<Tlv<'_>>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (tlv, after) = element(rest)?;
        out.push(tlv);
        rest = after;
    }
    Some(out)
}

/// The contents of the first element tagged `tag`.
pub fn find<'a>(elements: &[Tlv<'a>], tag: u8) -> Option<&'a [u8]> {
    elements.iter().find(|e| e.tag == tag).map(|e| e.value)
}

/// A non-negative big-endian integer of at most eight significant bytes.
pub fn uint(value: &[u8]) -> Option<u64> {
    let start = value.iter().position(|&b| b != 0).unwrap_or(value.len());
    let digits = value.get(start..)?;
    if digits.len() > 8 {
        return None;
    }
    Some(
        digits
            .iter()
            .fold(0u64, |n, &b| n.wrapping_shl(8) | u64::from(b)),
    )
}

fn element(bytes: &[u8]) -> Option<(Tlv<'_>, &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    if tag & 0x1f == 0x1f {
        return None;
    }
    let (&first, mut rest) = rest.split_first()?;
    let len = if first & 0x80 == 0 {
        usize::from(first)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 {
            return None;
        }
        let (digits, after) = rest.split_at_checked(count)?;
        rest = after;
        usize::try_from(uint(digits)?).ok()?
    };
    let (value, after) = rest.split_at_checked(len)?;
    let raw_len = bytes.len().checked_sub(after.len())?;
    let raw = bytes.get(..raw_len)?;
    Some((Tlv { tag, value, raw }, after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_short_and_long_lengths() {
        let mut bytes = vec![0x30, 0x81, 0x03, 0x80, 0x01, 0x07];
        bytes.extend([0x81, 0x82, 0x00, 0x02, 0xaa, 0xbb]);
        let top = elements(&bytes).unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].tag, 0x30);
        assert_eq!(top[0].raw.len(), 6);
        let inner = elements(top[0].value).unwrap();
        assert_eq!(find(&inner, 0x80), Some(&[7u8][..]));
        assert_eq!(top[1].value, [0xaa, 0xbb]);
    }

    #[test]
    fn rejects_truncated_and_unsupported_forms() {
        assert!(
            elements(&[0x80, 0x02, 0x01]).is_none(),
            "value past the end"
        );
        assert!(elements(&[0x80]).is_none(), "no length");
        assert!(elements(&[0x80, 0x80]).is_none(), "indefinite length");
        assert!(
            elements(&[0x80, 0x85, 1, 0, 0, 0, 0]).is_none(),
            "5-byte length"
        );
        assert!(elements(&[0x9f, 0x01, 0x00]).is_none(), "multi-byte tag");
        assert!(elements(&[0x80, 0x84, 0xff, 0xff, 0xff, 0xff]).is_none());
    }

    #[test]
    fn reads_integers() {
        assert_eq!(uint(&[0x01, 0x86, 0xa0]), Some(100_000));
        assert_eq!(uint(&[0x00, 0xff]), Some(255));
        assert_eq!(uint(&[]), Some(0));
        assert_eq!(uint(&[1; 9]), None);
    }
}
