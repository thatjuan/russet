//! Whether a volume may be written, as `russet mount --read-write` and `russet info` ask
//! it: the facts about the device that only the command can find, passed to
//! `russet_write::eligibility::eligible`.

use std::io::ErrorKind;
use std::path::Path;

use russet_core::device::ReadWrite;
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
    let access = hold(device).err().unwrap_or(Access::Exclusive);
    judge_held(device, container, volume, key, access)
}

/// Judges `volume` for a read-write mount of `device`, which the caller has tried to
/// hold with `hold`; `access` is what that found.
pub fn judge_held(
    device: &Path,
    container: &Container,
    volume: &VolumeInfo,
    key: Option<&VolumeKey>,
    access: Access,
) -> Result<Eligible, Vec<Refusal>> {
    let target = if is_block_device(device) {
        Target::BlockDevice
    } else {
        Target::ImageFile
    };
    eligible(container, volume, key, &Options { target, access })
}

/// Opens `device` for writing, held exclusively as `FileDevice::open_rw` holds it, or
/// says why it cannot be.
pub fn hold(device: &Path) -> Result<FileDevice<ReadWrite>, Access> {
    FileDevice::open_rw(device).map_err(|err| match err.kind() {
        ErrorKind::ResourceBusy => Access::Held,
        _ => Access::Denied(err.to_string()),
    })
}

/// Identifies block devices, including macOS raw disk nodes for write eligibility.
#[cfg(unix)]
pub(crate) fn is_block_device(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path).is_ok_and(|m| {
        let kind = m.file_type();
        kind.is_block_device() || (cfg!(target_os = "macos") && kind.is_char_device())
    })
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
