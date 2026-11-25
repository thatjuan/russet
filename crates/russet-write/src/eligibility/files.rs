//! The per-file rules of WRITE-DESIGN.md "What a read-write mount accepts", which the
//! writer asks before it changes an inode, creates under a directory or stores a name.
//! They hold on every writable mount, whatever the volume-level decision was.

use russet_core::names::NameRule;
use russet_core::ondisk::catalog::InodeVal;

use super::unicode14::ASSIGNED_BY_14;

/// `bsd_flags`: the file's data lives elsewhere and a file provider fetches it on demand
/// (`SF_DATALESS` in macOS's `sys/stat.h`).
pub const SF_DATALESS: u32 = 0x4000_0000;
/// `internal_flags`: the directory keeps a directory-statistics record, which every
/// change beneath it must update. Subdirectories inherit it.
pub const INODE_MAINTAIN_DIR_STATS: u64 = 0x0000_0002;
/// `internal_flags`: the directory where statistics gathering started.
pub const INODE_DIR_STATS_ORIGIN: u64 = 0x0000_0004;
/// `internal_flags`: the purge system may delete the file.
pub const INODE_IS_PURGEABLE: u64 = 0x0008_0000;
/// `internal_flags`: the file is waiting to become purgeable.
pub const INODE_WANTS_TO_BE_PURGEABLE: u64 = 0x0010_0000;

/// Whether the writer may change `inode`'s content, size, attributes or entries. Dataless
/// and purgeable files are left to the file provider and the purge system, which keep
/// records of their own about them.
pub fn may_modify(inode: &InodeVal) -> bool {
    let purgeable = INODE_IS_PURGEABLE | INODE_WANTS_TO_BE_PURGEABLE;
    inode.bsd_flags.get() & SF_DATALESS == 0 && inode.internal_flags.get() & purgeable == 0
}

/// Whether the writer may create or rename an entry into directory `dir`. A directory
/// that maintains statistics is refused until its record is understood, since a change
/// beneath it that leaves the record behind is a fault `fsck_apfs` reports.
pub fn may_create_in(dir: &InodeVal) -> bool {
    let stats = INODE_MAINTAIN_DIR_STATS | INODE_DIR_STATS_ORIGIN;
    dir.internal_flags.get() & stats == 0
}

/// Whether a create or rename may store `name` on a volume comparing names by `rule`:
/// whether russet's canonical form and hash of it are certainly the ones macOS computes.
///
/// macOS folds with tables at Unicode 14 or later, at a version it does not publish
/// (`docs/format/names.md`, issue 23); russet's are at 16.0 for case folding and 18.0
/// for normalization. Unicode's stability policies freeze the decomposition, combining
/// class and case folding of a character once it is assigned, so the two agree on every
/// character assigned by 14.0. A name with any later or unassigned character, or one
/// that is not UTF-8, is refused on a volume that hashes names. On a volume that compares
/// bytes, every name is fine.
pub fn name_ok(rule: NameRule, name: &[u8]) -> bool {
    if !rule.hashed() {
        return true;
    }
    std::str::from_utf8(name).is_ok_and(|name| name.chars().all(assigned_by_14))
}

fn assigned_by_14(c: char) -> bool {
    let c = u32::from(c);
    ASSIGNED_BY_14
        .binary_search_by(|&(start, end)| {
            if end < c {
                std::cmp::Ordering::Less
            } else if start > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerocopy::FromZeros;

    fn inode(bsd_flags: u32, internal_flags: u64) -> InodeVal {
        let mut inode = InodeVal::new_zeroed();
        inode.bsd_flags = bsd_flags.into();
        inode.internal_flags = internal_flags.into();
        inode
    }

    #[test]
    fn dataless_and_purgeable_files_are_not_modified() {
        assert!(may_modify(&inode(0x20, 0x8000)));
        assert!(!may_modify(&inode(SF_DATALESS, 0x8000)));
        assert!(!may_modify(&inode(0, INODE_IS_PURGEABLE)));
        assert!(!may_modify(&inode(0, INODE_WANTS_TO_BE_PURGEABLE)));
    }

    #[test]
    fn nothing_is_created_under_directory_statistics() {
        assert!(may_create_in(&inode(0, 0x8000)));
        assert!(!may_create_in(&inode(0, INODE_MAINTAIN_DIR_STATS)));
        assert!(!may_create_in(&inode(0, INODE_DIR_STATS_ORIGIN)));
    }

    #[test]
    fn names_need_characters_assigned_by_unicode_14() {
        let ci = NameRule::CaseInsensitive;
        // ASCII, é, ß, Georgian Mtavruli (11.0), Vithkuqi (14.0) and a CJK ideograph.
        for name in [
            "a.txt",
            "caf\u{e9}",
            "stra\u{df}e",
            "\u{1c90}",
            "\u{10597}",
            "\u{4e2d}",
        ] {
            assert!(name_ok(ci, name.as_bytes()), "{name}");
        }
        // Kawi (15.0), Garay (16.0), an unassigned code point, and bytes that are not UTF-8.
        for name in ["\u{11f00}", "\u{10d40}", "\u{0378}"] {
            assert!(!name_ok(ci, name.as_bytes()), "{name}");
            assert!(!name_ok(
                NameRule::NormalizationInsensitive,
                name.as_bytes()
            ));
            assert!(name_ok(NameRule::Exact, name.as_bytes()));
        }
        assert!(!name_ok(ci, b"\xff"));
        assert!(name_ok(NameRule::Exact, b"\xff"));
    }

    #[test]
    fn the_table_is_sorted_and_disjoint() {
        for pair in ASSIGNED_BY_14.windows(2) {
            assert!(pair[0].0 <= pair[0].1 && pair[0].1 + 1 < pair[1].0);
        }
        assert_eq!(ASSIGNED_BY_14.first(), Some(&(0, 0x377)));
    }
}
