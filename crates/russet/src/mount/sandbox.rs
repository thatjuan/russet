//! Confines the server once the mount exists, so that a bug in the parser is shut in a
//! process that can only use the descriptors it already holds: the device, `/dev/fuse`
//! and standard error.
//!
//! `confine` sets `no_new_privs`, drops every capability when the process runs as root,
//! and applies a Landlock domain that handles every file-system right and, from ABI 4,
//! TCP bind and connect, allowing none of them; from ABI 6 it also scopes abstract Unix
//! sockets and signals to the domain. All three are per thread on the kernels
//! russet supports, so each thread calls it for itself: the main thread before it
//! starts the FUSE workers, which inherit it, and each decoding thread as it starts.

use std::io;
use std::sync::Once;

use landlock::{ABI, Access, AccessFs, AccessNet, Ruleset, RulesetAttr, RulesetStatus, Scope};
use log::warn;

/// The newest Landlock ABI the code asks for; an older kernel gets what it knows.
const ABI_WANTED: ABI = ABI::V10;

/// Confines the calling thread and the threads it starts afterwards. With `full` false
/// (`--no-sandbox`) it only sets `no_new_privs`. Without Landlock in the kernel it
/// warns once and goes on.
pub fn confine(full: bool) -> io::Result<()> {
    // SAFETY: prctl with integer arguments only.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if !full {
        return Ok(());
    }
    if nix::unistd::geteuid().is_root() {
        drop_capabilities()?;
    }
    let status = Ruleset::default()
        .handle_access(AccessFs::from_all(ABI_WANTED))
        .and_then(|r| r.handle_access(AccessNet::from_all(ABI_WANTED)))
        .and_then(|r| r.scope(Scope::from_all(ABI_WANTED)))
        .and_then(|r| r.create())
        .and_then(|r| r.restrict_self())
        .map_err(io::Error::other)?;
    if status.ruleset == RulesetStatus::NotEnforced {
        static WARNED: Once = Once::new();
        WARNED.call_once(|| warn!("Landlock is not available; the server runs unconfined"));
    }
    Ok(())
}

/// Empties the bounding, ambient, effective, permitted and inheritable sets.
fn drop_capabilities() -> io::Result<()> {
    // The bounding set first, which needs CAP_SETPCAP. The kernel answers EINVAL for
    // the first number past its last capability.
    for cap in 0..64 {
        // SAFETY: prctl with integer arguments only.
        if unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) } != 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINVAL) {
                break;
            }
            return Err(err);
        }
    }
    // SAFETY: prctl with integer arguments only.
    if unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL,
            0,
            0,
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    /// `struct __user_cap_header_struct` and `__user_cap_data_struct` of capset(2).
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::c_int,
    }
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
    let header = Header {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0,
    };
    let data = [Data::default(); 2];
    // SAFETY: version 3 takes a header and two data structs, which live until it returns.
    if unsafe { libc::syscall(libc::SYS_capset, &header, data.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
