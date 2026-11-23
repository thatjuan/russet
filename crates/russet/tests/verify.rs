//! `russet verify` against the fixture manifests. The encrypted fixtures follow once
//! #5 can unlock them.
#![allow(clippy::unwrap_used)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(image: &Path, manifest: &Path) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_russet"))
        .arg("verify")
        .arg(image)
        .arg("--manifest")
        .arg(manifest)
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&out.stdout));
    out
}

fn manifest_path(name: &str) -> PathBuf {
    common::workspace().join(format!("fixtures/out/{name}.manifest.json"))
}

#[test]
fn verify_passes_on_the_unencrypted_fixtures() {
    for name in ["plain-ci", "plain-cs", "gpt", "compressed"] {
        let out = run(&common::fixture(name), &manifest_path(name));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{name}: {stdout}");
    }
}

#[test]
fn verify_reports_a_difference() {
    let mut manifest = common::manifest("plain-cs");
    let entries = manifest["entries"].as_array_mut().unwrap();
    entries[0]["mode"] = 0o600.into();
    entries.pop();
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("plain-cs.changed.json");
    std::fs::write(&path, manifest.to_string()).unwrap();

    let out = run(&common::fixture("plain-cs"), &path);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout.contains("Case.txt: mode: manifest 384, volume 420;"),
        "{stdout}"
    );
    assert!(stdout.contains("not in the manifest"), "{stdout}");
}
