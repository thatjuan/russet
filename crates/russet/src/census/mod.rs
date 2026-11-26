//! `russet census`: what changed between two states of one volume, record by record and
//! field by field, for comparing what macOS writes for an operation with what russet's
//! writer does (`docs/WRITE-DESIGN.md`, "Verification"). It covers the container and
//! volume superblocks, the head of the space manager, both object maps, every catalog
//! record, the document-id index and the extent-reference tree.
//!
//! The comparison mode reduces two censuses to what does not depend on where things
//! were put or when: block addresses, xids, checksums and times are left out, and so are
//! the records and changes that consist of nothing else.

mod fields;
mod records;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use russet_core::{Container, Result, Volume};
use serde_json::{Value, json};

pub use records::Section;
use records::{Record, Records};

/// What happened to one record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Added,
    Removed,
    Changed,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Added => "added",
            Kind::Removed => "removed",
            Kind::Changed => "changed",
        }
    }

    fn from_name(name: &str) -> Option<Kind> {
        [Kind::Added, Kind::Removed, Kind::Changed]
            .into_iter()
            .find(|k| k.name() == name)
    }
}

/// One field of a record that differs: absent on a side where the record or field is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// One record added, removed or changed. An added or removed record lists all its fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub section: Section,
    pub kind: Kind,
    pub record: String,
    pub fields: Vec<Field>,
}

/// One state of a volume, every record of it read.
pub struct State(BTreeMap<Section, Records>);

impl State {
    pub fn read(container: &Container, volume: &Volume) -> Result<State> {
        records::collect(container, volume).map(State)
    }
}

/// The changes from `before` to `after`, by section and then in on-disk key order.
pub fn census(before: &State, after: &State) -> Vec<Change> {
    let empty = Records::new();
    let mut changes = Vec::new();
    for section in Section::ALL {
        let old = before.0.get(&section).unwrap_or(&empty);
        let new = after.0.get(&section).unwrap_or(&empty);
        let keys: BTreeSet<&Vec<u8>> = old.keys().chain(new.keys()).collect();
        for key in keys {
            let change = match (old.get(key), new.get(key)) {
                (Some(a), Some(b)) => changed(section, a, b),
                (None, Some(b)) => Some(whole(section, Kind::Added, b)),
                (Some(a), None) => Some(whole(section, Kind::Removed, a)),
                (None, None) => None,
            };
            changes.extend(change);
        }
    }
    changes
}

fn whole(section: Section, kind: Kind, record: &Record) -> Change {
    let fields = record
        .fields
        .iter()
        .map(|(name, value)| {
            let value = Some(value.clone());
            let (before, after) = match kind {
                Kind::Removed => (value, None),
                _ => (None, value),
            };
            Field {
                name: name.clone(),
                before,
                after,
            }
        })
        .collect();
    Change {
        section,
        kind,
        record: record.label.clone(),
        fields,
    }
}

fn changed(section: Section, old: &Record, new: &Record) -> Option<Change> {
    let names: BTreeSet<&String> = old.fields.keys().chain(new.fields.keys()).collect();
    let fields: Vec<Field> = names
        .into_iter()
        .filter_map(|name| {
            let (before, after) = (old.fields.get(name), new.fields.get(name));
            (before != after).then(|| Field {
                name: name.clone(),
                before: before.cloned(),
                after: after.cloned(),
            })
        })
        .collect();
    (!fields.is_empty()).then(|| Change {
        section,
        kind: Kind::Changed,
        record: new.label.clone(),
        fields,
    })
}

/// The census as a table: a line per record, then a line per field, indented.
pub fn table(changes: &[Change]) -> String {
    let mut out = String::new();
    for change in changes {
        let _ = writeln!(
            out,
            "{:<14} {:<8} {}",
            change.section.name(),
            change.kind.name(),
            change.record
        );
        for field in &change.fields {
            let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".into());
            let value = match change.kind {
                Kind::Added => show(&field.after),
                Kind::Removed => show(&field.before),
                Kind::Changed => format!("{} -> {}", show(&field.before), show(&field.after)),
            };
            let _ = writeln!(out, "    {}: {value}", field.name);
        }
    }
    let _ = write!(out, "{} records differ", changes.len());
    out
}

pub fn to_json(changes: &[Change]) -> Value {
    let changes: Vec<Value> = changes
        .iter()
        .map(|c| {
            let fields: Vec<Value> = c
                .fields
                .iter()
                .map(|f| json!({ "name": f.name, "before": f.before, "after": f.after }))
                .collect();
            json!({
                "section": c.section.name(),
                "change": c.kind.name(),
                "record": c.record,
                "fields": fields,
            })
        })
        .collect();
    json!({ "changes": changes })
}

/// The changes of a census written by `to_json`, or why it is not one.
pub fn from_json(value: &Value) -> std::result::Result<Vec<Change>, String> {
    let text = |v: &Value, what: &str| {
        v.as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("census: no {what}"))
    };
    let changes = value["changes"].as_array().ok_or("census: no changes")?;
    changes
        .iter()
        .map(|c| {
            let section = Section::from_name(&text(&c["section"], "section")?)
                .ok_or("census: unknown section")?;
            let kind =
                Kind::from_name(&text(&c["change"], "change")?).ok_or("census: unknown change")?;
            let fields = c["fields"]
                .as_array()
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .map(|f| {
                    Ok(Field {
                        name: text(&f["name"], "field name")?,
                        before: f["before"].as_str().map(str::to_owned),
                        after: f["after"].as_str().map(str::to_owned),
                    })
                })
                .collect::<std::result::Result<_, String>>()?;
            Ok(Change {
                section,
                kind,
                record: text(&c["record"], "record")?,
                fields,
            })
        })
        .collect()
}

