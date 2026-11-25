//! `russet unmount`: the Unix socket a read-write mount listens on, and the command
//! that uses it. A plain `umount` of an image mount does not wait for the server, so
//! `russet unmount <mountpoint>` asks the server to commit, write block 0 and exit,
//! and returns only once the server has gone and the mount with it.
//!
//! The socket is `russet/<hash>.sock` in the user's runtime directory
//! (`$XDG_RUNTIME_DIR`, else `/run/user/<uid>`), or in `/run` for root, where `<hash>`
//! names the mount point. The server binds it before it confines itself; the keeper
//! removes it once the server has exited.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::open::Failure;

/// What the client sends, and the server's answers.
const REQUEST: &[u8] = b"unmount\n";
const DONE: &str = "committed";
/// How long `russet unmount` waits for the mount to go once the server has exited.
const GONE_WITHIN: Duration = Duration::from_secs(30);

/// The directory that holds the control sockets of this user's mounts.
fn runtime_dir() -> PathBuf {
    if nix::unistd::geteuid().is_root() {
        return PathBuf::from("/run/russet");
    }
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", nix::unistd::geteuid())));
    base.join("russet")
}

/// The control socket of the mount on `mountpoint`, a canonical path.
pub fn socket_path(mountpoint: &Path) -> PathBuf {
    let digest = Sha256::digest(mountpoint.as_os_str().as_encoded_bytes());
    let name: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    runtime_dir().join(format!("{name}.sock"))
}

/// Binds the control socket of the mount on `mountpoint`. A socket left by a server
/// that died is replaced; one a live server answers on is an error.
pub fn bind(mountpoint: &Path) -> Result<UnixListener, Failure> {
    let path = socket_path(mountpoint);
    let fail = |what: &str, err: std::io::Error| Failure {
        code: 1,
        message: format!("cannot {what} {}: {err}", path.display()),
    };
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| fail("create the directory of", e))?;
    }
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            return Err(Failure {
                code: 1,
                message: format!(
                    "another russet server already controls {}",
                    mountpoint.display()
                ),
            });
        }
        std::fs::remove_file(&path).map_err(|e| fail("remove the stale", e))?;
    }
    let listener = UnixListener::bind(&path).map_err(|e| fail("bind", e))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| fail("restrict", e))?;
    Ok(listener)
}

/// Serves the control socket: on each request, `unmount` runs (the last commit and the
/// unmount request) and its result is sent back. The connection stays open until the
/// process exits, which is how the client learns that the server has gone.
pub fn serve(listener: UnixListener, unmount: impl Fn() -> Result<(), String>) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut request = [0u8; REQUEST.len()];
        if stream.read_exact(&mut request).is_err() || request != REQUEST {
            continue;
        }
        let answer = match unmount() {
            Ok(()) => format!("{DONE}\n"),
            Err(err) => format!("{err}\n"),
        };
        let _ = stream.write_all(answer.as_bytes());
        // Held until the process exits.
        std::mem::forget(stream);
    }
}

/// `russet unmount <mountpoint>`.
pub fn unmount(mountpoint: &Path) -> ExitCode {
    match run(mountpoint) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("russet: {}", failure.message);
            ExitCode::from(failure.code)
        }
    }
}

fn run(mountpoint: &Path) -> Result<(), Failure> {
    let point = mountpoint
        .canonicalize()
        .map_err(|err| Failure::usage(format!("{}: {err}", mountpoint.display())))?;
    let path = socket_path(&point);
    let mut stream = UnixStream::connect(&path).map_err(|_| {
        Failure::usage(format!(
            "{} is not a read-write russet mount of this user; a read-only one unmounts \
             with `fusermount3 -u {}`",
            point.display(),
            point.display()
        ))
    })?;
    stream.write_all(REQUEST)?;
    let mut reader = BufReader::new(stream);
    let mut answer = String::new();
    reader.read_line(&mut answer)?;
    // The server closes the connection by exiting.
    let mut rest = Vec::new();
    let _ = reader.read_to_end(&mut rest);
    let started = Instant::now();
    while mounted(&point) {
        if started.elapsed() > GONE_WITHIN {
            return Err(Failure {
                code: 1,
                message: format!("{} is still mounted", point.display()),
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    match answer.trim_end() {
        DONE => Ok(()),
        "" => Err(Failure {
            code: 1,
            message: "the server exited without answering".into(),
        }),
        err => Err(Failure {
            code: 1,
            message: format!("unmounted, but the last commit failed: {err}"),
        }),
    }
}

/// Whether a FUSE file system is mounted on `point`.
fn mounted(point: &Path) -> bool {
    let point = super::escape(&point.to_string_lossy());
    std::fs::read_to_string("/proc/self/mountinfo").is_ok_and(|info| {
        info.lines().any(|line| {
            line.split(' ').nth(4) == Some(point.as_str())
                && line
                    .split_once(" - ")
                    .is_some_and(|(_, fs)| fs.starts_with("fuse"))
        })
    })
}
