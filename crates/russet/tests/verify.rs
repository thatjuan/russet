//! `russet verify` against the fixture manifests.
#![allow(clippy::unwrap_used)]

#[path = "../../russet-core/tests/common/mod.rs"]
mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn run(image: &Path, manifest: &Path) -> Output {
    run_with(image, manifest, None, &[])
}

/// Runs `russet verify` with `args`, giving it `passphrase` on standard input when there
/// is one.
fn run_with(image: &Path, manifest: &Path, passphrase: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_russet"));
    cmd.arg("verify")
        .arg(image)
        .arg("--manifest")
        .arg(manifest)
        .args(args)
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
        let out = run_with(&image, &manifest_path(name), passphrase.as_str(), &[]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{name}: {stdout}");
    }
}

/// A wrong passphrase and a missing one both exit 4.
#[test]
fn verify_refuses_an_encrypted_volume_it_cannot_unlock() {
    let (image, manifest) = (common::fixture("enc-new"), manifest_path("enc-new"));
    let wrong = run_with(&image, &manifest, Some("test-passphrase-2"), &[]);
    assert_eq!(wrong.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("wrong secret"));
    let locked = run(&image, &manifest);
    assert_eq!(locked.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&locked.stderr).contains("locked"));
}

/// Each volume of `multi`, chosen by name and by index; with no `--volume`, the command
/// lists the three and exits 2.
#[test]
fn verify_passes_on_each_volume_of_multi() {
    let image = common::fixture("multi");
    for (index, part) in ["ci", "cs", "enc"].into_iter().enumerate() {
        let manifest = manifest_path(&format!("multi.{part}"));
        let volume = common::manifest(&format!("multi.{part}"))["volume"].clone();
        let passphrase = volume["passphrase"].as_str();
        let name = volume["name"].as_str().unwrap();
        for selector in [name, &index.to_string()] {
            let out = run_with(&image, &manifest, passphrase, &["--volume", selector]);
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{part} {selector}: {stdout}");
        }
    }
    let out = run(&image, &manifest_path("multi.ci"));
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(r#"0 "MultiCI", 1 "MultiCS", 2 "MultiEnc""#),
        "{stderr}"
    );
}

#[test]
fn verify_reports_a_difference() {
    let mut manifest = common::manifest("plain-cs");
    let entries = manifest["entries"].as_array_mut().unwrap();
    entries[0]["mode"] = 0o600.into();
    entries[0]["btime_ns"] = 1.into();
    // `Case.txt` and `case.txt` are two files here: in upper case neither is found.
    entries[0]["other_case"]["found"] = "case.txt".into();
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
    assert!(stdout.contains("btime_ns: manifest 1,"), "{stdout}");
    assert!(
        stdout.contains(r#"other_case: manifest {"found":"case.txt","name":"CASE.TXT"}, volume {"found":null,"name":"CASE.TXT"};"#),
        "{stdout}"
    );
    assert!(stdout.contains("not in the manifest"), "{stdout}");
}
