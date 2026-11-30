//! `russet mount`: unlock and open a volume, mount it over FUSE, and serve it until it is
//! unmounted or the server gets `SIGTERM`, `SIGINT` or `SIGHUP`, which unmount first.
//!
//! Everything that can fail with a usage, unlock or format error happens before the
//! mount, so a wrong secret leaves no mount behind. Unless `--foreground` is given, the
//! process forks before any thread starts; the parent waits on a pipe for the child's
//! exit code (0 once the mount is ready) and exits with it. The process that serves
//! forks once more, so that an unconfined keeper (`keeper.rs`) can unmount for it, and
//! confines itself (`sandbox.rs`) between making the mount and serving the first request.

mod control;
mod fs;
mod keeper;
mod sandbox;
mod writer;

use std::fs::File;
use std::io::{IsTerminal, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use clap::{Args, ValueEnum};
use fuser::{Config, MountOption, Session, SessionACL};
use log::{debug, error, info, warn};
use nix::sys::signal::{SigSet, Signal};
use nix::unistd::ForkResult;
use russet_core::device::ReadWrite as Writable;
use russet_core::{
    CacheSizes, Container, Error, FileDevice, SnapshotSelector, Volume, VolumeInfo, VolumeKey,
};
use russet_write::commit::{DeviceJournal, rollback_path};
use russet_write::eligibility::{Access, Refusal, Target};

use crate::open::{
    Failure, Unlock, VolumeArgs, choose_snapshot, choose_volume, given_secret, volume_key,
};
use crate::secret::Secret;
use writer::{Rollback, Writer};

pub use control::unmount;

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
    /// Keep the capabilities and skip the Landlock rules once mounted, for debugging.
    #[arg(long)]
    no_sandbox: bool,
    /// Ask for a writable mount. A volume that may not be written is mounted read-only
    /// and the reasons printed; with `=require` the command fails with exit code 6
    /// instead.
    #[arg(long, value_enum, value_name = "require", num_args = 0..=1,
          require_equals = true, default_missing_value = "prefer", conflicts_with_all = ["snapshot", "recover_block0"])]
    read_write: Option<ReadWrite>,
    /// Acknowledge that a backup exists before writing to a block device.
    #[arg(long)]
    i_have_a_backup: bool,
    /// Supply the exact volume name for device writes without a terminal prompt.
    #[arg(long, value_name = "VOLUME", require_equals = true)]
    yes_i_typed_it: Option<String>,
    /// Write to a volume last written by a macOS release russet has not been tested
    /// against. For testing by hand: such a volume could be damaged.
    #[arg(long, requires = "read_write")]
    allow_untested_macos: bool,
}

/// What `--read-write` does when the volume may not be written.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ReadWrite {
    /// Mount read-only and say why.
    Prefer,
    /// Fail with exit code 6.
    Require,
}

/// The exit code of `--read-write=require` when the mount would be read-only.
const NOT_WRITABLE: u8 = 6;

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
            let point = prepared.mountpoint.clone();
            let block = prepared.block.clone();
            let source = source(&args, block.as_ref());
            let ((prepared, ready), keeper) = keeper::split(
                &point,
                &source,
                block.as_ref().map(|source| keeper::BlockMount {
                    source,
                    allow_other: args.allow_other,
                }),
                !args.foreground,
                signals,
                (prepared, ready),
            )?;
            serve(&args, prepared, ready, keeper, signals)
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
    /// Root mounts of block devices let the kernel hold the device.
    block: Option<BlockSource>,
    target: Target,
    /// The requested write target, or why it could not be held.
    hold: Result<Option<WriteTarget>, Access>,
}

#[derive(Clone)]
struct BlockSource {
    path: PathBuf,
    dev: u64,
}

