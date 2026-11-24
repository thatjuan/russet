//! `russet mount`: unlock and open a volume, mount it over FUSE, and serve it until it is
//! unmounted or the server gets `SIGTERM`, `SIGINT` or `SIGHUP`, which unmount first.
//!
//! Everything that can fail with a usage, unlock or format error happens before the
//! mount, so a wrong secret leaves no mount behind. Unless `--foreground` is given, the
//! process forks before any thread starts; the parent waits on a pipe for the child's
//! exit code (0 once the mount is ready) and exits with it.

mod fs;

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use clap::{Args, ValueEnum};
use fuser::{Config, MountOption, Session, SessionACL};
use log::{debug, info, warn};
use nix::sys::signal::{SigSet, Signal};
use nix::unistd::ForkResult;
use russet_core::{CacheSizes, Container, Error, FileDevice, SnapshotSelector, Volume, VolumeInfo};

use crate::open::{
    Failure, Unlock, VolumeArgs, choose_snapshot, choose_volume, given_secret, volume_key,
};
use crate::secret::Secret;

/// Worker threads when `--threads` is not given: one per CPU, at most this many.
const MAX_DEFAULT_THREADS: usize = 16;
/// The mount's read-ahead window in KiB. The kernel starts a FUSE mount at 128 KiB, which
/// keeps one 1 MiB request in flight; 4 MiB keeps four, enough to reach the device's
/// sequential speed (`bench/results/2026-11-23-russet.md`).
const READ_AHEAD_KB: u32 = 4096;

#[derive(Args)]
pub struct MountArgs {
    /// An image file, a block device or a partition.
    device: PathBuf,
    /// An existing directory to mount on.
    mountpoint: PathBuf,
    #[command(flatten)]
    select: VolumeArgs,
    /// Whose uid and gid every file shows: the user who mounted, or the stored ones.
    #[arg(long, value_enum, default_value_t = Owner::Mounter)]
    owner: Owner,
    /// Let other users see the mount (unprivileged users need `user_allow_other` in
    /// /etc/fuse.conf).
    #[arg(long)]
    allow_other: bool,
    /// FUSE worker threads [default: one per CPU, at most 16].
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    threads: Option<u16>,
    /// MiB for the caches of decoded nodes and per-file state, split 4 to 1; the
    /// object-map translation cache scales with it.
    #[arg(long, value_name = "N", default_value_t = CacheSizes::DEFAULT_MB,
          value_parser = clap::value_parser!(u64).range(CacheSizes::MIN_MB..))]
    cache_mb: u64,
    /// Stay in the foreground and log to standard error.
    #[arg(long)]
    foreground: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Owner {
    Mounter,
    Disk,
}

impl From<nix::Error> for Failure {
    fn from(err: nix::Error) -> Failure {
        std::io::Error::from(err).into()
    }
}

pub fn mount(args: MountArgs) -> ExitCode {
    harden();
    let level = if args.foreground { "info" } else { "warn" };
    let level = format!("{level},fuser=error");
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(level)).init();
    // Signals are blocked before any thread starts, so that every thread inherits the
    // mask and only the signal thread sees them.
    let signals = SigSet::from_iter([
        Signal::SIGTERM,
        Signal::SIGINT,
        Signal::SIGHUP,
        Signal::SIGUSR1,
    ]);
    let outcome = signals
        .thread_block()
        .map_err(Failure::from)
        .and_then(|()| prepare(&args))
        .and_then(|prepared| {
            let ready = if args.foreground {
                None
            } else {
                Some(detach()?)
            };
            serve(&args, prepared, ready, signals)
        });
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("russet: {}", failure.message);
            ExitCode::from(failure.code)
        }
    }
}

/// Keeps secrets out of core dumps and away from other processes of the same user.
fn harden() {
    if let Err(err) = nix::sys::prctl::set_dumpable(false) {
        eprintln!("russet: warning: cannot disable core dumps: {err}");
    }
    let _ = nix::sys::resource::setrlimit(nix::sys::resource::Resource::RLIMIT_CORE, 0, 0);
}

/// The open container, the chosen volume and its secret: everything read before the
/// fork, so that a prompt on the terminal happens in the foreground.
struct Prepared {
    device: Arc<FileDevice>,
    container: Arc<Container>,
    volume: VolumeInfo,
    snapshot: Option<SnapshotSelector>,
    unlock: Unlock,
    mountpoint: PathBuf,
}

