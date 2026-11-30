//! The `russet` command line.

mod census;
#[cfg(target_os = "linux")]
mod mount;
mod open;
mod repair;
mod secret;
mod verify;
mod writable;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use russet_core::{
    Container, EncryptionState, Error, FileDevice, RecordKind, SnapshotInfo, UnlockRecord, Volume,
    VolumeInfo, VolumeKey, container::uuid_string,
};

use open::{
    Failure, SecretArgs, Unlock, VolumeArgs, choose_snapshot, choose_volume, given_secret,
    open_container, parse_uuid, volume_key,
};

/// Reads APFS volumes on Linux, and writes new files to plain ones on request.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Recover a damaged block 0 of an image from its checkpoint ring.
    RepairBlock0 {
        /// A raw APFS container or GPT disk image.
        image: PathBuf,
        /// Apply the repair. The default is a dry run.
        #[arg(long)]
        write: bool,
    },
    /// Restore a device or image to its state before its last russet write session.
    Rollback {
        /// The device or image whose rollback file russet saved.
        device: PathBuf,
    },
    /// List a container's volumes and whether each can be mounted.
    Info {
        /// An image file, a block device or a partition.
        device: PathBuf,
        /// Find the checkpoint ring if the container's block 0 is damaged.
        #[arg(long)]
        recover_block0: bool,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Mount a volume, read-only unless `--read-write` is given.
    #[cfg(target_os = "linux")]
    Mount(mount::MountArgs),
    /// Commit and unmount a read-write mount, returning once its server has exited.
    #[cfg(target_os = "linux")]
    Unmount {
        /// The mount point.
        mountpoint: PathBuf,
    },
    /// Read a whole volume and compare it with a fixture manifest.
    Verify {
        /// An image file, a block device or a partition.
        device: PathBuf,
        /// The fixture manifest to compare with.
        #[arg(long)]
        manifest: PathBuf,
        #[command(flatten)]
        select: VolumeArgs,
    },
    /// Check every invariant of a container's metadata; exit 1 on any finding.
    Check {
        /// An image file, a block device or a partition.
        device: PathBuf,
        /// Find the checkpoint ring if the container's block 0 is damaged.
        #[arg(long)]
        recover_block0: bool,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
        /// The encrypted volume the secret unlocks, by name or index; with none, the only
        /// encrypted volume. Other encrypted volumes are checked locked.
        #[arg(long, value_name = "NAME|N")]
        volume: Option<String>,
        #[command(flatten)]
        secret: SecretArgs,
        /// Unlock with this unlock record only.
        #[arg(long, value_name = "UUID", value_parser = parse_uuid)]
        user: Option<[u8; 16]>,
    },
    /// List every record and field that differs between two states of one volume.
    Census {
        /// The image before the change.
        before: PathBuf,
        /// The image after it.
        after: PathBuf,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Compare with another census of the same change, written with --json,
        /// leaving out block addresses, xids, checksums and times; exits 1 if they differ.
        #[arg(long, value_name = "CENSUS.json")]
        compare: Option<PathBuf>,
        #[command(flatten)]
        select: VolumeArgs,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::RepairBlock0 { image, write } => report(repair::block_zero(&image, write)),
        Command::Rollback { device } => {
            #[cfg(target_os = "linux")]
            let _ = env_logger::try_init();
            match rollback(&device) {
                Ok(xid) => {
                    println!("Restored checkpoint {xid}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("russet: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Info {
            device,
            json,
            recover_block0,
        } => {
            default_sigpipe();
            report(info(&device, json, recover_block0))
        }
        Command::Verify {
            device,
            manifest,
            select,
        } => {
            default_sigpipe();
            verify(&device, &manifest, &select)
        }
        Command::Census {
            before,
            after,
            json,
            compare,
            select,
        } => {
            default_sigpipe();
            census(&before, &after, json, compare.as_deref(), &select)
        }
        Command::Check {
            device,
            recover_block0,
            json,
            volume,
            secret,
            user,
        } => {
            default_sigpipe();
            check(
                &device,
                json,
                volume.as_deref(),
                &secret,
                user,
                recover_block0,
            )
        }
        #[cfg(target_os = "linux")]
        Command::Mount(args) => mount::mount(args),
        #[cfg(target_os = "linux")]
        Command::Unmount { mountpoint } => mount::unmount(&mountpoint),
    }
}

fn rollback(path: &Path) -> Result<u64, russet_write::commit::Error> {
    use russet_write::commit::{Error, rollback_image};
    use russet_write::eligibility::Target;

    let metadata = std::fs::metadata(path)?;
    if writable::target(&metadata) == Target::ImageFile {
        return rollback_image(path);
    }
    #[cfg(target_os = "linux")]
    {
        use russet_write::eligibility::{Access, Refusal};
        use std::os::unix::fs::MetadataExt;

        let dev = metadata.rdev();
        let refusal = match writable::probe_block(path, dev) {
            Access::Exclusive => return russet_write::commit::rollback_block(path, dev),
            Access::Held => Refusal::Held,
            Access::Denied(reason) => Refusal::Unwritable(reason),
        };
        Err(Error::Io(std::io::Error::other(refusal)))
    }
    #[cfg(not(target_os = "linux"))]
    Err(Error::Rollback(
        "rolling back a block device requires Linux",
    ))
}

/// Runs the full invariant checker on `device`, unlocking one encrypted volume with the
/// secret the options give. Exits 1 on any finding.
fn check(
    device: &Path,
    json: bool,
    volume: Option<&str>,
    secret: &SecretArgs,
    user: Option<[u8; 16]>,
    recover_block0: bool,
) -> ExitCode {
    let result = (|| {
        let container = open_container(Arc::new(FileDevice::open(device)?), recover_block0)?;
        let mut keys = Vec::new();
        let encrypted: Vec<VolumeInfo> = container
            .volumes()?
            .into_iter()
            .filter(|v| v.encrypted)
            .collect();
        let target = match volume {
            Some(_) => Some(choose_volume(&container, volume)?),
            None => match encrypted.as_slice() {
                [only] => Some(only.clone()),
                _ => None,
            },
        };
        if let Some(target) = target
            && let Some(secret) = given_secret(secret, &target)?
            && let Some(key) = volume_key(&container, &target, secret, user)?
        {
            keys.push((target.index, key));
        }
        Ok::<_, Failure>(russet_core::check::full(&container, &keys))
    })();
    let report = match result {
        Ok(report) => report,
        Err(failure) => return fail(failure),
    };
    if json {
        let findings: Vec<serde_json::Value> = report
            .findings
            .iter()
            .map(|f| {
                serde_json::json!({
                    "invariant": f.invariant.id(),
                    "name": f.invariant.name(),
                    "block": f.block,
                    "object": f.object,
                    "message": f.message,
                })
            })
            .collect();
        let out = serde_json::json!({ "findings": findings, "notes": report.notes });
        println!("{out:#}");
    } else {
        for finding in &report.findings {
            println!("{finding}");
        }
        for note in &report.notes {
            println!("note: {note}");
        }
        println!("{} findings", report.findings.len());
    }
    if report.is_clean() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Rust ignores SIGPIPE, which turns `russet info | head` into a panic; the printing
/// commands take the default and end quietly. The server keeps ignoring it.
fn default_sigpipe() {
    // SAFETY: no other thread exists yet, and SIG_DFL is a valid disposition.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
}

/// Prints an error and exits with its code.
fn report(result: Result<(), Error>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => fail(err.into()),
    }
}

fn fail(failure: Failure) -> ExitCode {
    eprintln!("russet: {}", failure.message);
    ExitCode::from(failure.code)
}

/// Compares the chosen volume or snapshot of `device` with `manifest`; exits 1 on any
/// difference. It never prompts: an encrypted volume needs a secret option.
fn verify(device: &Path, manifest: &Path, select: &VolumeArgs) -> ExitCode {
    let manifest: serde_json::Value = match std::fs::read(manifest)
        .map_err(|e| e.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
    {
        Ok(manifest) => manifest,
        Err(err) => {
            return fail(Failure::usage(format!(
                "manifest {}: {err}",
                manifest.display()
            )));
        }
    };
    let result =
        open_volume(device, select).and_then(|(_, volume)| Ok(verify::verify(&volume, &manifest)?));
    match result {
        Ok(found) => {
            println!("{found}");
            if found.differences.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(failure) => fail(failure),
    }
}

/// Opens the volume or snapshot of `device` that `select` names, unlocking it with the
/// secret it gives. It never prompts.
fn open_volume(device: &Path, select: &VolumeArgs) -> Result<(Arc<Container>, Volume), Failure> {
    open_volume_keyed(device, select, None).map(|(container, volume, _)| (container, volume))
}

/// `open_volume`, with the volume key `known` in place of the secret the options name,
/// which is read at most once. Returns the key it opened with.
fn open_volume_keyed(
    device: &Path,
    select: &VolumeArgs,
    known: Option<&VolumeKey>,
) -> Result<(Arc<Container>, Volume, Option<VolumeKey>), Failure> {
    let copy = |key: &VolumeKey| VolumeKey::from_bytes(*key.bytes());
    let container = Arc::new(open_container(
        Arc::new(FileDevice::open(device)?),
        select.recover_block0,
    )?);
    let volume = choose_volume(&container, select.volume.as_deref())?;
    let snapshot = choose_snapshot(&container, &volume, select.snapshot.as_deref())?;
    let key = match known {
        Some(key) => Some(copy(key)),
        None => {
            let secret = given_secret(&select.secret, &volume)?.unwrap_or(Unlock::None);
            volume_key(&container, &volume, secret, select.user)?
        }
    };
    let kept = key.as_ref().map(copy);
    let volume = Volume::open(Arc::clone(&container), &volume, key, snapshot.as_ref())?;
    if let Some(notice) = volume.notice() {
        eprintln!("russet: notice: {notice}");
    }
    Ok((container, volume, kept))
}

/// Prints what differs between the same volume in `before` and `after`. With `compare`,
/// prints what differs between that census and this one instead, and exits 1 if
/// anything does.
fn census(
    before: &Path,
    after: &Path,
    json: bool,
    compare: Option<&Path>,
    select: &VolumeArgs,
) -> ExitCode {
    let theirs = match compare.map(read_census).transpose() {
        Ok(theirs) => theirs,
        Err(message) => return fail(Failure::usage(message)),
    };
    // Both states unlock with one key, so a passphrase from a descriptor is read once.
    let read = |device: &Path, known: Option<&VolumeKey>| {
        let (container, volume, key) = open_volume_keyed(device, select, known)?;
        Ok::<_, Failure>((census::State::read(&container, &volume)?, key))
    };
    let states = read(before, None).and_then(|(b, key)| Ok((b, read(after, key.as_ref())?.0)));
    let changes = match states {
        Ok((b, a)) => census::census(&b, &a),
        Err(failure) => return fail(failure),
    };
    let Some(theirs) = theirs else {
        if json {
            println!("{:#}", census::to_json(&changes));
        } else {
            println!("{}", census::table(&changes));
        }
        return ExitCode::SUCCESS;
    };
    let (only_ours, only_theirs) = census::compare(&changes, &theirs);
    if json {
        println!(
            "{:#}",
            serde_json::json!({ "only_here": only_ours, "only_there": only_theirs })
        );
    } else {
        for line in &only_ours {
            println!("only here:  {line}");
        }
        for line in &only_theirs {
            println!("only there: {line}");
        }
        println!("{} differences", only_ours.len() + only_theirs.len());
    }
    if only_ours.is_empty() && only_theirs.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// A census written by `russet census --json`.
fn read_census(path: &Path) -> Result<Vec<census::Change>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("census {}: {e}", path.display()))?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("census {}: {e}", path.display()))?;
    census::from_json(&value).map_err(|e| format!("{}: {e}", path.display()))
}

fn info(path: &Path, json: bool, recover_block0: bool) -> Result<(), Error> {
    let file = FileDevice::open(path)?;
    let metadata = file.metadata()?;
    let target = writable::target(&metadata);
    let container = open_container(Arc::new(file), recover_block0)?;
    let volumes = container.volumes()?;
    let snapshots = volumes
        .iter()
        .map(|v| container.snapshots(v))
        .collect::<Result<Vec<_>, _>>()?;
    // Judged without a key: an encrypted volume shows as locked.
    let (access, warnings) = writable::inspect(path, &metadata);
    let writable: Vec<Vec<_>> = volumes
        .iter()
        .map(|v| {
            writable::judge(&container, v, None, target, access.clone(), false)
                .err()
                .unwrap_or_default()
        })
        .collect();
    if json {
        let volumes: Vec<_> = volumes
            .iter()
            .zip(&snapshots)
            .zip(&writable)
            .map(|((v, s), w)| volume_json(v, s, w))
            .collect();
        let mut out = serde_json::json!({
            "container": {
                "uuid": uuid_string(&container.uuid()),
                "block_size": container.block_size(),
                "block_count": container.block_count(),
                "size": container.size(),
                "xid": container.xid(),
            },
            "volumes": volumes,
        });
        if target == russet_write::eligibility::Target::LinuxBlockDevice {
            out["device_warnings"] = serde_json::json!(warnings);
        }
        println!("{out:#}");
        return Ok(());
    }
    println!(
        "container {}  block size {}  {} blocks ({} bytes)  xid {}",
        uuid_string(&container.uuid()),
        container.block_size(),
        container.block_count(),
        container.size(),
        container.xid(),
    );
    for warning in warnings {
        println!("  warning: {warning}");
    }
    for ((v, snapshots), refusals) in volumes.iter().zip(&snapshots).zip(&writable) {
        let case = if v.case_insensitive {
            "case-insensitive"
        } else {
            "case-sensitive"
        };
        let crypt = state_name(&v.encryption);
        let sealed = if v.sealed { "  sealed" } else { "" };
        println!(
            "volume {}  {:?}  {}  role {}  {case}  {crypt}{sealed}  {} files  {} snapshots  modified by {:?}",
            v.index,
            v.name,
            uuid_string(&v.uuid),
            role_name(v.role),
            v.file_count,
            v.snapshot_count,
            v.last_modified_by,
        );
        if let Some(refusal) = &v.refusal {
            println!("  cannot be mounted: {refusal}");
        }
        match refusals.as_slice() {
            [] if target == russet_write::eligibility::Target::LinuxBlockDevice => {
                println!(
                    "  writable: yes (with --read-write, --i-have-a-backup and the volume name acknowledgement)"
                );
            }
            [] => println!("  writable: yes"),
            refusals => println!("  writable: no ({})", writable::reasons(refusals)),
        }
        for r in records(&v.encryption) {
            println!(
                "  unlock record {}  {}  {} iterations",
                uuid_string(&r.uuid),
                kind_name(r.kind),
                r.iterations
            );
        }
        for s in snapshots {
            let dataless = if s.dataless { "  dataless" } else { "" };
            println!(
                "  snapshot {:?}  xid {}  created {}{dataless}",
                s.name,
                s.xid,
                utc(s.created_ns)
            );
        }
    }
    Ok(())
}

fn volume_json(
    v: &VolumeInfo,
    snapshots: &[SnapshotInfo],
    refusals: &[russet_write::eligibility::Refusal],
) -> serde_json::Value {
    serde_json::json!({
        "index": v.index,
        "name": v.name,
        "uuid": uuid_string(&v.uuid),
        "role": v.role,
        "role_name": role_name(v.role),
        "case_insensitive": v.case_insensitive,
        "normalization_insensitive": v.normalization_insensitive,
        "sealed": v.sealed,
        "encrypted": v.encrypted,
        "encryption": state_name(&v.encryption),
        "unlock_records": records(&v.encryption).iter().map(|r| serde_json::json!({
            "uuid": uuid_string(&r.uuid),
            "kind": kind_name(r.kind),
            "iterations": r.iterations,
        })).collect::<Vec<_>>(),
        "incompatible_features": v.incompatible_features,
        "fs_flags": v.fs_flags,
        "file_count": v.file_count,
        "allocated_blocks": v.allocated_blocks,
        "snapshot_count": v.snapshot_count,
        "snapshots": snapshots.iter().map(|s| serde_json::json!({
            "name": s.name,
            "xid": s.xid,
            "created_ns": s.created_ns,
            "dataless": s.dataless,
        })).collect::<Vec<_>>(),
        "refusal": v.refusal.as_ref().map(ToString::to_string),
        "writable": refusals.is_empty(),
        "not_writable_because": refusals.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "last_modified_by": v.last_modified_by,
    })
}

fn state_name(state: &EncryptionState) -> &'static str {
    match state {
        EncryptionState::Unencrypted => "unencrypted",
        EncryptionState::Software { .. } => "software-encrypted",
        EncryptionState::HardwareBound => "hardware-bound (cannot be unlocked off its Mac)",
        EncryptionState::PerFileKeys => "per-file keys (unsupported)",
        EncryptionState::InTransition => "encryption in progress (unsupported)",
    }
}

fn records(state: &EncryptionState) -> &[UnlockRecord] {
    match state {
        EncryptionState::Software { records } => records,
        _ => &[],
    }
}

fn kind_name(kind: RecordKind) -> &'static str {
    match kind {
        RecordKind::DiskUser => "disk user",
        RecordKind::User => "user",
        RecordKind::PersonalRecoveryKey => "personal recovery key",
        RecordKind::Institutional => "institutional (not supported)",
        RecordKind::ICloud => "iCloud (not supported)",
        RecordKind::Unknown => "unknown",
    }
}

/// The name of a volume role. The low six bits are single-bit roles; above them is an
/// enumeration in steps of 64.
fn role_name(role: u16) -> String {
    let name = match role {
        0x0000 => "none",
        0x0001 => "system",
        0x0002 => "user",
        0x0004 => "recovery",
        0x0008 => "vm",
        0x0010 => "preboot",
        0x0020 => "installer",
        0x0040 => "data",
        0x0080 => "baseband",
        0x00c0 => "update",
        0x0100 => "xart",
        0x0140 => "hardware",
        0x0180 => "backup",
        0x0240 => "enterprise",
        0x02c0 => "prelogin",
        other => return format!("{other:#06x}"),
    };
    name.to_owned()
}

/// Nanoseconds since 1970 as a UTC date and time, `2026-11-23 19:53:04`.
fn utc(ns: u64) -> String {
    let secs = ns / 1_000_000_000;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days to a proleptic Gregorian date, counting 400-year eras from 0000-03-01.
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let (h, m, s) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{year:04}-{month:02}-{day:02} {h:02}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    /// Each subcommand's section of `docs/man/russet.1.md` lists exactly its options.
    #[test]
    fn the_man_page_lists_every_option() {
        let page = include_str!("../../../docs/man/russet.1.md");
        for command in super::Cli::command().get_subcommands() {
            let mut declared: Vec<&str> = command
                .get_arguments()
                .filter_map(|arg| arg.get_long())
                .filter(|long| !["help", "version"].contains(long))
                .collect();
            let heading = format!("## russet {}\n", command.get_name());
            let section = page
                .split_once(heading.as_str())
                .map(|(_, rest)| rest.split("\n## ").next().unwrap_or(rest))
                .unwrap_or_else(|| panic!("no section {heading:?}"));
            let mut documented: Vec<&str> = section
                .lines()
                .filter_map(|line| line.strip_prefix("| `--"))
                .filter_map(|rest| rest.split([' ', '`', '=']).next())
                .collect();
            declared.sort_unstable();
            documented.sort_unstable();
            assert_eq!(documented, declared, "options of {}", command.get_name());
        }
    }

    #[test]
    fn utc_formats_dates_around_leap_days() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00");
        assert_eq!(super::utc(951_782_400_000_000_000), "2000-02-29 00:00:00");
        assert_eq!(super::utc(2_223_331_199_000_000_000), "2040-06-14 23:59:59");
    }
}
