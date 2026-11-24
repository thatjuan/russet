//! The `russet` command line. `info` and `verify` work; `mount` is a stub for now.

mod verify;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use russet_core::{
    Container, EncryptionState, Error, FileDevice, RecordKind, UnlockRecord, Unsupported, Volume,
    VolumeInfo, container::uuid_string, unlock,
};
use zeroize::Zeroizing;

/// Reads APFS volumes on Linux, read-only.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List a container's volumes and whether each can be mounted.
    Info {
        /// An image file, a block device or a partition.
        device: PathBuf,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Mount a volume read-only.
    #[cfg(target_os = "linux")]
    Mount,
    /// Read a whole volume and compare it with a fixture manifest.
    Verify {
        /// An image file, a block device or a partition.
        device: PathBuf,
        /// The fixture manifest to compare with.
        #[arg(long)]
        manifest: PathBuf,
        /// Read the passphrase from this file descriptor.
        #[arg(long)]
        passphrase_fd: Option<i32>,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Info { device, json } => report(info(&device, json)),
        Command::Verify {
            device,
            manifest,
            passphrase_fd,
        } => verify(&device, &manifest, passphrase_fd),
        #[cfg(target_os = "linux")]
        Command::Mount => {
            eprintln!("russet mount: not implemented");
            ExitCode::FAILURE
        }
    }
}

/// Prints an error and maps it to the exit codes in DESIGN.md.
fn report(result: Result<(), Error>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("russet: {err}");
            match err {
                Error::Unsupported(Unsupported::HardwareBound) => ExitCode::from(5),
                Error::Unsupported(_) => ExitCode::from(3),
                Error::WrongSecret { .. } | Error::Locked => ExitCode::from(4),
                _ => ExitCode::FAILURE,
            }
        }
    }
}

/// Compares the first volume of `device` with `manifest`, unlocking it with the
/// passphrase read from `passphrase_fd`; exits 1 on any difference.
fn verify(device: &Path, manifest: &Path, passphrase_fd: Option<i32>) -> ExitCode {
    let manifest: serde_json::Value = match std::fs::read(manifest)
        .map_err(|e| e.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
    {
        Ok(manifest) => manifest,
        Err(err) => {
            eprintln!("russet: manifest {}: {err}", manifest.display());
            return ExitCode::from(2);
        }
    };
    let result = (|| {
        let container = Arc::new(Container::open(Arc::new(FileDevice::open(device)?))?);
        let key = match passphrase_fd {
            Some(fd) => {
                let secret = read_secret(fd)?;
                let sb = container.volume_superblock_at(0)?;
                Some(unlock(&container, &sb, &secret, None)?)
            }
            None => None,
        };
        let volume = Volume::open(container, 0, key)?;
        verify::verify(&volume, &manifest)
    })();
    match result {
        Ok(found) => {
            println!("{found}");
            if found.differences.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => report(Err(err)),
    }
}

/// Reads a secret from file descriptor `fd` to its end, without one trailing newline.
fn read_secret(fd: i32) -> std::io::Result<Zeroizing<Vec<u8>>> {
    // Room for any passphrase, so reading does not reallocate and leave copies behind.
    let mut secret = Zeroizing::new(Vec::with_capacity(4096));
    std::fs::File::open(format!("/dev/fd/{fd}"))?.read_to_end(&mut secret)?;
    if secret.last() == Some(&b'\n') {
        secret.pop();
    }
    Ok(secret)
}

fn info(path: &Path, json: bool) -> Result<(), Error> {
    let container = Container::open(Arc::new(FileDevice::open(path)?))?;
    let volumes = container.volumes()?;
    if json {
        let volumes: Vec<_> = volumes.iter().map(volume_json).collect();
        let out = serde_json::json!({
            "container": {
                "uuid": uuid_string(&container.uuid()),
                "block_size": container.block_size(),
                "block_count": container.block_count(),
                "size": container.size(),
                "xid": container.xid(),
            },
            "volumes": volumes,
        });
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
    for v in &volumes {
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
        for r in records(&v.encryption) {
            println!(
                "  unlock record {}  {}  {} iterations",
                uuid_string(&r.uuid),
                kind_name(r.kind),
                r.iterations
            );
        }
    }
    Ok(())
}

fn volume_json(v: &VolumeInfo) -> serde_json::Value {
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
