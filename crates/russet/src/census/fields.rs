//! Named fields of an on-disk struct, taken from its `Debug` output, so that the census
//! follows `russet_core::ondisk` without a second list of every field to keep in step.
//!
//! `Debug` of those structs is `Name { field: value, .. }`, where a value is a nested
//! struct, a little-endian integer (`U64(5)`), a plain byte (`7`) or an array of these.
//! Nested fields are joined with `.`, array elements get `[i]`, and an array of bytes
//! becomes one field: its text when it is printable ASCII padded with NULs, else hex.

use std::collections::BTreeMap;
use std::fmt::Debug;

/// Field name to value, in name order.
pub type Fields = BTreeMap<String, String>;

/// The fields of `value`.
pub fn of(value: &impl Debug) -> Fields {
    let text = format!("{value:?}");
    let mut fields = Fields::new();
    let mut parser = Parser {
        text: text.as_bytes(),
        at: 0,
    };
    if let Some(parsed) = parser.value() {
        flatten(&parsed, String::new(), &mut fields);
    }
    fields
}

/// Adds the fields of `value` to `fields`, each name prefixed with `prefix.`.
pub fn add(fields: &mut Fields, prefix: &str, value: &impl Debug) {
    for (name, v) in of(value) {
        let name = if name.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix}.{name}")
        };
        fields.insert(name, v);
    }
}

enum Value {
    Struct(Vec<(String, Value)>),
    /// A tuple struct; the integer wrappers have one element.
    Tuple(Vec<Value>),
    Array(Vec<Value>),
    Atom(String),
}

fn flatten(value: &Value, name: String, out: &mut Fields) {
    let join = |field: &str| {
        if name.is_empty() {
            field.to_owned()
        } else {
            format!("{name}.{field}")
        }
    };
    match value {
        Value::Struct(fields) => {
            for (field, v) in fields {
                flatten(v, join(field), out);
            }
        }
        Value::Tuple(items) if items.len() == 1 => {
            if let Some(item) = items.first() {
                flatten(item, name, out);
            }
        }
        Value::Tuple(items) | Value::Array(items) => match bytes(items) {
            Some(bytes) => {
                out.insert(name, show_bytes(&bytes));
            }
            None => {
                for (i, item) in items.iter().enumerate() {
                    flatten(item, format!("{name}[{i}]"), out);
                }
            }
        },
        Value::Atom(atom) => {
            out.insert(name, atom.clone());
        }
    }
}

/// The items as bytes, when every one is a plain number below 256.
fn bytes(items: &[Value]) -> Option<Vec<u8>> {
    if items.is_empty() {
        return None;
    }
    items
        .iter()
        .map(|item| match item {
            Value::Atom(atom) => atom.parse::<u8>().ok(),
            _ => None,
        })
        .collect()
}

/// Bytes as `"text"` when they are printable ASCII followed only by NULs, else as hex.
pub fn show_bytes(bytes: &[u8]) -> String {
    let text_len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let (text, rest) = bytes.split_at(text_len);
    if !text.is_empty()
        && text.iter().all(|b| b.is_ascii_graphic() || *b == b' ')
        && rest.iter().all(|&b| b == 0)
    {
        format!("{:?}", String::from_utf8_lossy(text))
    } else {
        hex(bytes)
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A parser of the `Debug` grammar above.
struct Parser<'t> {
    text: &'t [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn skip_spaces(&mut self) {
        while self.peek() == Some(b' ') {
            self.at += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.skip_spaces();
        let found = self.peek() == Some(c);
        if found {
            self.at += 1;
        }
        found
    }

    /// A run of identifier or number characters.
    fn word(&mut self) -> String {
        self.skip_spaces();
        let start = self.at;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'.')
        {
            self.at += 1;
        }
        String::from_utf8_lossy(self.text.get(start..self.at).unwrap_or_default()).into_owned()
    }

    fn value(&mut self) -> Option<Value> {
        self.skip_spaces();
        if self.eat(b'[') {
            return Some(Value::Array(self.list(b']')?));
        }
        let word = self.word();
        if word.is_empty() {
            return None;
        }
        self.skip_spaces();
        match self.peek() {
            Some(b'{') => {
                self.at += 1;
                let mut fields = Vec::new();
                while !self.eat(b'}') {
                    let name = self.word();
                    if name.is_empty() || !self.eat(b':') {
                        return None;
                    }
                    fields.push((name, self.value()?));
                    self.eat(b',');
                }
                Some(Value::Struct(fields))
            }
            Some(b'(') => {
                self.at += 1;
                Some(Value::Tuple(self.list(b')')?))
            }
            _ => Some(Value::Atom(word)),
        }
    }

    fn list(&mut self, close: u8) -> Option<Vec<Value>> {
        let mut items = Vec::new();
        while !self.eat(close) {
            items.push(self.value()?);
            self.eat(b',');
        }
        Some(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russet_core::ondisk::ObjHeader;
    use russet_core::ondisk::superblock::Prange;
    use zerocopy::FromZeros;

    /// Read only through `Debug`, as the on-disk structs are here.
    #[allow(dead_code)]
    #[derive(Debug)]
    struct Sample {
        header: ObjHeader,
        runs: [Prange; 2],
        name: [u8; 8],
        id: [u8; 4],
    }

    #[test]
    fn nested_structs_arrays_and_bytes_flatten() {
        let mut header = ObjHeader::new_zeroed();
        header.oid = 1026.into();
        let mut runs = [Prange::new_zeroed(); 2];
        runs[1].block_count = 7.into();
        let sample = Sample {
            header,
            runs,
            name: *b"Plain\0\0\0",
            id: [0xde, 0xad, 0, 1],
        };
        let fields = of(&sample);
        assert_eq!(fields["header.oid"], "1026");
        assert_eq!(fields["runs[1].block_count"], "7");
        assert_eq!(fields["name"], "\"Plain\"");
        assert_eq!(fields["id"], "dead0001");
        assert!(fields.contains_key("header.checksum"), "{fields:?}");
    }
}
