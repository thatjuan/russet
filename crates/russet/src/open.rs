//! Choosing, unlocking and opening a volume: the options and steps `mount` and `verify`
//! share, and the exit codes their failures map to.

use std::path::PathBuf;
use std::sync::Arc;

use clap::Args;
use russet_core::{
    BlockDevice, Container, EncryptionState, Error, SnapshotSelector, Unsupported, VolumeInfo,
    VolumeKey, VolumeSelector, snapshot, unlock,
};

use crate::secret::{Secret, read_key_file};

/// Which volume and snapshot to open, and how to unlock it.
#[derive(Args)]
pub struct VolumeArgs {
    /// Find the checkpoint ring if the container's block 0 is damaged.
    #[arg(long)]
    pub recover_block0: bool,
    /// The volume, by name or by index in the container; required when it has several.
    #[arg(long, value_name = "NAME|N")]
    pub volume: Option<String>,
    /// Open this snapshot of the volume, by name or by xid.
    #[arg(long, value_name = "NAME|XID")]
    pub snapshot: Option<String>,
    #[command(flatten)]
    pub secret: SecretArgs,
    /// Unlock with this unlock record only.
    #[arg(long, value_name = "UUID", value_parser = parse_uuid)]
    pub user: Option<[u8; 16]>,
}

pub fn open_container(
    device: Arc<dyn BlockDevice>,
    recover_block0: bool,
) -> russet_core::Result<Container> {
    if recover_block0 {
        Container::open_recovering_block_zero(device)
    } else {
        Container::open(device)
    }
}

/// Where an encrypted volume's secret comes from.
#[derive(Args)]
#[group(multiple = false)]
pub struct SecretArgs {
    /// Read the passphrase from this file descriptor, up to the first newline.
    #[arg(long, value_name = "N")]
    pub passphrase_fd: Option<i32>,
    /// Read the passphrase from this file, up to the first newline.
    #[arg(long, value_name = "PATH")]
    pub passphrase_file: Option<PathBuf>,
    /// Read the 32-byte volume key from this file.
    #[arg(long, value_name = "PATH")]
    pub key_file: Option<PathBuf>,
}

/// Why a command failed, with the exit code it maps to.
pub struct Failure {
    pub code: u8,
    pub message: String,
}

impl Failure {
    /// A usage error: exit code 2.
    pub fn usage(message: String) -> Failure {
        Failure { code: 2, message }
    }
}

impl From<Error> for Failure {
    fn from(err: Error) -> Failure {
        Failure {
            code: exit_code(&err),
            message: err.to_string(),
        }
    }
}

impl From<std::io::Error> for Failure {
    fn from(err: std::io::Error) -> Failure {
        Error::Io(err).into()
    }
}

/// The exit code for an error, as DESIGN.md "Errors and refusals" lists them.
pub fn exit_code(err: &Error) -> u8 {
    match err {
        Error::Unsupported(Unsupported::HardwareBound) => 5,
        Error::Unsupported(_) => 3,
        Error::WrongSecret { .. } | Error::Locked => 4,
        _ => 1,
    }
}

/// What the volume needs to be opened.
pub enum Unlock {
    None,
    Passphrase(Secret),
    Key(VolumeKey),
}

/// The volume `wanted` names, by name first and then by index; with none, the only
/// volume. Not finding one, or a container of several with none named, is a usage error
/// that lists the volumes.
pub fn choose_volume(container: &Container, wanted: Option<&str>) -> Result<VolumeInfo, Failure> {
    let volumes = container.volumes()?;
    let list = || {
        let names: Vec<String> = volumes
            .iter()
            .map(|v| format!("{} {:?}", v.index, v.name))
            .collect();
        names.join(", ")
    };
    let Some(wanted) = wanted else {
        return match volumes.as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(Failure::usage("the container has no volumes".into())),
            _ => Err(Failure::usage(format!(
                "the container has {} volumes; choose one with --volume: {}",
                volumes.len(),
                list()
            ))),
        };
    };
    let by_name = container.find_volume(&VolumeSelector::Name(wanted.into()));
    let found = match (by_name, wanted.parse::<usize>()) {
        (Err(Error::NotFound), Ok(index)) => container.find_volume(&VolumeSelector::Index(index)),
        (result, _) => result,
    };
    found.map_err(|err| match err {
        Error::NotFound => Failure::usage(format!(
            "the container has no volume {wanted:?}; its volumes are {}",
            list()
        )),
        err => err.into(),
    })
}

