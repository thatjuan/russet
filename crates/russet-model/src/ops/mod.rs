//! The operation language shared by the fuzzer, the crash tests and the macOS harness:
//! one `Op` per line of text, and a seeded generator of sequences.
//!
//! Paths are relative to the volume root, components joined by `/`, never through a
//! symlink. Every operation acts on the object its path names and does not follow a
//! final symlink: a harness opens with `O_NOFOLLOW` and uses the `*at` calls with
//! `AT_SYMLINK_NOFOLLOW`. Contents come from `content::data(seed, len)`. Attribute names
//! are the names stored on the volume; the harness maps them to its platform's
//! namespace.

mod generate;

pub use generate::{
    Operation, generate, generate_from, generate_from_macos, generate_from_subset, generate_sweep,
};
use serde::{Deserialize, Serialize};

/// One operation on a mounted volume.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Op {
    Create {
        path: String,
        mode: u16,
    },
    Mkdir {
        path: String,
        mode: u16,
    },
    Symlink {
        path: String,
        target: String,
    },
    /// `mknod` of a FIFO, a socket (as `bind` makes one), or a character or block device
    /// node with device number `major`, `minor`.
    Mknod {
        path: String,
        kind: NodeKind,
        mode: u16,
        #[serde(default)]
        major: u32,
        #[serde(default)]
        minor: u32,
    },
    /// `data(seed, len)` at `offset`.
    Write {
        path: String,
        offset: u64,
        len: u64,
        seed: u64,
    },
    Truncate {
        path: String,
        size: u64,
    },
    /// `data(seed, len)` as the value of attribute `name`.
    Setxattr {
        path: String,
        name: String,
        len: u64,
        seed: u64,
    },
    Removexattr {
        path: String,
        name: String,
    },
    Chmod {
        path: String,
        mode: u16,
    },
    Utimens {
        path: String,
        atime_ns: i64,
        mtime_ns: i64,
    },
    /// `lchown`; `None` leaves that id, as `-1` does.
    Chown {
        path: String,
        uid: Option<u32>,
        gid: Option<u32>,
    },
    Rename {
        from: String,
        to: String,
    },
    Unlink {
        path: String,
    },
    Rmdir {
        path: String,
    },
    /// A hard link at `to` to the object at `from`.
    Link {
        from: String,
        to: String,
    },
    /// `fsync` on a file, `fsyncdir` on a directory.
    Fsync {
        path: String,
    },
    /// `open` for reading, keeping the descriptor. Descriptors are numbered from 0 in
    /// the order they open, counting since the last remount, which closes them all.
    Open {
        path: String,
    },
    /// `close` of descriptor `handle`.
    Close {
        handle: u32,
    },
    /// Wait for a commit of everything done so far (a `syncfs`).
    Commit,
    /// Unmount and mount again: everything is then pre-existing.
    Remount,
}

impl Op {
    /// The op as one line of text, without the newline.
    pub fn to_line(&self) -> String {
        // Serialising these types cannot fail: no maps with non-string keys, no floats.
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn parse(line: &str) -> serde_json::Result<Self> {
        serde_json::from_str(line)
    }

    /// The path an op acts on, for those that have one (the source, for two-path ops).
    pub fn path(&self) -> Option<&str> {
        match self {
            Op::Create { path, .. }
            | Op::Mkdir { path, .. }
            | Op::Symlink { path, .. }
            | Op::Mknod { path, .. }
            | Op::Write { path, .. }
            | Op::Truncate { path, .. }
            | Op::Setxattr { path, .. }
            | Op::Removexattr { path, .. }
            | Op::Chmod { path, .. }
            | Op::Utimens { path, .. }
            | Op::Chown { path, .. }
            | Op::Unlink { path }
            | Op::Rmdir { path }
            | Op::Fsync { path }
            | Op::Open { path } => Some(path),
            Op::Rename { from, .. } | Op::Link { from, .. } => Some(from),
            Op::Commit | Op::Remount | Op::Close { .. } => None,
        }
    }
}

/// What `Op::Mknod` makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    Fifo,
    Socket,
    Chardev,
    Blockdev,
}

impl std::fmt::Display for Op {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ops_are_one_line_each() {
        let ops = [
            Op::Write {
                path: "a/b c\n".into(),
                offset: 4095,
                len: 2,
                seed: 9,
            },
            Op::Commit,
            Op::Rename {
                from: "caf\u{e9}".into(),
                to: "x".into(),
            },
        ];
        for op in ops {
            let line = op.to_line();
            assert!(!line.contains('\n'), "{line}");
            assert_eq!(Op::parse(&line).unwrap(), op);
        }
        assert_eq!(Op::Commit.to_line(), r#"{"op":"commit"}"#);
    }
}