fn prepare(args: &MountArgs) -> Result<Prepared, Failure> {
    let mountpoint = args.mountpoint.canonicalize().map_err(|err| Failure {
        code: 2,
        message: format!("{}: {err}", args.mountpoint.display()),
    })?;
    let device = FileDevice::open(&args.device).map_err(|err| Failure {
        code: 1,
        message: format!("{}: {err}", args.device.display()),
    })?;
    let device = Arc::new(device);
    let container = Arc::new(Container::open(Arc::clone(&device) as _)?);
    let select = &args.select;
    let volume = choose_volume(&container, select.volume.as_deref())?;
    let snapshot = choose_snapshot(&container, &volume, select.snapshot.as_deref())?;
    let unlock = match given_secret(&select.secret, &volume)? {
        Some(unlock) => unlock,
        None if volume.encrypted => {
            let prompt = format!("Passphrase for {}: ", volume.name);
            Unlock::Passphrase(Secret::prompt(&prompt).map_err(|err| Failure {
                code: 4,
                message: format!("cannot read the secret: {err}"),
            })?)
        }
        None => Unlock::None,
    };
    Ok(Prepared {
        device,
        container,
        volume,
        snapshot,
        unlock,
        mountpoint,
    })
}

/// Forks. The parent waits for the child's exit code on a pipe and exits with it; the
/// child starts a new session and returns the pipe's write end.
fn detach() -> Result<File, Failure> {
    let (read, write) = nix::unistd::pipe()?;
    // SAFETY: no other thread exists yet, so the child inherits a consistent process.
    match unsafe { nix::unistd::fork() }? {
        ForkResult::Parent { .. } => {
            drop(write);
            let mut code = [1u8];
            let got = File::from(read).read(&mut code).unwrap_or(0);
            std::process::exit(if got == 1 { code[0].into() } else { 1 });
        }
        ForkResult::Child => {
            drop(read);
            nix::unistd::setsid()?;
            Ok(File::from(write))
        }
    }
}

/// Unlocks and opens the volume, mounts it, reports readiness on `ready`, and serves
/// requests until the file system is unmounted.
fn serve(
    args: &MountArgs,
    prepared: Prepared,
    ready: Option<File>,
    signals: SigSet,
) -> Result<(), Failure> {
    let device = Arc::clone(&prepared.device);
    let result = open_and_mount(args, prepared);
    let (mut session, volume) = match (result, ready) {
        (Ok(mounted), Some(mut ready)) => {
            ready.write_all(&[0])?;
            drop(ready);
            quiet()?;
            mounted
        }
        (Ok(mounted), None) => mounted,
        (Err(failure), Some(mut ready)) => {
            eprintln!("russet: {}", failure.message);
            let _ = ready.write_all(&[failure.code]);
            std::process::exit(failure.code.into());
        }
        (Err(failure), None) => return Err(failure),
    };
    let mut unmounter = session.unmount_callable();
    let stats = Arc::clone(&volume);
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            loop {
                match signals.wait() {
                    Ok(Signal::SIGUSR1) => {
                        info!(
                            "{} requests served, and {} for extended attributes",
                            fs::REQUESTS.load(Ordering::Relaxed),
                            fs::XATTR_REQUESTS.load(Ordering::Relaxed),
                        );
                        info!("{}", read_stats(&device));
                        info!("caches: {}", stats.cache_stats());
                    }
                    Ok(signal) => {
                        info!("{signal}: unmounting");
                        if let Err(err) = unmounter.unmount() {
                            warn!("cannot unmount: {err}");
                        }
                        return;
                    }
                    Err(err) => {
                        warn!("waiting for signals: {err}");
                        return;
                    }
                }
            }
        })?;
    session.run()?;
    debug!("caches at unmount: {}", volume.cache_stats());
    Ok(())
}

/// The read counters: requests and their average size, and the device reads behind
/// them (metadata included).
fn read_stats(device: &FileDevice) -> String {
    let reads = fs::READS.load(Ordering::Relaxed);
    let bytes = fs::READ_BYTES.load(Ordering::Relaxed);
    let dev = device.stats();
    let per = |n: u64| n as f64 / reads.max(1) as f64;
    format!(
        "{reads} read requests of {:.0} KiB on average; {} device reads of {} MiB, {:.2} per request",
        per(bytes) / 1024.0,
        dev.reads,
        dev.bytes >> 20,
        per(dev.reads),
    )
}

