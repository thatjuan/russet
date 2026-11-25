//! Darwin disk ioctls, outside the core reader's unsafe-code ban.
#![cfg(target_os = "macos")]

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

// Darwin's <sys/disk.h> and <sys/ioccom.h>.
const DKIOCGETBLOCKSIZE: libc::c_ulong = 0x4004_6418;
const DKIOCGETBLOCKCOUNT: libc::c_ulong = 0x4008_6419;

/// Returns the logical sector size and count for the open disk or partition.
pub fn disk_geometry(fd: BorrowedFd<'_>) -> io::Result<(u32, u64)> {
    let mut size = 0u32;
    let mut count = 0u64;
    // SAFETY: The descriptor is borrowed for both calls. Each read-only ioctl
    // takes a pointer to an initialized integer of the corresponding width.
    unsafe {
        if libc::ioctl(fd.as_raw_fd(), DKIOCGETBLOCKSIZE, &raw mut size) == -1 {
            return Err(io::Error::last_os_error());
        }
        if libc::ioctl(fd.as_raw_fd(), DKIOCGETBLOCKCOUNT, &raw mut count) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((size, count))
}
