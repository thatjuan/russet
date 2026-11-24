//! `russet check`: clean on a fixture, and a finding with its invariant on a damaged copy.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::path::Path;
use std::process::Command;

use russet_damage::{Fault, damage};

fn check(image: &Path, json: bool) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_russet"));
    cmd.arg("check");
    if json {
        cmd.arg("--json");
    }
    cmd.arg(image).output().unwrap()
}

#[test]
fn a_fixture_is_clean_and_a_damaged_copy_is_not() {
    let image = common::fixture("plain-cs");
    let out = check(&image, false);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "0 findings\n");

    let damaged = damage(&std::fs::read(&image).unwrap(), Fault::WrongChildCount).unwrap();
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("check-wrong-child-count.img");
    std::fs::write(&path, damaged).unwrap();
    let out = check(&path, true);
    assert_eq!(out.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let findings = report["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1, "{report:#}");
    assert_eq!(findings[0]["invariant"], 6);
    assert_eq!(findings[0]["name"], "names");
}
