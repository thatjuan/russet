//! A before-image journal. Fixed areas are captured before the first write and
//! ordinary blocks on first touch, so even overwritten free space is restored.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use log::debug;
use russet_core::device::AlignedBuf;
use russet_core::ondisk::object::TYPE_NX_SUPERBLOCK;
use russet_core::ondisk::superblock::NX_MAGIC;
use russet_core::ondisk::{ApfsSuperblock, NxSuperblock};
use russet_core::{BlockDevice, Container, FileDevice, WritableDevice, checksum};
use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::layout::Layout;
use super::{Error, Partition};

const MAGIC: [u8; 8] = *b"RUSSET01";
const BLOCK: u64 = 1;
const CHECKPOINT: u64 = 2;
const RESTORE: u64 = 3;

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy)]
#[repr(C)]
struct Header {
    checksum: U64,
    magic: [u8; 8],
    uuid: [u8; 16],
    xid: U64,
    block_count: U64,
    partition_offset: U64,
    block_size: U32,
    reserved: U32,
    /// Start/end pairs for the descriptor ring, data ring, pool and pool bitmap.
    fixed: [[U64; 2]; 4],
}

impl Header {
    fn fixed(&self) -> [Range<u64>; 5] {
        let [d, t, p, b] = self.fixed.map(|[start, end]| start.get()..end.get());
        [0..1, d, t, p, b]
    }
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy)]
#[repr(C)]
struct Record {
    checksum: U64,
    kind: U64,
    id: U64,
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy)]
#[repr(C)]
struct AnchorData {
    nx_checksum: U64,
    volume_checksum: U64,
}

pub(super) struct Anchor {
    xid: u64,
    writer_xid: u64,
    data: AnchorData,
}

impl Anchor {
    pub fn new(xid: u64, nx: &[u8], volume: &ApfsSuperblock) -> Result<Self, Error> {
        let (sb, _) = NxSuperblock::ref_from_prefix(nx)
            .map_err(|_| Error::Invalid("authorization superblock"))?;
        let stamp = volume
            .modified_by
            .first()
            .ok_or(Error::Invalid("writer history"))?;
        if !stamp.id.starts_with(b"russet (") || volume.header.xid.get() != xid {
            return Err(Error::Invalid("missing russet writer stamp"));
        }
        Ok(Self {
            xid,
            writer_xid: stamp.last_xid.get(),
            data: AnchorData {
                nx_checksum: sb.header.checksum,
                volume_checksum: volume.header.checksum,
            },
        })
    }
}

pub(super) struct Journal {
    file: File,
    saved: BTreeSet<u64>,
    starting_xid: u64,
}

