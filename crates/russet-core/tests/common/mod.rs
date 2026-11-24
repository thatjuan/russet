//! Fixture images and manifests, shared by the integration tests of russet-core and
//! russet (which includes this file by path).
#![allow(dead_code, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The raw image of fixture `name`, decompressed once from `fixtures/out/<name>.img.gz`
/// into `<target>/fixtures/`.
pub fn fixture(name: &str) -> PathBuf {
    let gz = workspace().join(format!("fixtures/out/{name}.img.gz"));
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).parent().unwrap();
    let dir = target.join("fixtures");
    let img = dir.join(format!("{name}.img"));
    let fresh = |img: &Path| {
        let (img, gz) = (img.metadata().ok()?, gz.metadata().ok()?);
        Some(img.modified().ok()? >= gz.modified().ok()?)
    };
    // Tests run on threads of one process; decompress each image once.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap();
    if fresh(&img) != Some(true) {
        std::fs::create_dir_all(&dir).unwrap();
        // Write to a per-process file and rename, so concurrent test runs do not race.
        let tmp = dir.join(format!("{name}.img.{}", std::process::id()));
        let mut input = flate2::read::GzDecoder::new(std::fs::File::open(&gz).unwrap());
        std::io::copy(&mut input, &mut std::fs::File::create(&tmp).unwrap()).unwrap();
        std::fs::rename(&tmp, &img).unwrap();
    }
    img
}

pub fn manifest(name: &str) -> serde_json::Value {
    let path = workspace().join(format!("fixtures/out/{name}.manifest.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// The first volume of `container`.
pub fn first_volume(container: &russet_core::Container) -> russet_core::VolumeInfo {
    container.volumes().unwrap().remove(0)
}
