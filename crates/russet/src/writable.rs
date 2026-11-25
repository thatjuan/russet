//! Whether a volume may be written, as `russet mount --read-write` and `russet info` ask
//! it: the facts about the device that only the command can find, passed to
//! `russet_write::eligibility::eligible`.

use std::io::ErrorKind;
use std::path::Path;

use russet_core::{Container, FileDevice, VolumeInfo, VolumeKey};
use russet_write::eligibility::{Access, Eligible, Options, Refusal, Target, eligible};

/// Judges `volume` for a read-write mount of `device`. It opens the device for writing
/// to see whether another process holds it, and closes it again.
pub fn judge(
    device: &Path,
    container: &Container,
    volume: &VolumeInfo,
    key: Option<&VolumeKey>,
) -> Result<Eligible, Vec<Refusal>> {
    eligible(container, volume, key, &options(device))
}

fn options(device: &Path) -> Options {
    let target = if is_block_device(device) {
        Target::BlockDevice
    } else {
        Target::ImageFile
    };
    let access = match FileDevice::open_rw(device) {
        Ok(_) => Access::Exclusive,
        Err(err) if err.kind() == ErrorKind::ResourceBusy => Access::Held,
        Err(err) => Access::Denied(err.to_string()),
    };
    Options { target, access }
}

#[cfg(unix)]
fn is_block_device(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path).is_ok_and(|m| m.file_type().is_block_device())
}

#[cfg(not(unix))]
fn is_block_device(_path: &Path) -> bool {
    false
}

/// The reasons as one line, separated by semicolons.
pub fn reasons(refusals: &[Refusal]) -> String {
    let reasons: Vec<String> = refusals.iter().map(ToString::to_string).collect();
    reasons.join("; ")
}
