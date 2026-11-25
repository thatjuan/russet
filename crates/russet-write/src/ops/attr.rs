//! `setattr` of mode and times on an inode, as macOS changes them
//! (`docs/format/census/chmod.md`, `utimens.md`): the fields asked for and the change
//! time, without moving the write generation counter, and with the creation time
//! following a modification time set before it. On a file with data written in the same
//! transaction, the times set here win over the write's when the data is staged.

use russet_core::catalog::key_header;
use russet_core::check::Created;
use russet_core::ondisk::catalog::{InodeVal, S_IFMT, TYPE_INODE};
use russet_core::{Inode, InodeId};
use zerocopy::FromBytes;

use super::Error;
use crate::txn::Txn;

/// The attributes a `setattr` changes; `None` leaves one as it is. Times are
/// nanoseconds since 1970.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttrChange {
    /// Permission bits; the type bits are kept.
    pub mode: Option<u16>,
    pub atime: Option<u64>,
    pub mtime: Option<u64>,
}

/// Stages `change` on inode `id` at time `now` and returns the inode as the reader will
/// then see it. The caller decides whether the inode may change; an inode created in
/// this transaction has its entry in `staged` updated to match.
pub fn setattr(
    tx: &mut Txn,
    staged: &mut [Created],
    id: InodeId,
    change: AttrChange,
    now: u64,
) -> Result<Inode, Error> {
    let key = key_header(id.0, TYPE_INODE);
    let mut value = tx
        .catalog()
        .get(&key)?
        .and_then(|r| r.value)
        .ok_or(Error::NotFound)?;
    let (raw, _) =
        InodeVal::mut_from_prefix(&mut value).map_err(|_| Error::Corrupt("inode record"))?;
    if let Some(mode) = change.mode {
        raw.mode = ((raw.mode.get() & S_IFMT) | (mode & !S_IFMT)).into();
    }
    if let Some(atime) = change.atime {
        raw.access_time = atime.into();
    }
    if let Some(mtime) = change.mtime {
        raw.mod_time = mtime.into();
        if mtime < raw.create_time.get() {
            raw.create_time = mtime.into();
        }
    }
    raw.change_time = now.into();
    let mut inode = russet_core::catalog::decode_inode(id, &value, 0)
        .map_err(|_| Error::Corrupt("inode record"))?;
    tx.catalog_mut().replace(&key, Some(value))?;
    // Data written in this transaction keeps its size and allocation, and the times
    // set here, when the transaction stages it.
    super::file::set_times(tx, id, change.mtime, now);
    if let Some(data) = super::staged_data(tx, id) {
        inode.size = data.size;
        inode.allocated = data.allocated;
        inode.sparse_bytes = data.sparse_bytes;
        inode.mtime_ns = i64::try_from(data.modified_at_ns).map_err(|_| Error::Overflow)?;
    }
    if let Some(created) = staged.iter_mut().find(|c| c.inode.id == id) {
        created.inode = inode.clone();
    }
    Ok(inode)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use russet_core::{MemDevice, Volume};

    use super::*;
    use crate::commit::Session;
    use crate::ops::create;

    fn plain_ci() -> Vec<u8> {
        let gz: &[u8] = include_bytes!("../../../../fixtures/out/plain-ci.img.gz");
        let mut image = Vec::new();
        flate2::read::GzDecoder::new(gz)
            .read_to_end(&mut image)
            .unwrap();
        image
    }

    const NOW: u64 = 1_795_600_000_000_000_000;

    #[test]
    fn mode_and_times_change_as_macos_changes_them() {
        let mut session = Session::dry_run(MemDevice::new(plain_ci())).unwrap();
        let mut tx = session.begin().unwrap();
        let mut staged = Vec::new();
        let root = InodeId(2);
        let id = create(&mut tx, &mut staged, root, b"f", 0o644, NOW).unwrap();
        let early = 946_782_245_000_000_000; // 2000-01-02 03:04:05
        let change = AttrChange {
            mode: Some(0o600),
            atime: Some(early),
            mtime: Some(early),
        };
        let inode = setattr(&mut tx, &mut staged, id, change, NOW + 1).unwrap();
        assert_eq!(inode.mode, 0o100600);
        assert_eq!(
            (inode.mtime_ns, inode.crtime_ns),
            (early as i64, early as i64)
        );
        assert_eq!(inode.ctime_ns, (NOW + 1) as i64);
        let prepared = session.prepare(tx, NOW + 1).unwrap();
        session.commit(prepared, &staged, &[]).unwrap();
        let container = session.committed().clone();
        let info = container.volumes().unwrap().remove(0);
        let v = Volume::open(container, &info, None, None).unwrap();
        assert_eq!(v.inode(id).unwrap(), inode);
        let raw = v
            .catalog()
            .get(&key_header(id.0, TYPE_INODE))
            .unwrap()
            .unwrap();
        let (raw, _) = InodeVal::ref_from_prefix(&raw).unwrap();
        assert_eq!(raw.write_generation_counter.get(), 1);
    }

    #[test]
    fn times_set_after_a_write_in_the_same_transaction_survive_it() {
        let mut session = Session::dry_run(MemDevice::new(plain_ci())).unwrap();
        let mut tx = session.begin().unwrap();
        let mut staged = Vec::new();
        let id = create(&mut tx, &mut staged, InodeId(2), b"f", 0o644, NOW).unwrap();
        crate::ops::write(&mut session, &mut tx, &mut staged, id, 0, b"hello", NOW + 1).unwrap();
        let early = 946_782_245_000_000_000;
        let change = AttrChange {
            mtime: Some(early),
            ..AttrChange::default()
        };
        let inode = setattr(&mut tx, &mut staged, id, change, NOW + 2).unwrap();
        assert_eq!((inode.size, inode.mtime_ns), (5, early as i64));
        let prepared = session.prepare(tx, NOW + 2).unwrap();
        session.commit(prepared, &staged, &[]).unwrap();
        let container = session.committed().clone();
        let info = container.volumes().unwrap().remove(0);
        let v = Volume::open(container, &info, None, None).unwrap();
        let read = v.inode(id).unwrap();
        assert_eq!(
            (read.size, read.mtime_ns, read.ctime_ns),
            (5, early as i64, (NOW + 2) as i64)
        );
    }
}
