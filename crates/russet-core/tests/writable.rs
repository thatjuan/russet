//! `FileDevice::open_rw`: the exclusive hold, failure as a one-way state, and `flush`
//! as `fdatasync`. Two tests re-run this binary as a child process, selected by an
//! environment variable, so that the hold and the system calls are seen from outside.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use russet_core::device::{ALIGN, AlignedBuf, FileDevice, WriteStats};
use russet_core::{BlockDevice, WritableDevice};

/// Set to an image path, this asks the child tests below to act on it.
const CHILD: &str = "RUSSET_WRITABLE_CHILD";

/// A new image of `blocks` 4 KiB blocks in the system's temporary directory, removed
/// with what else it names (`with_extension`) when dropped. Not under
/// `CARGO_TARGET_TMPDIR`, which may sit on a network share: macOS's SMB client grants
/// a second exclusive `flock` on the same file.
struct Image(PathBuf);

impl Image {
    fn new(name: &str, blocks: usize) -> Self {
        let file = format!("russet-writable-{name}-{}.img", std::process::id());
        let path = std::env::temp_dir().join(file);
        let bytes: Vec<u8> = (0..blocks * ALIGN).map(|i| (i % 253) as u8).collect();
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl std::ops::Deref for Image {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Image {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("strace"));
    }
}

/// Held by every test that starts a child process, for its whole run. A process started
/// while another test holds an image open with `open_rw` gets a copy of that descriptor,
/// and with it the hold, until it executes its program; a test that drops its device
/// and opens the image again at that moment finds it still held.
static SPAWNING: Mutex<()> = Mutex::new(());

fn spawning() -> MutexGuard<'static, ()> {
    SPAWNING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Runs the test `name` of this binary in a child process with `CHILD` set to `path`,
/// under `wrapper` if given, and says whether it passed.
fn run_child(name: &str, path: &Path, wrapper: &[&str]) -> bool {
    let exe = std::env::current_exe().unwrap();
    let (program, args) = match wrapper.split_first() {
        Some((program, rest)) => (Path::new(program), rest.to_vec()),
        None => (exe.as_path(), Vec::new()),
    };
    let mut cmd = Command::new(program);
    cmd.args(args);
    if !wrapper.is_empty() {
        cmd.arg(&exe);
    }
    cmd.args([name, "--exact", "--test-threads=1"])
        .env(CHILD, path)
        .status()
        .unwrap()
        .success()
}

#[test]
fn a_second_writer_is_refused_in_this_process_and_another() {
    let _spawning = spawning();
    let path = Image::new("held", 4);
    let first = FileDevice::open_rw(&path).unwrap();
    let again = FileDevice::open_rw(&path).err().unwrap();
    assert_eq!(again.kind(), std::io::ErrorKind::ResourceBusy);
    assert!(
        run_child("child_cannot_open_rw", &path, &[]),
        "another process opened the image for writing"
    );
    drop(first);
    assert!(FileDevice::open_rw(&path).is_ok());
    // Readers are not held off.
    assert!(FileDevice::open(&path).is_ok());
}

/// In the child of the test above: `open_rw` must fail while the parent holds the image.
#[test]
fn child_cannot_open_rw() {
    let Some(path) = std::env::var_os(CHILD) else {
        return;
    };
    let err = FileDevice::open_rw(path).err().unwrap();
    assert_eq!(err.kind(), std::io::ErrorKind::ResourceBusy);
}

#[test]
fn writes_reach_the_file_and_a_failed_write_is_fatal() {
    let path = Image::new("fatal", 4);
    let dev = FileDevice::open_rw(&path).unwrap();
    let mut block = AlignedBuf::zeroed(ALIGN);
    block.fill(0xa5);
    dev.write_at(ALIGN as u64, &block).unwrap();
    let mut back = AlignedBuf::zeroed(ALIGN);
    dev.read_at(ALIGN as u64, &mut back).unwrap();
    assert_eq!(&back[..], &block[..]);

    // Past the end: refused, and the device is failed from then on.
    assert!(dev.write_at(4 * ALIGN as u64, &block).is_err());
    assert!(dev.write_at(0, &block).is_err());
    assert!(dev.flush().is_err());
    assert_eq!(
        dev.write_stats(),
        WriteStats {
            writes: 1,
            bytes: ALIGN as u64,
            flushes: 0
        }
    );
    drop(dev);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len(), 4 * ALIGN, "a refused write grew the file");
    assert!(
        bytes[..ALIGN]
            .iter()
            .enumerate()
            .all(|(i, &b)| b == (i % 253) as u8)
    );
    assert!(bytes[ALIGN..2 * ALIGN].iter().all(|&b| b == 0xa5));
}

/// `flush` is one `fdatasync`, seen with `strace` where it is installed (spider has it).
#[cfg(target_os = "linux")]
#[test]
fn flush_is_fdatasync() {
    let strace = Path::new("/usr/bin/strace");
    if !strace.exists() {
        eprintln!("skipped: no {}", strace.display());
        return;
    }
    let _spawning = spawning();
    let path = Image::new("flush", 2);
    let trace = path.with_extension("strace");
    let out = trace.to_str().unwrap();
    let wrapper = [
        "/usr/bin/strace",
        "-f",
        "-qq",
        "-e",
        "trace=fdatasync",
        "-o",
        out,
    ];
    assert!(run_child("child_flushes_once", &path, &wrapper));
    let calls = std::fs::read_to_string(&trace).unwrap();
    let calls: Vec<&str> = calls.lines().filter(|l| l.contains("fdatasync(")).collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].contains("= 0"), "{calls:?}");
}

/// In the child of the test above: one write and one flush.
#[test]
fn child_flushes_once() {
    let Some(path) = std::env::var_os(CHILD) else {
        return;
    };
    let dev = FileDevice::open_rw(path).unwrap();
    dev.write_at(0, &AlignedBuf::zeroed(ALIGN)).unwrap();
    dev.flush().unwrap();
    assert_eq!(dev.write_stats().flushes, 1);
}