enum WriteTarget {
    Image(Arc<FileDevice<Writable>>),
    Block,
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
    let metadata = device.metadata()?;
    let device = Arc::new(device);
    let target = crate::writable::target(&metadata);
    let block = (nix::unistd::geteuid().is_root() && target == Target::LinuxBlockDevice)
        .then(|| std::path::absolute(&args.device))
        .transpose()?
        .map(|path| BlockSource {
            path,
            dev: metadata.rdev(),
        });
    let image_hold = if args.read_write.is_some() && target == Target::ImageFile {
        crate::writable::hold_image(&args.device)
            .map(|file| Some(WriteTarget::Image(Arc::new(file))))
    } else {
        Ok(None)
    };
    let container = Arc::new(crate::open::open_container(
        device.clone(),
        args.select.recover_block0,
    )?);
    let select = &args.select;
    let volume = choose_volume(&container, select.volume.as_deref())?;
    let snapshot = choose_snapshot(&container, &volume, select.snapshot.as_deref())?;
    let hold = if target == Target::LinuxBlockDevice {
        if args.read_write.is_none() {
            eprintln!(
                "russet: mounting the block device read-only. Writing requires root, --read-write and --i-have-a-backup"
            );
            Ok(None)
        } else {
            admit_block(args, block.as_ref(), &volume.name).map(Some)
        }
    } else {
        image_hold
    };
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
        block,
        target,
        hold,
    })
}

