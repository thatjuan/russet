//! The keeper: an unconfined process that removes the mount for the confined server.
//!
//! A sandboxed server cannot unmount: as root it has no `CAP_SYS_ADMIN`, and without
//! root `fusermount3` is a setuid program that `no_new_privs` and Landlock keep it from
//! running. So `split` forks before anything is unlocked or mounted, and the parent
//! stays behind holding nothing but the mount point. It unmounts, lazily as
//! `fusermount3 -u -z` does, when the server asks over a pipe (the server got
//! `SIGTERM`, `SIGINT` or `SIGHUP`), when the keeper gets one of those itself, and when
//! the server dies and leaves its mount behind. It passes `SIGUSR1` on to the server,
//! and exits with the server's exit code once the server has gone.
//!
//! The keeper can outlive its server by a moment: a server that held gigabytes of
//! cache takes a while to be reaped. By then `russet unmount` has returned, and a new
//! mount of the same image may be on the same mount point, so the keeper's last steps
//! touch only what its own server left: a mount whose connection is dead, and a control
//! socket no server answers on.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;

use log::warn;
use nix::errno::Errno;
use nix::fcntl::OFlag;
use nix::mount::MntFlags;
use nix::poll::{PollFd, PollFlags, PollTimeout};
use nix::sys::signal::{SigSet, Signal, kill};
use nix::sys::signalfd::SignalFd;
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid};

use crate::open::Failure;

/// The server's end of the pipe to the keeper.
pub struct Keeper(File);

impl Keeper {
    /// Asks the keeper to unmount; the server's session then ends once the kernel lets
    /// go of the mount.
    pub fn unmount(&mut self) {
        if let Err(err) = self.0.write_all(b"u") {
            warn!("cannot ask for the unmount: {err}");
        }
    }
}

/// Forks. The child, which becomes the server, gets `held` back with its end of the
/// pipe. The parent drops `held` and keeps `mountpoint` and the mount's `source` until
/// the server exits, then
/// exits with its code; when `detached`, it first lets go of the terminal and the
/// working directory. `signals` must already be blocked.
pub fn split<T>(
    mountpoint: &Path,
    source: &str,
    detached: bool,
    signals: SigSet,
    held: T,
) -> Result<(T, Keeper), Failure> {
    let (read, write) = nix::unistd::pipe2(OFlag::O_CLOEXEC)?;
    // SAFETY: no other thread exists yet, so the child inherits a consistent process.
    match unsafe { nix::unistd::fork() }? {
        ForkResult::Child => {
            drop(read);
            Ok((held, Keeper(File::from(write))))
        }
        ForkResult::Parent { child } => {
            drop(write);
            // The device, the container and any secret are the server's alone.
            drop(held);
            if detached {
                let _ = super::dev_null().and_then(|null| super::quiet(&null));
            }
            let code = keep(mountpoint, source, child, File::from(read), signals);
            std::process::exit(code);
        }
    }
}

/// The keeper's loop; returns the server's exit code.
fn keep(mountpoint: &Path, source: &str, server: Pid, mut requests: File, signals: SigSet) -> i32 {
    let signal_fd = match SignalFd::new(&signals) {
        Ok(fd) => Some(fd),
        Err(err) => {
            warn!("keeper: cannot watch signals: {err}");
            None
        }
    };
    loop {
        let mut fds = vec![PollFd::new(requests.as_fd(), PollFlags::POLLIN)];
        if let Some(fd) = &signal_fd {
            fds.push(PollFd::new(fd.as_fd(), PollFlags::POLLIN));
        }
        match nix::poll::poll(&mut fds, PollTimeout::NONE) {
            Ok(_) | Err(Errno::EINTR) => {}
            Err(err) => {
                warn!("keeper: {err}");
                break;
            }
        }
        let ready = |fd: &PollFd| fd.revents().is_some_and(|r| !r.is_empty());
        let request = ready(&fds[0]);
        let signal = fds.get(1).is_some_and(ready);
        drop(fds);
        if signal {
            let got = signal_fd
                .as_ref()
                .and_then(|fd| fd.read_signal().ok().flatten());
            if let Some(Ok(sig)) = got.map(|info| Signal::try_from(info.ssi_signo as i32)) {
                // Before the mount exists the server has the signal blocked and acts on
                // it, by asking for the unmount, once it serves.
                if sig == Signal::SIGUSR1 || !unmount(mountpoint, source) {
                    let _ = kill(server, sig);
                }
            }
        }
        if request {
            let mut byte = [0u8];
            match requests.read(&mut byte) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    unmount(mountpoint, source);
                }
            }
        }
    }
    // The pipe closes when the server exits. A server that died serving leaves a mount
    // whose every request fails; remove it, and only it.
    let code = loop {
        match waitpid(server, None) {
            Ok(WaitStatus::Exited(_, code)) => break code,
            Ok(WaitStatus::Signaled(..)) => break 1,
            Ok(_) | Err(Errno::EINTR) => {}
            Err(_) => break 1,
        }
    };
    if abandoned(mountpoint) {
        unmount(mountpoint, source);
    }
    // A read-write server's control socket, which the confined server cannot remove.
    let socket = super::control::socket_path(mountpoint);
    if UnixStream::connect(&socket).is_err() {
        let _ = std::fs::remove_file(socket);
    }
    code
}

/// Whether the FUSE mount on `mountpoint` has lost its server: the kernel then answers
/// every request, `stat` of the root included, with `ENOTCONN`.
fn abandoned(mountpoint: &Path) -> bool {
    std::fs::metadata(mountpoint).is_err_and(|e| e.raw_os_error() == Some(Errno::ENOTCONN as i32))
}

/// Lazily unmounts the russet mount on `mountpoint`, if there is one; returns whether
/// there was.
fn unmount(mountpoint: &Path, source: &str) -> bool {
    let mounted = std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|info| super::russet_mount(&info, mountpoint, source))
        .is_some();
    if !mounted {
        return false;
    }
    match nix::mount::umount2(mountpoint, MntFlags::MNT_DETACH) {
        Ok(()) => {}
        // Only root may call umount2; everyone else goes through the setuid helper.
        Err(Errno::EPERM) => {
            let done = Command::new("fusermount3")
                .args(["-u", "-q", "-z", "--"])
                .arg(mountpoint)
                .status();
            if !done.is_ok_and(|status| status.success()) {
                warn!(
                    "keeper: fusermount3 could not unmount {}",
                    mountpoint.display()
                );
            }
        }
        Err(err) => warn!("keeper: cannot unmount {}: {err}", mountpoint.display()),
    }
    true
}
