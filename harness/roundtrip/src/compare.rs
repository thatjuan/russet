//! Comparing the manifest macOS wrote with the one the model expects (step 3), and the
//! allow-list of what macOS adds by itself, which is not a difference.

use std::collections::BTreeMap;

use serde_json::Value;

/// Paths macOS creates on its own on a volume it mounts read-write: the file-system
/// event log, written "depending on timing" (fixtures/README.md).
pub fn allowed_path(path: &str) -> bool {
    path == ".fseventsd" || path.starts_with(".fseventsd/")
}

/// Attributes macOS adds by itself: provenance, on every file and directory a process it
/// tracks creates (fixtures/README.md).
const ALLOWED_XATTRS: &[&str] = &["com.apple.provenance"];

/// macOS's unknown owner. The fixtures' files are stored with it (they were written on a
/// mount without owners), and macOS shows such a file as owned by whoever looks: the
/// templates' manifests, walked by their maker, say 501, and the guest's walk, as root,
/// says 99. An owner of 99 therefore matches any expected owner, as in `russet verify`.
/// The writer stores 99 on what it creates, so an expected 99 matches any owner too.
const UNKNOWN_OWNER: u64 = 99;

/// Header fields that describe where the manifest was written, not the volume.
const IGNORED_HEADER: &[&str] = &["image", "macos", "entries"];

/// Every difference between `expected` and `actual`, as manifests (parsed JSON). A field
/// the expected manifest has as `null` is one the model does not predict, and matches
/// anything.
pub fn differences(expected: &Value, actual: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for (key, want) in expected.as_object().into_iter().flatten() {
        if !IGNORED_HEADER.contains(&key.as_str()) && Some(want) != actual.get(key) {
            out.push(format!(
                "header {key}: expected {want}, got {}",
                actual.get(key).unwrap_or(&Value::Null)
            ));
        }
    }
    let entries = |m: &Value| -> BTreeMap<String, Value> {
        m["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| Some((e["path"].as_str()?.to_owned(), e.clone())))
            .filter(|(p, _)| !allowed_path(p))
            .collect()
    };
    let (want, have) = (entries(expected), entries(actual));
    for path in want.keys().filter(|p| !have.contains_key(*p)) {
        out.push(format!("missing {path}"));
    }
    for path in have.keys().filter(|p| !want.contains_key(*p)) {
        out.push(format!("unexpected {path}"));
    }
    for (path, e) in &want {
        let Some(a) = have.get(path) else { continue };
        for (field, value) in e.as_object().into_iter().flatten() {
            let got = &a[field];
            let differs = match field.as_str() {
                "xattrs" => xattrs_differ(value, got),
                "uid" | "gid"
                    if got.as_u64() == Some(UNKNOWN_OWNER)
                        || value.as_u64() == Some(UNKNOWN_OWNER) =>
                {
                    false
                }
                _ => !value.is_null() && value != got,
            };
            if differs {
                out.push(format!("{path}: {field} expected {value}, got {got}"));
            }
        }
    }
    out
}

/// Attributes differ unless they are equal once the allowed ones only `actual` has are
/// left out.
fn xattrs_differ(expected: &Value, actual: &Value) -> bool {
    let Some(have) = actual.as_object() else {
        return !expected.is_null();
    };
    let mut have = have.clone();
    for name in ALLOWED_XATTRS {
        if expected.get(name).is_none() {
            have.remove(*name);
        }
    }
    expected.as_object() != Some(&have)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest(entries: Value) -> Value {
        json!({"image": "a", "macos": "27", "container_offset": 0, "volume": {"name": "V"}, "entries": entries})
    }

    #[test]
    fn what_macos_adds_is_allowed_and_nulls_match_anything() {
        let expected = manifest(json!([
            {"path": "f", "mode": 420, "mtime_ns": null, "xattrs": {}},
        ]));
        let actual = manifest(json!([
            {"path": ".fseventsd", "mode": 448},
            {"path": "f", "mode": 420, "mtime_ns": 5, "xattrs": {"com.apple.provenance": {"size": 11}}},
        ]));
        assert_eq!(
            differences(&expected, &{
                let mut a = actual.clone();
                a["macos"] = json!("26");
                a
            }),
            Vec::<String>::new()
        );

        let wrong = manifest(json!([{"path": "f", "mode": 384, "xattrs": {"user.a": {}}}]));
        let found = differences(&expected, &wrong);
        assert_eq!(found.len(), 2, "{found:?}");
    }
}
