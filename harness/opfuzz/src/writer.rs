use std::sync::Arc;

use russet_core::check::Created;
use russet_core::ondisk::catalog::{DREC_TYPE_MASK, DT_DIR, DT_FIFO, DT_LNK, ROOT_DIR_INO_NUM};
use russet_core::{Container, InodeId};
use russet_model::Op;
use russet_model::content::data;
use russet_write::commit::{self, Session};
use russet_write::ops;
use russet_write::txn::Txn;

use crate::image::Disk;

const ROOT: InodeId = InodeId(ROOT_DIR_INO_NUM);
const NOW: u64 = 1_795_000_000_000_000_000;

pub(crate) struct Writer {
    session: Session<Disk>,
    tx: Option<Txn>,
    created: Vec<Created>,
    floor: u64,
}

impl Writer {
    pub fn new(disk: Arc<Disk>, floor: u64) -> Result<Self, commit::Error> {
        Ok(Self {
            session: Session::test_device(disk)?,
            tx: None,
            created: Vec::new(),
            floor,
        })
    }

    pub fn container(&self) -> &Arc<Container> {
        self.session.committed()
    }

    pub fn refusals(&self) -> u64 {
        self.session.guard_refusals()
    }

    fn tx(&mut self) -> Result<&mut Txn, commit::Error> {
        if self.tx.is_none() {
            self.tx = Some(self.session.begin_with_floor(self.floor)?);
        }
        self.tx
            .as_mut()
            .ok_or(commit::Error::Invalid("missing current transaction"))
    }

    pub fn apply(&mut self, op: &Op, plant: bool) -> Result<(), i32> {
        self.tx().map_err(|_| libc::EIO)?;
        let tx = self.tx.as_mut().ok_or(libc::EIO)?;
        let errno = |e: ops::Error| e.errno();
        match op {
            Op::Create { path, mode } => {
                let (dir, name) = split(tx, path)?;
                ops::create(tx, &mut self.created, dir, name, *mode, NOW).map_err(errno)?;
                if plant {
                    // Simulate forgetting the file counter while staging a create.
                    tx.volume_counters_mut().files -= 1;
                }
                Ok(())
            }
            Op::Mkdir { path, mode } => {
                let (dir, name) = split(tx, path)?;
                ops::mkdir(tx, &mut self.created, dir, name, *mode, NOW)
                    .map_err(errno)
                    .map(drop)
            }
            Op::Symlink { path, target } => {
                let (dir, name) = split(tx, path)?;
                ops::symlink(tx, &mut self.created, dir, name, target.as_bytes(), NOW)
                    .map_err(errno)
                    .map(drop)
            }
            Op::Write {
                path,
                offset,
                len,
                seed,
            } => {
                let (id, kind) = resolve(tx, path)?;
                match kind {
                    DT_DIR => return Err(libc::EISDIR),
                    DT_LNK => return Err(libc::ELOOP),
                    DT_FIFO => return Err(libc::EINVAL),
                    _ => {}
                }
                let bytes = data(*seed, *len);
                let count = ops::write(
                    &mut self.session,
                    tx,
                    &mut self.created,
                    id,
                    *offset,
                    &bytes,
                    NOW,
                )
                .map_err(errno)?;
                if count == bytes.len() {
                    Ok(())
                } else {
                    Err(libc::EIO)
                }
            }
            Op::Fsync { path } => {
                let (_, kind) = resolve(tx, path)?;
                if kind == DT_LNK {
                    Err(libc::ELOOP)
                } else {
                    Ok(())
                }
            }
            _ => Err(libc::EOPNOTSUPP),
        }
    }

    pub fn commit(&mut self) -> Result<bool, commit::Error> {
        let Some(tx) = self.tx.take().filter(|tx| !tx.is_empty()) else {
            return Ok(false);
        };
        let prepared = self.session.prepare(tx, NOW)?;
        self.session.commit(prepared, &self.created, &[])?;
        self.created.clear();
        Ok(true)
    }

    pub fn close(&mut self) -> Result<(), commit::Error> {
        self.session.close_clean()
    }
}

fn split<'path>(tx: &Txn, path: &'path str) -> Result<(InodeId, &'path [u8]), i32> {
    if path.is_empty() {
        return Err(libc::ENOENT);
    }
    let Some((parent, name)) = path.rsplit_once('/') else {
        return Ok((ROOT, path.as_bytes()));
    };
    let (id, kind) = resolve(tx, parent)?;
    if kind != DT_DIR {
        return Err(libc::ENOTDIR);
    }
    Ok((id, name.as_bytes()))
}

fn resolve(tx: &Txn, path: &str) -> Result<(InodeId, u16), i32> {
    let (mut id, mut kind) = (ROOT, DT_DIR);
    for name in path.split('/') {
        if kind != DT_DIR {
            return Err(libc::ENOTDIR);
        }
        let entry = ops::lookup(tx, id, name.as_bytes())
            .map_err(|e| e.errno())?
            .ok_or(libc::ENOENT)?;
        id = InodeId(entry.file_id.get());
        kind = entry.flags.get() & DREC_TYPE_MASK;
    }
    Ok((id, kind))
}