impl Journal {
    pub fn create<D: WritableDevice>(
        path: &Path,
        container: &Container,
        disk: &Partition<D>,
        layout: &Layout,
    ) -> Result<Self, Error> {
        match File::open(path) {
            Ok(mut previous) => {
                let saved = Saved::load(&mut previous, disk)?;
                if saved.restoring {
                    return Err(Error::Rollback(
                        "finish the interrupted rollback before writing this image",
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut temp = path.as_os_str().to_os_string();
        temp.push(format!(
            ".tmp.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let temp = PathBuf::from(temp);
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)?;
        let result = Self::capture(file, container, disk.offset, layout).and_then(|journal| {
            fs::rename(&temp, path)?;
            sync_parent(path)?;
            Ok(journal)
        });
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    fn capture(
        mut file: File,
        container: &Container,
        offset: u64,
        layout: &Layout,
    ) -> Result<Self, Error> {
        let [_, descriptor, data, pool, bitmap] = layout.fixed();
        let mut header = Header {
            checksum: 0.into(),
            magic: MAGIC,
            uuid: container.uuid(),
            xid: container.xid().into(),
            block_count: container.block_count().into(),
            partition_offset: offset.into(),
            block_size: container.block_size().into(),
            reserved: 0.into(),
            fixed: [descriptor, data, pool, bitmap].map(|r| [r.start.into(), r.end.into()]),
        };
        super::stamp(header.as_mut_bytes())?;
        file.write_all(header.as_bytes())?;
        let mut journal = Self {
            file,
            saved: BTreeSet::new(),
            starting_xid: container.xid(),
        };
        for range in layout.fixed() {
            debug!("save rollback blocks {}..{}", range.start, range.end);
            journal.save_blocks(container, range)?;
        }
        journal.file.sync_all()?;
        Ok(journal)
    }

    pub fn save(
        &mut self,
        container: &Container,
        ranges: impl IntoIterator<Item = Range<u64>>,
    ) -> Result<(), Error> {
        let mut changed = false;
        for range in ranges {
            changed |= self.save_blocks(container, range)?;
        }
        if changed {
            self.file.sync_all()?;
        }
        Ok(())
    }

    fn save_blocks(&mut self, container: &Container, range: Range<u64>) -> Result<bool, Error> {
        let mut changed = false;
        for block in range {
            if self.saved.insert(block) {
                let bytes = container.blocks().read(
                    block,
                    container.block_size() as usize,
                    "rollback before-image",
                )?;
                append(&mut self.file, BLOCK, block, &bytes)?;
                changed = true;
            }
        }
        Ok(changed)
    }

    pub fn authorize(&mut self, anchor: Anchor) -> Result<(), Error> {
        if anchor.writer_xid <= self.starting_xid || anchor.writer_xid > anchor.xid {
            return Err(Error::Invalid(
                "russet writer stamp does not belong to this session",
            ));
        }
        append(
            &mut self.file,
            CHECKPOINT,
            anchor.xid,
            anchor.data.as_bytes(),
        )?;
        self.file.sync_all()?;
        Ok(())
    }
}

fn append(file: &mut File, kind: u64, id: u64, data: &[u8]) -> Result<(), Error> {
    let record = Record {
        checksum: 0.into(),
        kind: kind.into(),
        id: id.into(),
    };
    let mut bytes = record.as_bytes().to_vec();
    bytes.extend_from_slice(data);
    super::stamp(&mut bytes)?;
    file.write_all(&bytes)?;
    Ok(())
}

/// The sidecar beside an image. Its name includes the image's extension.
pub fn rollback_path(image: &Path) -> PathBuf {
    let mut path = image.as_os_str().to_os_string();
    path.push(".russet-rollback");
    PathBuf::from(path)
}

fn sync_parent(path: &Path) -> Result<(), Error> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// Restores the saved blocks of a completed or interrupted russet session. The
/// sidecar is removed after the restored image and its checkpoint verify.
pub fn rollback_image(image: &Path) -> Result<u64, Error> {
    if !fs::metadata(image)?.is_file() {
        return Err(Error::Rollback("rollback requires an image file"));
    }
    let disk = Partition::open(Arc::new(FileDevice::open_image_rw(image)?))?;
    let path = rollback_path(image);
    restore(disk, &path)
}

/// The journal on the host disk. Serializes sessions on copies of a container
/// that share its UUID, even if the copies are on different devices.
#[cfg(target_os = "linux")]
pub struct DeviceJournal {
    path: PathBuf,
    _lock: File,
}

#[cfg(target_os = "linux")]
impl DeviceJournal {
    pub fn open(uuid: &[u8; 16]) -> Result<Self, Error> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};

        let base = Path::new("/var/lib/russet");
        let dir = base.join("rollback");
        for path in [base, &dir] {
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => sync_parent(path)?,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err.into()),
            }
            let meta = fs::symlink_metadata(path)?;
            if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return Err(Error::Rollback(
                    "the device rollback directory is not root-owned and protected",
                ));
            }
        }
        let uuid = russet_core::container::uuid_string(uuid);
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(format!("{uuid}.lock")))?;
        lock.try_lock().map_err(|err| match err {
            fs::TryLockError::WouldBlock => {
                Error::Rollback("another session holds this container's rollback file")
            }
            fs::TryLockError::Error(err) => err.into(),
        })?;
        Ok(Self {
            path: dir.join(format!("{uuid}.bin")),
            _lock: lock,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Restores a Linux device under an exclusive claim. Read just block zero to
/// find the journal when possible: a partially restored checkpoint may not open.
#[cfg(target_os = "linux")]
pub fn rollback_block(path: &Path, dev: u64) -> Result<u64, Error> {
    let disk = Partition::open(Arc::new(FileDevice::open_block_rw(path, dev)?))?;
    let uuid = match block_zero_uuid(disk.as_ref()) {
        Some(uuid) => uuid,
        None => {
            Container::open_recovering_block_zero(Arc::clone(&disk) as Arc<dyn BlockDevice>)?.uuid()
        }
    };
    let journal = DeviceJournal::open(&uuid)?;
    restore(disk, journal.path())
}

#[cfg(target_os = "linux")]
fn block_zero_uuid(disk: &dyn BlockDevice) -> Option<[u8; 16]> {
    let mut head = AlignedBuf::zeroed(russet_core::device::ALIGN);
    disk.read_at(0, &mut head).ok()?;
    let (nx, _) = NxSuperblock::ref_from_prefix(&head).ok()?;
    let size = nx.block_size.get() as usize;
    if nx.magic.get() != NX_MAGIC
        || nx.header.kind() != TYPE_NX_SUPERBLOCK
        || !(4096..=65536).contains(&size)
        || !size.is_power_of_two()
    {
        return None;
    }
    let uuid = nx.uuid;
    if size != head.len() {
        head = AlignedBuf::zeroed(size);
        disk.read_at(0, &mut head).ok()?;
    }
    checksum::verify(&head).then_some(uuid)
}

pub(super) fn restore<D: WritableDevice + 'static>(
    disk: Arc<Partition<D>>,
    path: &Path,
) -> Result<u64, Error> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let journal = Saved::load(&mut file, &disk)?;
    journal.verify_image(&disk)?;
    if !journal.restoring {
        // A partial trailing record may be left by a crash before it was synced.
        // Such a record never authorized an image write.
        file.set_len(journal.end)?;
        file.seek(SeekFrom::Start(journal.end))?;
        append(&mut file, RESTORE, 0, &[])?;
        file.sync_all()?;
    }

    let [zero, descriptor, data, pool, bitmap] = journal.header.fixed();
    let fixed = [&zero, &descriptor, &data, &pool, &bitmap];
    let ordinary = journal
        .blocks
        .keys()
        .copied()
        .filter(|block| !fixed.iter().any(|r| r.contains(block)));
    let order = ordinary
        .chain(pool.clone())
        .chain(bitmap.clone())
        .chain(data.clone())
        .chain(descriptor.clone())
        .chain(zero.clone());
    let bs = u64::from(journal.header.block_size.get());
    let mut bytes = AlignedBuf::zeroed(bs as usize);
    for block in order {
        let at = journal
            .blocks
            .get(&block)
            .ok_or(Error::Rollback("missing before-image"))?;
        file.seek(SeekFrom::Start(*at))?;
        file.read_exact(&mut bytes)?;
        debug!("restore container block {block}");
        disk.write_at(block.saturating_mul(bs), &bytes)?;
    }
    disk.flush()?;
    let reopened = Container::open(disk as Arc<dyn BlockDevice>)?;
    if reopened.xid() != journal.header.xid.get() || reopened.uuid() != journal.header.uuid {
        return Err(Error::Rollback(
            "restored checkpoint differs from the saved one",
        ));
    }
    fs::remove_file(path)?;
    sync_parent(path)?;
    Ok(reopened.xid())
}

struct Saved {
    header: Header,
    blocks: BTreeMap<u64, u64>,
    anchors: BTreeMap<u64, AnchorData>,
    restoring: bool,
    end: u64,
}

impl Saved {
    fn load<D: WritableDevice>(file: &mut File, disk: &Partition<D>) -> Result<Self, Error> {
        let mut bytes = [0; size_of::<Header>()];
        file.read_exact(&mut bytes)?;
        let (header, _) =
            Header::read_from_prefix(&bytes).map_err(|_| Error::Rollback("invalid header"))?;
        let size = u64::from(header.block_size.get());
        let blocks = header.block_count.get();
        if header.magic != MAGIC
            || !checksum::verify(&bytes)
            || !size.is_power_of_two()
            || !(4096..=65536).contains(&size)
            || header.partition_offset.get() != disk.offset
            || blocks.checked_mul(size).is_none_or(|len| len > disk.len())
        {
            return Err(Error::Rollback("invalid header or image geometry"));
        }
        let mut fixed = header.fixed();
        fixed.sort_unstable_by_key(|r| r.start);
        let mut end = 0;
        for range in fixed {
            if range.is_empty() || range.start < end || range.end > blocks {
                return Err(Error::Rollback(
                    "fixed areas overlap or lie outside the image",
                ));
            }
            end = range.end;
        }
        let mut saved = Self {
            header,
            blocks: BTreeMap::new(),
            anchors: BTreeMap::new(),
            restoring: false,
            end: size_of::<Header>() as u64,
        };
        let file_len = file.metadata()?.len();
        let mut header_bytes = [0; size_of::<Record>()];
        let mut record_bytes = Vec::with_capacity(header_bytes.len().saturating_add(size as usize));
        while file_len.saturating_sub(saved.end) >= header_bytes.len() as u64 {
            file.read_exact(&mut header_bytes)?;
            let (record, _) = Record::read_from_prefix(&header_bytes)
                .map_err(|_| Error::Rollback("invalid record"))?;
            let id = record.id.get();
            let kind = record.kind.get();
            let bytes = match kind {
                BLOCK => size as usize,
                CHECKPOINT => size_of::<AnchorData>(),
                RESTORE => 0,
                _ => return Err(Error::Rollback("unknown record kind")),
            };
            let payload = saved.end.saturating_add(header_bytes.len() as u64);
            let end = payload.saturating_add(bytes as u64);
            if end > file_len {
                break;
            }
            record_bytes.clear();
            record_bytes.extend_from_slice(&header_bytes);
            record_bytes.resize(header_bytes.len().saturating_add(bytes), 0);
            let data = record_bytes
                .get_mut(header_bytes.len()..)
                .ok_or(Error::Rollback("short payload"))?;
            file.read_exact(data)?;
            if !checksum::verify(&record_bytes) || saved.restoring {
                return Err(Error::Rollback(
                    "bad checksum or record after the restore marker",
                ));
            }
            match kind {
                BLOCK if id < blocks && saved.blocks.insert(id, payload).is_none() => {}
                CHECKPOINT if id > saved.header.xid.get() => {
                    let bytes = record_bytes
                        .get(header_bytes.len()..)
                        .ok_or(Error::Rollback("short anchor"))?;
                    let (anchor, _) = AnchorData::read_from_prefix(bytes)
                        .map_err(|_| Error::Rollback("invalid checkpoint anchor"))?;
                    if saved.anchors.insert(id, anchor).is_some() {
                        return Err(Error::Rollback("repeated checkpoint anchor"));
                    }
                }
                RESTORE if id == 0 && !saved.anchors.is_empty() => saved.restoring = true,
                _ => return Err(Error::Rollback("invalid or repeated record")),
            }
            saved.end = end;
        }
        if !saved
            .header
            .fixed()
            .into_iter()
            .flatten()
            .all(|b| saved.blocks.contains_key(&b))
        {
            return Err(Error::Rollback("the journal is missing a fixed block"));
        }
        Ok(saved)
    }

    fn verify_image<D: WritableDevice + 'static>(
        &self,
        disk: &Arc<Partition<D>>,
    ) -> Result<(), Error> {
        let [zero, descriptor, ..] = self.header.fixed();
        let bs = u64::from(self.header.block_size.get());
        let mut bytes = AlignedBuf::zeroed(bs as usize);
        let mut identity = false;
        let mut newest = 0;
        // Look at the raw ring even on a retry: a partial restore may have already
        // replaced the new checkpoint's ordinary objects. An unknown newer NX
        // superblock always refuses rollback, even if its object map will not open.
        for block in zero.chain(descriptor) {
            disk.read_at(block.saturating_mul(bs), &mut bytes)?;
            let Ok((nx, _)) = NxSuperblock::ref_from_prefix(&bytes) else {
                continue;
            };
            if nx.magic.get() != NX_MAGIC
                || nx.header.kind() != TYPE_NX_SUPERBLOCK
                || !checksum::verify(&bytes)
            {
                continue;
            }
            if nx.uuid != self.header.uuid
                || nx.block_count != self.header.block_count
                || nx.block_size != self.header.block_size
            {
                return Err(Error::Rollback(
                    "the image does not match the saved container",
                ));
            }
            identity = true;
            let xid = nx.header.xid.get();
            newest = newest.max(xid);
            if xid > self.header.xid.get()
                && !self
                    .anchors
                    .get(&xid)
                    .is_some_and(|anchor| anchor.nx_checksum == nx.header.checksum)
            {
                return Err(Error::Rollback(
                    "a checkpoint was written outside this russet session",
                ));
            }
        }
        if !identity {
            return Err(Error::Rollback(
                "no verified superblock matches the saved image",
            ));
        }
        if self.restoring {
            return Ok(());
        }
        let anchor = self.anchors.get(&newest).ok_or(Error::Rollback(
            "newest checkpoint was not written by this russet session",
        ))?;
        let current =
            Container::open_recovering_block_zero(Arc::clone(disk) as Arc<dyn BlockDevice>)?;
        let volumes = current.volume_superblocks()?;
        let [(_, volume)] = volumes.as_slice() else {
            return Err(Error::Rollback("expected one volume"));
        };
        let stamp = volume
            .modified_by
            .first()
            .ok_or(Error::Rollback("no writer stamp"))?;
        if current.xid() != newest
            || current.superblock().header.checksum != anchor.nx_checksum
            || volume.header.checksum != anchor.volume_checksum
            || !stamp.id.starts_with(b"russet (")
            || stamp.last_xid.get() <= self.header.xid.get()
            || stamp.last_xid.get() > newest
            || Layout::read(&current)?.fixed() != self.header.fixed()
        {
            return Err(Error::Rollback(
                "newest checkpoint does not match this russet session",
            ));
        }
        Ok(())
    }
}
