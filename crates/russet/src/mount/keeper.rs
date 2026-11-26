//! The keeper: an unconfined process that removes the mount for the confined server.
//!
//! A sandboxed server cannot unmount: as root it has no `CAP_SYS_ADMIN`, and without
//! root `fusermount3` is a setuid program that `no_new_privs` and Landlock keep it from
//! running. So `split` forks before anything is unlocked or mounted. The parent
//! makes a block-device mount on request, then drops its copy of the FUSE descriptor.
//! It unmounts, lazily as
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
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;

use log::warn;
use nix::errno::Errno;
use nix::mount::{MntFlags, MsFlags};
use nix::poll::{PollFd, PollFlags, PollTimeout};
use nix::sys::signal::{SigSet, Signal, kill};
use nix::sys::signalfd::SignalFd;
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid};

use crate::open::Failure;

/// A device mount uses a FUSE descriptor inherited by both processes. Only the keeper
/// makes the mount, and only the server uses the descriptor afterwards.
#[derive(Clone, Copy)]
pub struct BlockMount<'a> {
    pub(super) source: &'a super::BlockSource,
    pub allow_other: bool,
}

/// The server's connection to the keeper.
pub struct Keeper {
    requests: UnixStream,
    fuse: Option<File>,
}

impl Keeper {
    /// Asks the keeper to mount the block device, then takes the session descriptor.
    pub fn mount_block(&mut self, writable: bool) -> io::Result<Option<OwnedFd>> {
        let Some(fuse) = self.fuse.take() else {
            return Ok(None);
        };
        self.requests
            .write_all(if writable { b"w" } else { b"r" })?;
        let mut status = [0; size_of::<i32>()];
        self.requests.read_exact(&mut status)?;
        match i32::from_ne_bytes(status) {
            0 => Ok(Some(fuse.into())),
            errno => Err(io::Error::from_raw_os_error(errno)),
        }
    }

    /// Asks the keeper to unmount; the server's session then ends once the kernel lets
    /// go of the mount.
    pub fn unmount(&mut self) {
        if let Err(err) = self.requests.write_all(b"u") {
            warn!("cannot ask for the unmount: {err}");
        }
    }
}

/// Forks. The child, which becomes the server, gets `held` back with its end of the
/// socket. The parent drops `held` and keeps `mountpoint` and the mount's `source`
/// until the server exits, then
/// exits with its code; when `detached`, it first lets go of the terminal and the
/// working directory. `signals` must already be blocked.
pub fn split<T>(
    mountpoint: &Path,
    source: &str,
    block_mount: Option<BlockMount<'_>>,
    detached: bool,
    signals: SigSet,
    held: T,
) -> Result<(T, Keeper), Failure> {
    let fuse = block_mount
        .map(|_| File::options().read(true).write(true).open("/dev/fuse"))
        .transpose()?;
    let (parent, child_socket) = UnixStream::pair()?;
    // SAFETY: no other thread exists yet, so the child inherits a consistent process.
    match unsafe { nix::unistd::fork() }? {
        ForkResult::Child => {
            drop(parent);
            Ok((
                held,
                Keeper {
                    requests: child_socket,
                    fuse,
                },
            ))
        }
        ForkResult::Parent { child } => {
            drop(child_socket);
            // The device, the container and any secret are the server's alone.
            drop(held);
            if detached {
                let _ = super::dev_null().and_then(|null| super::quiet(&null, false));
            }
            let code = keep(
                mountpoint,
                source,
                child,
                parent,
                signals,
                block_mount.zip(fuse),
            );
            std::process::exit(code);
        }
    }
}

/// The keeper's loop; returns the server's exit code.
fn keep(
    mountpoint: &Path,
    source: &str,
    server: Pid,
    mut requests: UnixStream,
    signals: SigSet,
    mut block_mount: Option<(BlockMount<'_>, File)>,
) -> i32 {
    let is_block_mount = block_mount.is_some();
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
                if sig == Signal::SIGUSR1 || is_block_mount || !unmount(mountpoint, source) {
                    let _ = kill(server, sig);
                }
            }
        }
        if request {
            let mut byte = [0u8];
            match requests.read(&mut byte) {
                Ok(0) | Err(_) => break,
                Ok(_) if byte[0] == b'u' => {
                    unmount(mountpoint, source);
                }
                Ok(_) => {
                    let status = match (byte[0], block_mount.take()) {
                        (mode @ (b'r' | b'w'), Some((block, fuse))) => {
                            mount_block(block, fuse, mountpoint, mode == b'w')
                                .err()
                                .map_or(0, |err| err as i32)
                        }
                        _ => Errno::EINVAL as i32,
                    };
                    let _ = requests.write_all(&status.to_ne_bytes());
                }
            }
        }
    }
    // The socket closes when the server exits. A server that died serving leaves a mount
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

/// Mounts with the same permissions as an image mount. The kernel owns the exclusive
/// hold and waits for the server's FUSE_DESTROY reply before releasing it.
fn mount_block(block: BlockMount<'_>, fuse: File, point: &Path, writable: bool) -> nix::Result<()> {
    let root_mode = nix::sys::stat::stat(point)?.st_mode;
    let mut options = format!(
        "fd={},rootmode={root_mode:o},user_id={},group_id={},default_permissions,blksize=4096",
        fuse.as_raw_fd(),
        nix::unistd::geteuid(),
        nix::unistd::getegid()
    );
    if block.allow_other {
        options.push_str(",allow_other");
    }
    let mut flags = MsFlags::MS_NOSUID | MsFlags::MS_NODEV;
    if !writable {
        flags |= MsFlags::MS_RDONLY;
    }
    // The kernel needs a different exclusive hold for fuseblk. Probe immediately
    // before the mount, then let mount(2) acquire its own claim before any writes.
    if writable {
        drop(
            crate::writable::claim_block(&block.source.path, block.source.dev).map_err(|err| {
                if err.kind() == io::ErrorKind::ResourceBusy {
                    Errno::EBUSY
                } else {
                    err.raw_os_error().map_or(Errno::EIO, Errno::from_raw)
                }
            })?,
        );
    }
    nix::mount::mount(
        Some(block.source.path.as_path()),
        point,
        Some("fuseblk.russet"),
        flags,
        Some(options.as_str()),
    )?;

    // An existing fuseblk superblock can be reused by mount(2). That would leave
    // our FUSE fd unattached, so refuse the mount even if the requested device matched.
    let mut poll = [PollFd::new(fuse.as_fd(), PollFlags::POLLOUT)];
    let attached = nix::poll::poll(&mut poll, PollTimeout::ZERO).is_ok()
        && poll[0]
            .revents()
            .is_some_and(|events| events.contains(PollFlags::POLLOUT));
    let expected = crate::writable::device_number(block.source.dev);
    let mounted = std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|info| super::russet_mount(&info, point, &block.source.path.to_string_lossy()));
    if !attached || mounted.as_deref() != Some(expected.as_str()) {
        let _ = nix::mount::umount2(point, MntFlags::MNT_DETACH);
        return Err(Errno::EBUSY);
    }
    Ok(())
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
