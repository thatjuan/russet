//! Reading secrets: a passphrase from a file descriptor, a file or the terminal, or a raw
//! volume key from a file. No secret is ever taken as a command-line argument.
//!
//! Each secret is read into one buffer of fixed size, locked in memory where the system
//! allows it and zeroed on drop, so no copy is left behind by a reallocation.

use std::fs::File;
use std::io::{self, Read};
#[cfg(target_os = "linux")]
use std::path::Path;

#[cfg(target_os = "linux")]
use russet_core::VolumeKey;
#[cfg(target_os = "linux")]
use zeroize::Zeroize;
use zeroize::Zeroizing;

/// The size of a secret's buffer; a passphrase must be shorter.
const MAX_SECRET: usize = 4096;
#[cfg(target_os = "linux")]
const KEY_LEN: usize = 32;

/// A passphrase or key in locked, zeroed-on-drop memory.
pub struct Secret {
    buf: Zeroizing<Vec<u8>>,
    len: usize,
}

impl Secret {
    fn locked() -> Secret {
        let buf = Zeroizing::new(vec![0; MAX_SECRET]);
        lock(&buf);
        Secret { buf, len: 0 }
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.buf.get(..self.len).unwrap_or_default()
    }

    /// The passphrase on file descriptor `fd`, up to its first newline.
    pub fn from_fd(fd: i32) -> io::Result<Secret> {
        Secret::read_line(File::open(format!("/dev/fd/{fd}"))?)
    }

    /// The passphrase in `path`, up to its first newline.
    #[cfg(target_os = "linux")]
    pub fn from_file(path: &Path) -> io::Result<Secret> {
        Secret::read_line(File::open(path)?)
    }

    /// Prompts on the terminal with echo off.
    #[cfg(target_os = "linux")]
    pub fn prompt(prompt: &str) -> io::Result<Secret> {
        let typed = Zeroizing::new(rpassword::prompt_password(prompt)?);
        let mut secret = Secret::locked();
        let dst = secret.buf.get_mut(..typed.len()).ok_or_else(too_long)?;
        dst.copy_from_slice(typed.as_bytes());
        secret.len = typed.len();
        Ok(secret)
    }

    /// Reads up to the first newline or the end, without the newline.
    fn read_line(mut from: impl Read) -> io::Result<Secret> {
        let mut secret = Secret::locked();
        loop {
            let spare = secret.buf.get_mut(secret.len..).unwrap_or_default();
            if spare.is_empty() {
                return Err(too_long());
            }
            let n = from.read(spare)?;
            if n == 0 {
                return Ok(secret);
            }
            if let Some(end) = spare
                .get(..n)
                .and_then(|s| s.iter().position(|&b| b == b'\n'))
            {
                secret.len += end;
                return Ok(secret);
            }
            secret.len += n;
        }
    }
}

/// The 32-byte volume key in `path`, which must hold exactly that.
#[cfg(target_os = "linux")]
pub fn read_key_file(path: &Path) -> io::Result<VolumeKey> {
    let mut secret = Secret::locked();
    let mut file = File::open(path)?;
    while secret.len <= KEY_LEN {
        let spare = secret.buf.get_mut(secret.len..).unwrap_or_default();
        match file.read(spare)? {
            0 => break,
            n => secret.len += n,
        }
    }
    let mut key = <[u8; KEY_LEN]>::try_from(secret.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: a key file holds exactly {KEY_LEN} bytes",
                path.display()
            ),
        )
    })?;
    let volume_key = VolumeKey::from_bytes(key);
    key.zeroize();
    Ok(volume_key)
}

fn too_long() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the passphrase is longer than {MAX_SECRET} bytes"),
    )
}

/// Locks `buf` in memory so it is never written to swap, and carries on with a warning
/// when the system does not permit it.
fn lock(buf: &[u8]) {
    // SAFETY: the range is one live allocation; mlock changes only how it is paged.
    let locked = unsafe { libc::mlock(buf.as_ptr().cast(), buf.len()) } == 0;
    if !locked {
        let err = io::Error::last_os_error();
        eprintln!("russet: warning: cannot lock the secret in memory: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passphrase_ends_at_the_first_newline() {
        let secret = Secret::read_line(&b"pass word\nrest"[..]).unwrap();
        assert_eq!(secret.as_bytes(), b"pass word");
        let secret = Secret::read_line(&b"no newline"[..]).unwrap();
        assert_eq!(secret.as_bytes(), b"no newline");
    }

    #[test]
    fn a_passphrase_longer_than_the_buffer_is_refused() {
        let long = vec![b'x'; MAX_SECRET + 1];
        assert!(Secret::read_line(&long[..]).is_err());
    }
}