fn admit_block(
    args: &MountArgs,
    block: Option<&BlockSource>,
    name: &str,
) -> Result<WriteTarget, Access> {
    let Some(block) = block else {
        return Err(Access::Denied(
            "writing to block devices requires root".into(),
        ));
    };
    if !args.i_have_a_backup {
        return Err(Access::Denied(
            "writing to block devices requires --i-have-a-backup".into(),
        ));
    }
    let access = crate::writable::probe_block(&block.path, block.dev);
    if access != Access::Exclusive {
        return Err(access);
    }
    eprintln!(
        "russet: warning: APFS write support is new. A defect could damage this volume. Make sure you have a backup."
    );
    let mismatch = || {
        Access::Denied(format!(
            "the acknowledgement must match the volume name {name:?}"
        ))
    };
    if let Some(typed) = &args.yes_i_typed_it {
        if typed != name {
            return Err(mismatch());
        }
    } else if std::io::stdin().is_terminal() {
        eprint!("russet: type the volume name {name:?} to confirm: ");
        let mut typed = String::new();
        std::io::stdin()
            .read_line(&mut typed)
            .map_err(crate::writable::refused_access)?;
        if typed.strip_suffix('\n').unwrap_or(&typed) != name {
            return Err(mismatch());
        }
    } else {
        return Err(Access::Denied(
            "use --yes-i-typed-it=<volume name> when stdin is not a terminal".into(),
        ));
    }
    Ok(WriteTarget::Block)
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

/// Unlocks and opens the volume, mounts it, confines the process, reports readiness on
/// `ready`, and serves requests until the file system is unmounted.
fn serve(
    args: &MountArgs,
    prepared: Prepared,
    ready: Option<File>,
    mut keeper: keeper::Keeper,
    signals: SigSet,
) -> Result<(), Failure> {
    let device = Arc::clone(&prepared.device);
    let result = decoding_pool(args)
        .and_then(|decoders| open_and_mount(args, prepared, decoders, &mut keeper))
        .and_then(|mounted| {
            // Opened now: a confined server cannot open it later.
            let null = ready.is_some().then(dev_null).transpose()?;
            sandbox::confine(!args.no_sandbox).map_err(|err| Failure {
                code: 1,
                message: format!("cannot confine the server: {err}"),
            })?;
            Ok((mounted, null))
        });
    let Mounted {
        session,
        volume,
        writer,
    } = match (result, ready) {
        (Ok((mounted, null)), Some(mut ready)) => {
            ready.write_all(&[0])?;
            drop(ready);
            if let Some(null) = null {
                quiet(
                    &null,
                    mounted
                        .writer
                        .as_ref()
                        .is_some_and(|(writer, _)| writer.keep_stderr()),
                )?;
            }
            mounted
        }
        (Ok((mounted, _)), None) => mounted,
        (Err(failure), Some(mut ready)) => {
            eprintln!("russet: {}", failure.message);
            let _ = ready.write_all(&[failure.code]);
            std::process::exit(failure.code.into());
        }
        (Err(failure), None) => return Err(failure),
    };
    let (writer, listener) = writer.unzip();
    let keeper = Arc::new(Mutex::new(keeper));
    // The last commit and block 0, then the unmount, which ends the session.
    let finish = {
        let (writer, keeper) = (writer.clone(), Arc::clone(&keeper));
        move || {
            let committed = writer.as_ref().map_or(Ok(()), |w| w.close());
            if let Ok(mut keeper) = keeper.lock() {
                keeper.unmount();
            }
            committed
        }
    };
    if let (Some(writer), Some(listener)) = (&writer, listener) {
        let ticking = Arc::clone(writer);
        std::thread::Builder::new()
            .name("commits".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(writer::TICK);
                    ticking.tick();
                    if ticking.io_failed() {
                        let _ = ticking.close();
                        // Closing /dev/fuse aborts pending requests and the keeper
                        // removes the dead mount, even if clients hold open files.
                        std::process::exit(1);
                    }
                }
            })?;
        let finish = finish.clone();
        std::thread::Builder::new()
            .name("control".into())
            .spawn(move || control::serve(listener, finish))?;
    }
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
                        log_write_room_retries("");
                    }
                    Ok(signal) => {
                        info!("{signal}: unmounting");
                        if let Err(err) = finish() {
                            warn!("the last commit failed: {err}");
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
    let served = session.run();
    debug!("caches at unmount: {}", volume.cache_stats());
    if let Some(writer) = writer {
        log_write_room_retries(" at unmount");
        writer.close().map_err(|err| Failure {
            code: 1,
            message: format!("the last commit failed: {err}"),
        })?;
    }
    served.map_err(Failure::from)
}

fn log_write_room_retries(when: &str) {
    info!(
        "write room retries{when}: {}",
        writer::WRITE_ROOM_RETRIES.load(Ordering::Relaxed)
    );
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

/// The uid and gid of the user who mounted. Under `sudo` that is the user who ran it,
/// from `SUDO_UID` and `SUDO_GID`: files owned by root with a Mac's permission bits
/// would shut that user out of every directory the Mac kept private to its owner.
fn mounter() -> (u32, u32) {
    let sudo = |name: &str| std::env::var(name).ok()?.parse::<u32>().ok();
    match (
        nix::unistd::geteuid().is_root(),
        sudo("SUDO_UID"),
        sudo("SUDO_GID"),
    ) {
        (true, Some(uid), Some(gid)) => (uid, gid),
        _ => (
            nix::unistd::getuid().as_raw(),
            nix::unistd::getgid().as_raw(),
        ),
    }
}

/// A block mount's source is absolute because the keeper changes directory.
fn source(args: &MountArgs, block: Option<&BlockSource>) -> String {
    block
        .map_or(args.device.as_path(), |b| &b.path)
        .display()
        .to_string()
}

/// Starts the global pool that decodes compressed chunks, before the unlock, which uses
/// it too; each of its threads confines itself as it starts. Returns its size.
fn decoding_pool(args: &MountArgs) -> Result<usize, Failure> {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    // Compressed chunks decode on this pool while the worker that asked waits, so the
    // two together should not outnumber the CPUs by much; idle pool threads spin.
    let decoders = cpus.saturating_sub(threads(args)).max(cpus / 2).max(1);
    let full = !args.no_sandbox;
    rayon::ThreadPoolBuilder::new()
        .num_threads(decoders)
        .start_handler(move |_| {
            if let Err(err) = sandbox::confine(full) {
                error!("cannot confine a decoding thread: {err}");
            }
        })
        .build_global()
        .map_err(|err| Failure {
            code: 1,
            message: format!("cannot start the decoding threads: {err}"),
        })?;
    Ok(decoders)
}

/// The FUSE worker threads: `--threads`, or one per CPU up to a limit.
fn threads(args: &MountArgs) -> usize {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    match args.threads {
        Some(n) => n.into(),
        None => cpus.min(MAX_DEFAULT_THREADS),
    }
}

/// A mounted volume: the FUSE session, the volume it reads, and on a read-write mount
/// the writer with its control socket.
struct Mounted {
    session: Session<fs::RussetFs>,
    volume: Arc<Volume>,
    writer: Option<(Arc<Writer>, UnixListener)>,
}

/// Mounts the volume, read-write when `--read-write` is given and the volume may be
/// written.
fn open_and_mount(
    args: &MountArgs,
    prepared: Prepared,
    decoders: usize,
    keeper: &mut keeper::Keeper,
) -> Result<Mounted, Failure> {
    let Prepared {
        device: _,
        container,
        volume,
        snapshot,
        unlock: secret,
        mountpoint,
        block,
        target,
        hold,
    } = prepared;
    let key = volume_key(&container, &volume, secret, args.select.user)?;
    let held = match args.read_write {
        Some(mode) => read_write(
            mode,
            args.allow_untested_macos,
            &container,
            &volume,
            key.as_ref(),
            target,
            hold,
        )?,
        None => None,
    };
    let from_key_file = args.select.secret.key_file.is_some();
    let block_size = container.block_size();
    let sizes = CacheSizes::from_mb(args.cache_mb);
    let store_owner = matches!(args.owner, Owner::Disk);
    let mount_error = |err: std::io::Error| Failure {
        code: 1,
        message: format!("cannot mount on {}: {err}", mountpoint.display()),
    };
    let mut block_fd = None;
    let writer = match held {
        Some(target) => {
            let key = key.as_ref().map(|k| VolumeKey::from_bytes(*k.bytes()));
            let writer = match target {
                WriteTarget::Image(device) => Writer::new(
                    device,
                    Rollback::Image(rollback_path(&args.device)),
                    key,
                    sizes,
                    !args.foreground,
                    store_owner,
                )
                .map_err(|err| Failure {
                    code: 1,
                    message: format!("cannot open {} for writing: {err}", args.device.display()),
                })?,
                WriteTarget::Block => {
                    let block = block
                        .as_ref()
                        .ok_or_else(|| std::io::Error::other("no block device to mount"))?;
                    let fd = keeper
                        .mount_block(true)
                        .map_err(mount_error)?
                        .ok_or_else(|| {
                            std::io::Error::other("the kernel did not claim the block device")
                        })?;
                    block_fd = Some(fd);
                    start_block_writer(block, &container, &volume, key, sizes, args)?
                }
            };
            Some(Arc::new(writer))
        }
        None => None,
    };
    let volume = match &writer {
        Some(writer) => writer.reader(),
        None => {
            let opened = Volume::open_sized(container, &volume, key, snapshot.as_ref(), sizes);
            Arc::new(opened.map_err(|err| match err {
                Error::Corrupt { .. } if from_key_file => Failure {
                    code: 4,
                    message: format!("the key file does not decrypt the volume ({err})"),
                },
                err => err.into(),
            })?)
        }
    };
    if let Some(notice) = volume.notice() {
        eprintln!("russet: notice: {notice}");
    }
    let owner = match args.owner {
        Owner::Mounter => Some(mounter()),
        Owner::Disk => None,
    };
    let threads = threads(args);
    let mut config = Config::default();
    config.mount_options = vec![
        if writer.is_some() {
            MountOption::RW
        } else {
            MountOption::RO
        },
        MountOption::NoSuid,
        MountOption::NoDev,
        MountOption::DefaultPermissions,
        MountOption::FSName(source(args, block.as_ref())),
        MountOption::Subtype("russet".into()),
    ];
    config.acl = if args.allow_other {
        SessionACL::All
    } else {
        SessionACL::Owner
    };
    config.n_threads = Some(threads);
    // The workers share one descriptor: cloning it opens /dev/fuse again, which fuser
    // does as the session starts, after the process is confined.
    config.clone_fd = false;
    // Bound before confinement: a confined server cannot create it.
    let listener = writer
        .as_ref()
        .map(|_| control::bind(&mountpoint))
        .transpose()?;
    let fs = fs::RussetFs::new(Arc::clone(&volume), writer.clone(), owner, block_size);
    if block_fd.is_none() {
        block_fd = keeper.mount_block(false).map_err(mount_error)?;
    }
    let session = match block_fd {
        Some(fd) => Session::from_fd(fs, fd, config.acl, config),
        None => Session::new(fs, &mountpoint, &config),
    }
    .map_err(mount_error)?;
    if let Some(writer) = &writer {
        writer.set_notifier(session.notifier());
    }
    raise_read_ahead(&mountpoint, &source(args, block.as_ref()), block.is_some());
    if writer.is_some() {
        if block.is_some() {
            eprintln!(
                "russet: mounted read-write. Run `umount {}` and wait for it to return before unplugging",
                mountpoint.display()
            );
        } else {
            eprintln!(
                "russet: mounted read-write. A plain umount of this mount does not wait for \
                 the last commit; `russet unmount {}` does",
                mountpoint.display()
            );
        }
    }
    info!(
        "mounted {} on {} with {threads} threads, {decoders} decoders and {} MiB of caches",
        args.device.display(),
        mountpoint.display(),
        args.cache_mb
    );
    Ok(Mounted {
        session,
        volume,
        writer: writer.zip(listener),
    })
}

/// Rechecks the volume through the write descriptor after `fuseblk` took over the
/// exclusive claim. A competing mount in the handoff must not change what we write.
fn start_block_writer(
    block: &BlockSource,
    before: &Container,
    volume: &VolumeInfo,
    key: Option<VolumeKey>,
    sizes: CacheSizes,
    args: &MountArgs,
) -> Result<Writer, Failure> {
    let fail = |err: String| Failure {
        code: 1,
        message: format!(
            "cannot open {} for writing after the fuseblk claim: {err}",
            block.path.display()
        ),
    };
    let device = Arc::new(
        FileDevice::open_mounted_block_rw(&block.path, block.dev)
            .map_err(|err| fail(err.to_string()))?,
    );
    let container = Container::open(device.clone())?;
    let current = container.find_volume(&russet_core::VolumeSelector::Index(volume.index))?;
    if before.uuid() != container.uuid()
        || before.superblock().header.checksum != container.superblock().header.checksum
        || volume.uuid != current.uuid
        || volume.name != current.name
    {
        return Err(fail(
            "the checkpoint changed while taking the device hold; retry the mount".into(),
        ));
    }
    crate::writable::judge(
        &container,
        &current,
        key.as_ref(),
        Target::LinuxBlockDevice,
        Access::Exclusive,
        args.allow_untested_macos,
    )
    .map_err(|refusals| fail(crate::writable::reasons(&refusals)))?;
    for warning in crate::writable::block_warnings(block.dev) {
        eprintln!("russet: warning: {warning}");
    }
    let journal = DeviceJournal::open(&container.uuid()).map_err(|err| fail(err.to_string()))?;
    let path = journal.path().to_owned();
    let writer = Writer::new(
        device,
        Rollback::Block(journal),
        key,
        sizes,
        !args.foreground,
        matches!(args.owner, Owner::Disk),
    )
    .map_err(fail)?;
    eprintln!("russet: rollback file: {}", path.display());
    Ok(writer)
}

/// Decides whether the volume may be written, for `--read-write`, and returns the held
/// device when it may. A refused volume is mounted read-only with every reason
/// printed, or with `require` the mount fails with exit code 6. `allow` is
/// `--allow-untested-macos`.
fn read_write(
    mode: ReadWrite,
    allow: bool,
    container: &Container,
    volume: &VolumeInfo,
    key: Option<&russet_core::VolumeKey>,
    target: Target,
    hold: Result<Option<WriteTarget>, Access>,
) -> Result<Option<WriteTarget>, Failure> {
    let access = hold.as_ref().err().cloned().unwrap_or(Access::Exclusive);
    let judge =
        |allow| crate::writable::judge(container, volume, key, target, access.clone(), allow);
    let mut judged = judge(false);
    if allow && let Err(refusals) = &judged {
        for refusal in refusals {
            if matches!(refusal, Refusal::UntestedWriter(_)) {
                eprintln!("russet: warning: --allow-untested-macos accepts a volume {refusal}");
            }
        }
        judged = judge(true);
    }
    let reasons: Vec<String> = match (judged, hold) {
        (Ok(_eligible), Ok(Some(device))) => return Ok(Some(device)),
        (Ok(_), _) => vec!["the device could not be held for writing".to_owned()],
        (Err(refusals), _) => refusals.iter().map(ToString::to_string).collect(),
    };
    if mode == ReadWrite::Require {
        return Err(Failure {
            code: NOT_WRITABLE,
            message: format!(
                "volume {:?} cannot be mounted read-write: {}",
                volume.name,
                reasons.join("; ")
            ),
        });
    }
    eprintln!(
        "russet: mounting volume {:?} read-only, because:",
        volume.name
    );
    for reason in reasons {
        eprintln!("russet:   {reason}");
    }
    Ok(None)
}

/// Sets the read-ahead window of the mount's backing-device info, which the kernel
/// limits to its default whatever the server negotiates. It must follow the FUSE
/// handshake, which would clamp it again, and it needs root; without root it prints how.
fn raise_read_ahead(mountpoint: &Path, source: &str, fuseblk: bool) {
    let Some(dev) = std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|info| russet_mount(&info, mountpoint, source))
    else {
        return;
    };
    // A fuseblk mount has a private BDI distinct from the actual block device's.
    let suffix = if fuseblk { "-fuseblk" } else { "" };
    let path = format!("/sys/class/bdi/{dev}{suffix}/read_ahead_kb");
    match std::fs::write(&path, READ_AHEAD_KB.to_string()) {
        Ok(()) => debug!("read-ahead {READ_AHEAD_KB} KiB"),
        Err(_) => eprintln!(
            "russet: hint: sequential reads are faster after `echo {READ_AHEAD_KB} | sudo tee {path}`"
        ),
    }
}

/// The `major:minor` of the newest mount on `mountpoint`, from the text of
/// `/proc/self/mountinfo`, if it is a FUSE mount of `source`, the device russet names
/// as the mount's source. It is read there because `stat` on the mount point would wait
/// for this server to answer.
fn russet_mount(mountinfo: &str, mountpoint: &Path, source: &str) -> Option<String> {
    let point = escape(mountpoint.to_str()?);
    let newest = mountinfo
        .lines()
        .rev()
        .find(|line| line.split(' ').nth(4) == Some(point.as_str()))?;
    // Block devices mounted by the keeper have the russet subtype. Plain mounts
    // made by fuser are `fuse` as root or `fuse.russet` through fusermount3.
    let (mount, fs) = newest.split_once(" - ")?;
    let dev = mount.split(' ').nth(2)?;
    let mut fs = fs.split(' ');
    let fuse = matches!(fs.next(), Some("fuse" | "fuse.russet" | "fuseblk.russet"));
    (fuse && fs.next() == Some(escape(source).as_str())).then(|| dev.to_owned())
}

/// A path as mountinfo writes it, with space, tab, newline and backslash in octal.
fn escape(path: &str) -> String {
    path.replace('\\', "\\134")
        .replace(' ', "\\040")
        .replace('\t', "\\011")
        .replace('\n', "\\012")
}

fn dev_null() -> Result<File, Failure> {
    Ok(File::options().read(true).write(true).open("/dev/null")?)
}

/// Detaches a background process from the terminal, pointing its standard streams at
/// `null`, and from the directory it started in.
fn quiet(null: &File, keep_stderr: bool) -> Result<(), Failure> {
    nix::unistd::chdir("/")?;
    nix::unistd::dup2_stdin(null)?;
    nix::unistd::dup2_stdout(null)?;
    if !keep_stderr {
        nix::unistd::dup2_stderr(null)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_mount_on_a_point_gives_the_device_if_it_is_russet() {
        let info = "\
22 1 259:2 / / rw - ext4 /dev/md0 rw
40 22 0:61 / /mnt/a\\040b rw - fuse.russet /x\\040y.img ro
41 22 0:62 / /mnt/a\\040b rw shared:1 - fuse.russet /x\\040y.img ro
42 22 0:63 / /mnt/c rw - fuse /dev/sdb2 ro
43 22 0:64 / /mnt/d rw - fuse /dev/sdb2 ro
44 43 0:65 / /mnt/d rw - tmpfs tmpfs rw
45 22 0:66 / /mnt/e rw - fuse.other /dev/sdb2 ro
46 22 7:0 / /mnt/f ro - fuseblk.russet /dev/loop0 ro
";
        let mount = |point: &str, source| russet_mount(info, Path::new(point), source);
        assert_eq!(mount("/mnt/a b", "/x y.img").as_deref(), Some("0:62"));
        // A mount made by root has the type `fuse`.
        assert_eq!(mount("/mnt/c", "/dev/sdb2").as_deref(), Some("0:63"));
        assert_eq!(mount("/mnt/c", "/dev/sdc2"), None);
        assert_eq!(mount("/mnt", "/dev/md0"), None);
        // Something else mounted over a russet mount hides it.
        assert_eq!(mount("/mnt/d", "/dev/sdb2"), None);
        assert_eq!(mount("/mnt/e", "/dev/sdb2"), None);
        assert_eq!(mount("/mnt/f", "/dev/loop0").as_deref(), Some("7:0"));
    }
}
