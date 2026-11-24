//! `russet verify` against the fixture manifests.
#![allow(clippy::unwrap_used)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn run(image: &Path, manifest: &Path) -> Output {
    run_with(image, manifest, None)
}

/// Runs `russet verify`, giving it `passphrase` on standard input when there is one.
fn run_with(image: &Path, manifest: &Path, passphrase: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_russet"));
    cmd.arg("verify")
        .arg(image)
        .arg("--manifest")
        .arg(manifest)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if passphrase.is_some() {
        cmd.args(["--passphrase-fd", "0"]);
    }
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    if let Some(passphrase) = passphrase {
        writeln!(stdin, "{passphrase}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    println!("{}", String::from_utf8_lossy(&out.stdout));
    println!("{}", String::from_utf8_lossy(&out.stderr));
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
fn verify_unlocks_the_encrypted_fixtures() {
    for name in ["enc-new", "enc-rolled"] {
        let passphrase = common::manifest(name)["volume"]["passphrase"].clone();
        let image = common::fixture(name);
        let out = run_with(&image, &manifest_path(name), passphrase.as_str());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{name}: {stdout}");
    }
}

/// A wrong passphrase and a missing one both exit 4.
#[test]
fn verify_refuses_an_encrypted_volume_it_cannot_unlock() {
    let (image, manifest) = (common::fixture("enc-new"), manifest_path("enc-new"));
    let wrong = run_with(&image, &manifest, Some("test-passphrase-2"));
    assert_eq!(wrong.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("wrong secret"));
    let locked = run(&image, &manifest);
    assert_eq!(locked.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&locked.stderr).contains("locked"));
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