/// Mounts the volume; returns the session and the volume it serves.
fn open_and_mount(
    args: &MountArgs,
    prepared: Prepared,
) -> Result<(Session<fs::RussetFs>, Arc<Volume>), Failure> {
    let Prepared {
        device: _,
        container,
        volume,
        snapshot,
        unlock: secret,
        mountpoint,
    } = prepared;
    let key = volume_key(&container, &volume, secret, args.select.user)?;
    let from_key_file = args.select.secret.key_file.is_some();
    let block_size = container.block_size();
    let sizes = CacheSizes::from_mb(args.cache_mb);
    let opened = Volume::open_sized(container, &volume, key, snapshot.as_ref(), sizes);
    let volume = opened.map_err(|err| match err {
        Error::Corrupt { .. } if from_key_file => Failure {
            code: 4,
            message: format!("the key file does not decrypt the volume ({err})"),
        },
        err => err.into(),
    })?;
    if let Some(notice) = volume.notice() {
        eprintln!("russet: notice: {notice}");
    }
    let owner = match args.owner {
        Owner::Mounter => Some((
            nix::unistd::getuid().as_raw(),
            nix::unistd::getgid().as_raw(),
        )),
        Owner::Disk => None,
    };
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = match args.threads {
        Some(n) => n.into(),
        None => cpus.min(MAX_DEFAULT_THREADS),
    };
    // Compressed chunks decode on this pool while the worker that asked waits, so the
    // two together should not outnumber the CPUs by much; idle pool threads spin.
    let decoders = cpus.saturating_sub(threads).max(cpus / 2).max(1);
    if let Err(err) = rayon::ThreadPoolBuilder::new()
        .num_threads(decoders)
        .build_global()
    {
        debug!("decoding pool: {err}");
    }
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::RO,
        MountOption::NoSuid,
        MountOption::NoDev,
        MountOption::DefaultPermissions,
        MountOption::FSName(args.device.display().to_string()),
        MountOption::Subtype("russet".into()),
    ];
    config.acl = if args.allow_other {
        SessionACL::All
    } else {
        SessionACL::Owner
    };
    config.n_threads = Some(threads);
    config.clone_fd = true;
    let volume = Arc::new(volume);
    let fs = fs::RussetFs::new(Arc::clone(&volume), owner, block_size);
    let session = Session::new(fs, &mountpoint, &config).map_err(|err| Failure {
        code: 1,
        message: format!("cannot mount on {}: {err}", mountpoint.display()),
    })?;
    raise_read_ahead(&mountpoint);
    info!(
        "mounted {} on {} with {threads} threads, {decoders} decoders and {} MiB of caches",
        args.device.display(),
        mountpoint.display(),
        args.cache_mb
    );
    Ok((session, volume))
}

/// Sets the read-ahead window of the mount's backing-device info, which the kernel
/// limits to its default whatever the server negotiates. It must follow the FUSE
/// handshake, which would clamp it again, and it needs root; without root it prints how.
fn raise_read_ahead(mountpoint: &Path) {
    let Some(dev) = std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|info| mount_device(&info, mountpoint))
    else {
        return;
    };
    let path = format!("/sys/class/bdi/{dev}/read_ahead_kb");
    match std::fs::write(&path, READ_AHEAD_KB.to_string()) {
        Ok(()) => debug!("read-ahead {READ_AHEAD_KB} KiB"),
        Err(_) => eprintln!(
            "russet: hint: sequential reads are faster after `echo {READ_AHEAD_KB} | sudo tee {path}`"
        ),
    }
}

/// The `major:minor` of the newest mount on `mountpoint`, from the text of
/// `/proc/self/mountinfo`. It is read there because `stat` on the mount point would wait
/// for this server to answer.
fn mount_device(mountinfo: &str, mountpoint: &Path) -> Option<String> {
    // The mount point is the fifth field, with space, tab, newline and backslash escaped
    // as octal.
    let escaped = mountpoint
        .to_str()?
        .replace('\\', "\\134")
        .replace(' ', "\\040")
        .replace('\t', "\\011")
        .replace('\n', "\\012");
    mountinfo.lines().rev().find_map(|line| {
        let mut fields = line.split(' ');
        let dev = fields.nth(2)?;
        let point = fields.nth(1)?;
        (point == escaped).then(|| dev.to_owned())
    })
}

/// Detaches a background server from the terminal and from the directory it started in.
fn quiet() -> Result<(), Failure> {
    nix::unistd::chdir("/")?;
    let null = File::options().read(true).write(true).open("/dev/null")?;
    nix::unistd::dup2_stdin(&null)?;
    nix::unistd::dup2_stdout(&null)?;
    nix::unistd::dup2_stderr(&null)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_mount_on_a_point_gives_the_device() {
        let info = "\
22 1 259:2 / / rw - ext4 /dev/md0 rw
40 22 0:61 / /mnt/a\\040b rw - fuse.russet x ro
41 22 0:62 / /mnt/a\\040b rw - fuse.russet y ro
";
        let point = Path::new("/mnt/a b");
        assert_eq!(mount_device(info, point).as_deref(), Some("0:62"));
        assert_eq!(mount_device(info, Path::new("/mnt")), None);
    }
}