/// The snapshot `wanted` names, by name first and then by xid, as an exact selector;
/// `None` for the live volume. Not finding one is a usage error that lists them.
pub fn choose_snapshot(
    container: &Container,
    volume: &VolumeInfo,
    wanted: Option<&str>,
) -> Result<Option<SnapshotSelector>, Failure> {
    let Some(wanted) = wanted else {
        return Ok(None);
    };
    let snapshots = container.snapshots(volume)?;
    let by_name = snapshot::find(&snapshots, &SnapshotSelector::Name(wanted.into()));
    let found = match (by_name, wanted.parse::<u64>()) {
        (Err(Error::NotFound), Ok(xid)) => snapshot::find(&snapshots, &SnapshotSelector::Xid(xid)),
        (result, _) => result,
    };
    match found {
        Ok(found) => Ok(Some(SnapshotSelector::Xid(found.xid))),
        Err(Error::NotFound) => {
            let names: Vec<String> = snapshots
                .iter()
                .map(|s| format!("{:?} (xid {})", s.name, s.xid))
                .collect();
            let have = match names.as_slice() {
                [] => "it has none".to_owned(),
                _ => format!("its snapshots are {}", names.join(", ")),
            };
            Err(Failure::usage(format!(
                "volume {:?} has no snapshot {wanted:?}; {have}",
                volume.name
            )))
        }
        Err(err) => Err(err.into()),
    }
}

/// Reads the secret the options name for an encrypted volume; `None` when the volume is
/// not encrypted or no option names one. A refusal from the volume's encryption state
/// comes first, so nothing is read for a volume that cannot be unlocked.
pub fn given_secret(from: &SecretArgs, volume: &VolumeInfo) -> Result<Option<Unlock>, Failure> {
    match &volume.encryption {
        EncryptionState::Software { .. } => {}
        state => {
            return state
                .refusal()
                .map_or(Ok(None), |r| Err(Error::from(r).into()));
        }
    }
    let secret_error = |err: std::io::Error| Failure {
        code: 4,
        message: format!("cannot read the secret: {err}"),
    };
    Ok(match from {
        SecretArgs {
            key_file: Some(path),
            ..
        } => Some(Unlock::Key(read_key_file(path).map_err(secret_error)?)),
        SecretArgs {
            passphrase_fd: Some(fd),
            ..
        } => Some(Unlock::Passphrase(
            Secret::from_fd(*fd).map_err(secret_error)?,
        )),
        SecretArgs {
            passphrase_file: Some(path),
            ..
        } => Some(Unlock::Passphrase(
            Secret::from_file(path).map_err(secret_error)?,
        )),
        _ => None,
    })
}

/// The volume key `secret` gives, trying only record `user` when it is set.
pub fn volume_key(
    container: &Container,
    volume: &VolumeInfo,
    secret: Unlock,
    user: Option<[u8; 16]>,
) -> Result<Option<VolumeKey>, Failure> {
    Ok(match secret {
        Unlock::None => None,
        Unlock::Passphrase(secret) => {
            let sb = container.volume_superblock_at(volume.index)?;
            Some(unlock(container, &sb, secret.as_bytes(), user)?)
        }
        Unlock::Key(key) => Some(key),
    })
}

/// A UUID as `russet info` prints it, hyphens optional.
pub fn parse_uuid(text: &str) -> Result<[u8; 16], String> {
    let hex: Vec<u8> = text.bytes().filter(|&b| b != b'-').collect();
    let bad = || format!("{text:?} is not a UUID");
    if hex.len() != 32 {
        return Err(bad());
    }
    let mut uuid = [0u8; 16];
    for (byte, pair) in uuid.iter_mut().zip(hex.as_chunks::<2>().0) {
        let pair = std::str::from_utf8(pair).map_err(|_| bad())?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| bad())?;
    }
    Ok(uuid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_parse_with_or_without_hyphens() {
        let want = [
            0xEB, 0xC6, 0xC0, 0x64, 0, 0, 0x11, 0xAA, 0xAA, 0x11, 0, 0x30, 0x65, 0x43, 0xEC, 0xAC,
        ];
        assert_eq!(parse_uuid("EBC6C064-0000-11AA-AA11-00306543ECAC"), Ok(want));
        assert_eq!(parse_uuid("ebc6c064000011aaaa1100306543ecac"), Ok(want));
        assert!(parse_uuid("EBC6C064").is_err());
    }
}
