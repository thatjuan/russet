//! Whether a volume may be written, as `russet mount --read-write` and `russet info` ask
//! it: the facts about the device that only the command can find, passed to
//! `russet_write::eligibility::eligible`.

use std::fs::Metadata;
use std::io::{self, ErrorKind};
use std::path::Path;

use russet_core::device::ReadWrite;
use russet_core::{Container, FileDevice, VolumeInfo, VolumeKey};
use russet_write::eligibility::{Access, Eligible, Options, Refusal, Target, eligible};

/// Judges the volume using the access that the caller could obtain.
/// `allow_untested_writer` is `mount --allow-untested-macos`.
pub fn judge(
    container: &Container,
    volume: &VolumeInfo,
    key: Option<&VolumeKey>,
    target: Target,
    access: Access,
    allow_untested_writer: bool,
) -> Result<Eligible, Vec<Refusal>> {
    let options = Options {
        target,
        access,
        allow_untested_writer,
    };
    eligible(container, volume, key, &options)
}

/// Opens a regular image for writing, held exclusively, or says why it cannot be.
pub fn hold_image(device: &Path) -> Result<FileDevice<ReadWrite>, Access> {
    FileDevice::open_image_rw(device).map_err(refused_access)
}

pub fn refused_access(err: io::Error) -> Access {
    match err.kind() {
        ErrorKind::ResourceBusy => Access::Held,
        _ => Access::Denied(err.to_string()),
    }
}

/// Identifies block devices, including macOS raw disk nodes for write eligibility.
pub fn target(metadata: &Metadata) -> Target {
    use std::os::unix::fs::FileTypeExt;
    let kind = metadata.file_type();
    if kind.is_block_device() && cfg!(target_os = "linux") {
        Target::LinuxBlockDevice
    } else if kind.is_block_device() || (cfg!(target_os = "macos") && kind.is_char_device()) {
        Target::BlockDevice
    } else {
        Target::ImageFile
    }
}

/// The caller's access and any device warnings for a hypothetical writable mount.
pub fn inspect(path: &Path, metadata: &Metadata) -> (Access, Vec<String>) {
    #[cfg(target_os = "linux")]
    if target(metadata) == Target::LinuxBlockDevice {
        use std::os::unix::fs::MetadataExt;
        let dev = metadata.rdev();
        return (probe_block(path, dev), block_warnings(dev));
    }
    let access = if target(metadata) == Target::ImageFile {
        hold_image(path).err().unwrap_or(Access::Exclusive)
    } else {
        Access::Exclusive
    };
    (access, Vec::new())
}

#[cfg(target_os = "linux")]
pub fn probe_block(path: &Path, dev: u64) -> Access {
    if !nix::unistd::geteuid().is_root() {
        return Access::Denied("writing to block devices requires root".into());
    }
    claim_block(path, dev)
        .err()
        .map_or(Access::Exclusive, refused_access)
}

#[cfg(target_os = "linux")]
pub fn claim_block(path: &Path, dev: u64) -> io::Result<std::fs::File> {
    if std::fs::read_to_string(sysfs(dev).join("ro")).is_ok_and(|s| s.trim() == "1") {
        return Err(io::Error::other("the block device is read-only"));
    }
    FileDevice::<ReadWrite>::claim_block(path, dev)
}

#[cfg(target_os = "linux")]
pub fn device_number(dev: u64) -> String {
    format!("{}:{}", libc::major(dev), libc::minor(dev))
}

#[cfg(target_os = "linux")]
fn sysfs(dev: u64) -> std::path::PathBuf {
    Path::new("/sys/dev/block").join(device_number(dev))
}

#[cfg(target_os = "linux")]
pub fn block_warnings(dev: u64) -> Vec<String> {
    let mut warnings = Vec::new();
    let device = sysfs(dev).canonicalize().ok();
    let ancestors = || device.iter().flat_map(|path| path.ancestors());
    // Partitions use the containing disk's queue. USB IDs belong to the
    // nearest USB device above the disk in sysfs.
    let queue = ancestors().map(|p| p.join("queue")).find(|p| p.is_dir());
    let queue_attr = |name| {
        queue
            .as_ref()
            .and_then(|q| std::fs::read_to_string(q.join(name)).ok())
    };
    match queue_attr("write_cache").as_deref().map(str::trim) {
        Some("write through") => warnings.push("the device reports write through. Linux sends no cache flush, so a power cut can lose a commit".into()),
        Some("write back") => {}
        _ => warnings.push("Linux reports no write cache for this device. Without a cache flush, a power cut can lose a commit".into()),
    }
    if queue_attr("rotational").is_some_and(|s| s.trim() == "1") {
        warnings.push("the device is rotational".into());
    }
    let usb_id = |p: &Path, attr| {
        let id = std::fs::read_to_string(p.join(attr)).ok()?;
        let id = id.trim();
        (id.len() == 4 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_owned())
    };
    if let Some((vendor, product)) =
        ancestors().find_map(|p| Some((usb_id(p, "idVendor")?, usb_id(p, "idProduct")?)))
    {
        warnings.push(format!(
            "the device is USB (bridge vendor {vendor}, product {product})"
        ));
    }
    warnings
}

/// The reasons as one line, separated by semicolons.
pub fn reasons(refusals: &[Refusal]) -> String {
    let reasons: Vec<String> = refusals.iter().map(ToString::to_string).collect();
    reasons.join("; ")
}
