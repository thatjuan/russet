//! Judge the real acceptance transaction and two deliberately misordered logs.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use russet_core::{Container, FileDevice, InodeId, Volume};
use russet_model::{Model, Op, Step};
use russet_write::crash::{Image, RunReport, Verdict, judge_log};
use russet_write::device::{Log, Op as DeviceOp};
use serde_json::Value;

use crate::{BASE_NAME, save_log};

struct Temp(PathBuf);

impl Temp {
    fn new(fixture: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("russet-crash-{fixture}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.0) {
            eprintln!("{}: {err}", self.0.display());
        }
    }
}

fn record(test: &str) -> (Image, Model, Log) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/out");
    let mut image = Vec::new();
    let compressed = File::open(fixtures.join("plain-ci.img.gz")).unwrap();
    GzDecoder::new(compressed).read_to_end(&mut image).unwrap();
    let manifest = fs::read_to_string(fixtures.join("plain-ci.manifest.json")).unwrap();
    let temp = Temp::new(test);
    let copy = temp.0.join("copy.img");
    let saved = temp.0.join("recorded.rslog");
    fs::write(&copy, &image).unwrap();
    let before = raw_owners(&copy, &manifest);
    save_log(&copy, &saved).unwrap();
    let log = Log::load(File::open(saved).unwrap()).unwrap();
    (Image::from(image), before, log)
}

/// macOS exposes owner/group 99 as the caller's ID in these manifests. Keep their
/// independent content and metadata expectations, and restore 99 where the untouched
/// fixture stored it so the judge can require exact ownership on Linux.
fn raw_owners(path: &Path, manifest: &str) -> Model {
    let container = Arc::new(Container::open(Arc::new(FileDevice::open(path).unwrap())).unwrap());
    let info = container.volumes().unwrap().remove(0);
    let volume = Volume::open(container, &info, None, None).unwrap();
    let mut manifest: Value = serde_json::from_str(manifest).unwrap();
    for entry in manifest["entries"].as_array_mut().unwrap() {
        let inode = volume
            .inode(InodeId(entry["inode"].as_u64().unwrap()))
            .unwrap();
        if inode.uid == 99 {
            entry["uid"] = 99.into();
        }
        if inode.gid == 99 {
            entry["gid"] = 99.into();
        }
    }
    Model::from_manifest(&manifest.to_string(), Step::A).unwrap()
}

fn inspect(image: &Image, before: &Model, log: &Log) -> RunReport {
    let path = BASE_NAME.to_owned();
    let workload = [
        Op::Create {
            path: path.clone(),
            mode: 0o644,
        },
        Op::Fsync { path },
    ];
    judge_log(log, image, before, &workload, &[]).unwrap()
}

fn print(label: &str, report: &RunReport) {
    println!(
        "{label}: {} states, {} before, {} after, {} both, {} failed ({} lost fsync)",
        report.total(),
        report.before,
        report.after,
        report.both,
        report.failed,
        report.lost_sync
    );
    if let Some(failure) = &report.first_failure {
        println!("first failure: {failure:?}");
    }
}

#[test]
#[ignore = "release-mode crash sweep on spider; see docs/format/acceptance.md"]
fn acceptance_crashes() {
    let (image, before, good) = record("acceptance");
    let report = inspect(&image, &before, &good);
    print("acceptance", &report);
    assert!(report.first_failure.is_none());
    assert!(report.before > 0 && report.after > 0);

    let first_flush = good
        .ops
        .iter()
        .position(|op| matches!(op, DeviceOp::Flush))
        .unwrap();
    let mut early = good.clone();
    let superblock = early.ops.remove(first_flush + 1);
    assert!(matches!(superblock, DeviceOp::Write { offset, .. } if offset != 0));
    early.ops.insert(first_flush, superblock);
    let report = inspect(&image, &before, &early);
    print("superblock before first flush", &report);
    assert!(report.failed > report.lost_sync);

    let mut missing = good.clone();
    assert_eq!(missing.ops.remove(first_flush + 2), DeviceOp::Flush);
    let report = inspect(&image, &before, &missing);
    print("no superblock flush before fsync returns", &report);
    assert!(matches!(
        report.first_failure.as_ref().map(|failure| &failure.verdict),
        Some(Verdict::LostSync { path }) if path == BASE_NAME
    ));
    assert_eq!(report.failed, report.lost_sync);
}

#[test]
#[ignore = "release-mode throughput benchmark on spider"]
fn crash_judging_rate() {
    let (image, before, log) = record("rate");
    let start = Instant::now();
    let mut states = 0;
    while states < 10_000 {
        let report = inspect(&image, &before, &log);
        assert!(report.first_failure.is_none(), "{report:?}");
        states += report.total();
    }
    let elapsed = start.elapsed();
    println!(
        "judged {states} states in {elapsed:.2?} ({:.0}/s)",
        states as f64 / elapsed.as_secs_f64()
    );
    assert!(elapsed < Duration::from_secs(60));
}