/// Fields that hold block addresses or positions in the checkpoint rings, compared by
/// the last part of their name.
const ADDRESSES: [&str; 13] = [
    "paddr",
    "phys_block_num",
    "crypto_id",
    "omap_oid",
    "extentref_tree_oid",
    "snap_meta_tree_oid",
    "tree_oid",
    "xp_desc_next",
    "xp_data_next",
    "xp_desc_index",
    "xp_data_index",
    "xp_desc_len",
    "xp_data_len",
];

/// Whether the comparison leaves a field out: an address, an xid, a checksum or a time.
fn ignored(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name);
    let last = last.split('[').next().unwrap_or(last);
    ADDRESSES.contains(&last)
        || last.contains("xid")
        || last == "checksum"
        || last.ends_with("time")
        || last == "timestamp"
        || last == "date_added"
}

/// A change with addresses, xids and times taken out, as one line; `None` when nothing
/// else is left of it.
fn signature(change: &Change) -> Option<String> {
    let value = |f: &Field| match change.kind {
        Kind::Removed => f.before.clone(),
        _ => f.after.clone(),
    };
    let record = match change.section {
        // An object-map record is named by its oid alone.
        Section::ContainerOmap | Section::VolumeOmap => change
            .record
            .split(" xid ")
            .next()
            .unwrap_or_default()
            .to_owned(),
        // A physical extent by its owner, not by where it starts.
        Section::ExtentRefs => {
            let owner = change.fields.iter().find(|f| f.name == "owning_obj_id");
            let owner = owner.and_then(value).unwrap_or_default();
            format!("phys of {owner}")
        }
        _ => change.record.clone(),
    };
    let kept: Vec<String> = change
        .fields
        .iter()
        .filter(|f| !ignored(&f.name))
        .map(|f| format!("{}={}", f.name, value(f).unwrap_or_else(|| "-".into())))
        .collect();
    if change.kind == Kind::Changed && kept.is_empty() {
        return None;
    }
    Some(format!(
        "{} {} {} {}",
        change.section.name(),
        change.kind.name(),
        record,
        kept.join(" ")
    ))
}

/// What one census has that the other lacks, once addresses, xids and times are left
/// out: `(only in ours, only in theirs)`, each sorted, counting repeats.
pub fn compare(ours: &[Change], theirs: &[Change]) -> (Vec<String>, Vec<String>) {
    let mut count: BTreeMap<String, i64> = BTreeMap::new();
    for sig in ours.iter().filter_map(signature) {
        *count.entry(sig).or_default() += 1;
    }
    for sig in theirs.iter().filter_map(signature) {
        *count.entry(sig).or_default() -= 1;
    }
    let mut only_ours = Vec::new();
    let mut only_theirs = Vec::new();
    for (sig, n) in count {
        let list = if n > 0 {
            &mut only_ours
        } else {
            &mut only_theirs
        };
        list.extend(std::iter::repeat_n(sig, n.unsigned_abs() as usize));
    }
    (only_ours, only_theirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(section: Section, kind: Kind, record: &str, fields: &[(&str, &str, &str)]) -> Change {
        let opt = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        Change {
            section,
            kind,
            record: record.into(),
            fields: fields
                .iter()
                .map(|(n, b, a)| Field {
                    name: (*n).into(),
                    before: opt(b),
                    after: opt(a),
                })
                .collect(),
        }
    }

    #[test]
    fn comparison_leaves_out_addresses_xids_and_times() {
        let mac = [
            change(
                Section::Catalog,
                Kind::Changed,
                "inode 0x2",
                &[("mod_time", "1", "2"), ("nchildren_or_nlink", "3", "4")],
            ),
            change(
                Section::VolumeOmap,
                Kind::Added,
                "oid 0x402 xid 9",
                &[("paddr", "", "100"), ("size", "", "4096")],
            ),
            change(
                Section::ExtentRefs,
                Kind::Added,
                "phys 500",
                &[("owning_obj_id", "", "31"), ("len", "", "1")],
            ),
            change(
                Section::Volume,
                Kind::Changed,
                "volume superblock",
                &[("header.xid", "5", "6")],
            ),
        ];
        let ours = [
            change(
                Section::Catalog,
                Kind::Changed,
                "inode 0x2",
                &[("mod_time", "1", "7"), ("nchildren_or_nlink", "3", "4")],
            ),
            change(
                Section::VolumeOmap,
                Kind::Added,
                "oid 0x402 xid 7",
                &[("paddr", "", "260"), ("size", "", "4096")],
            ),
            change(
                Section::ExtentRefs,
                Kind::Added,
                "phys 900",
                &[("owning_obj_id", "", "31"), ("len", "", "1")],
            ),
        ];
        assert_eq!(compare(&ours, &mac), (vec![], vec![]));

        let wrong = [change(
            Section::Catalog,
            Kind::Changed,
            "inode 0x2",
            &[("nchildren_or_nlink", "3", "5")],
        )];
        let (only_ours, only_mac) = compare(&wrong, &mac);
        assert_eq!(
            only_ours,
            ["catalog changed inode 0x2 nchildren_or_nlink=5"]
        );
        assert_eq!(only_mac.len(), 3, "{only_mac:?}");
    }

    #[test]
    fn json_round_trips() {
        let changes = [change(
            Section::Catalog,
            Kind::Added,
            "drec 0x2 \"a\"",
            &[("file_id", "", "31")],
        )];
        assert_eq!(from_json(&to_json(&changes)).unwrap(), changes);
    }
}
