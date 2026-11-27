//! Commit a prepared transaction in two flush groups and keep the pre-mount image
//! recoverable. Only the clean close writes the container superblock at block zero.

mod layout;
mod rollback;

use std::io;
use std::num::NonZeroU32;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use log::debug;
use russet_core::catalog::unlinked_name;
use russet_core::check::{
    self, Candidate, Created, Expectation, MainQueueRelease, Report, WrittenRange,
};
use russet_core::crypto::xts::first_unit;
use russet_core::device::{ALIGN, AlignedBuf, ReadWrite, check_write};
use russet_core::ondisk::catalog::PRIV_DIR_INO_NUM;
use russet_core::ondisk::object::TYPE_FS;
use russet_core::ondisk::{ApfsSuperblock, ObjHeader};
use russet_core::{
    BlockDevice, Container, FileDevice, InodeId, Volume, VolumeKey, WritableDevice, gpt,
};
use zerocopy::FromBytes;

use crate::alloc::{Allocator, SessionAllocation, free_space_floor};
use crate::device::{DryRunDevice, GuardDevice};
use crate::ops::{self, SessionCreated};
use crate::txn::{MountSession, Prepared, Txn};

use layout::{Checkpoint, Layout, stamp};
use rollback::{Anchor, Journal};
#[cfg(target_os = "linux")]
pub use rollback::{DeviceJournal, rollback_block};
pub use rollback::{rollback_image, rollback_path};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Read(#[from] russet_core::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Allocation(#[from] crate::alloc::Error),
    #[error(transparent)]
    Transaction(#[from] crate::txn::Error),
    #[error("invalid commit: {0}")]
    Invalid(&'static str),
    #[error("the new checkpoint would overlap the committed checkpoint")]
    RingFull,
    #[error("this session is read-only")]
    ReadOnly,
    #[error("pre-commit check failed: {0:?}")]
    Check(Report),
    #[error("starting checkpoint failed the full check: {0:?}")]
    InitialCheck(Report),
    #[error("rollback refused: {0}")]
    Rollback(&'static str),
}

/// A transaction that passed its check and both flushes. On a dry run the blocks
/// are visible to the session's reader through the in-memory overlay.
#[derive(Debug)]
pub struct CommitReport {
    pub xid: u64,
    pub superblock: u64,
    pub pre_publication_writes: Vec<(u64, u64)>,
    pub dry_run: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Release checked mount-time entries and retirements of reusable blocks from F+2.
    /// The harness can disable this to replay the earlier write gates.
    pub release_session_blocks: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            release_session_blocks: true,
        }
    }
}

/// One serialized writer for an exclusively held image. File and directory
/// operations can start a transaction from the current container, stage it with
/// `prepare`, and acknowledge waiters after `commit` returns successfully.
pub struct Session<D> {
    disk: Arc<GuardDevice<Partition<D>>>,
    current: Arc<Container>,
    mount: MountSession,
    latest: Option<AlignedBuf>,
    rollback_path: Option<PathBuf>,
    journal: Option<Journal>,
    read_only: bool,
    created: SessionCreated,
    allocation: Option<Arc<SessionAllocation>>,
    /// The volume key of an unlocked encrypted volume, and the volume's index for the
    /// checker. Zeroised when the session ends; never logged.
    key: Option<(usize, Arc<VolumeKey>)>,
}

impl Session<FileDevice<ReadWrite>> {
    pub fn open_image(image: &Path) -> Result<Self, Error> {
        Self::open_image_keyed(image, None)
    }

    /// `open_image` on a volume that may be encrypted, with its key (step B).
    pub fn open_image_keyed(image: &Path, key: Option<VolumeKey>) -> Result<Self, Error> {
        if !std::fs::metadata(image)?.is_file() {
            return Err(Error::Invalid("read-write sessions require an image file"));
        }
        let device = Arc::new(FileDevice::open_image_rw(image)?);
        Self::with_rollback_keyed(device, rollback_path(image), Options::default(), key)
    }
}

impl<D: BlockDevice + 'static> Session<DryRunDevice<D>> {
    pub fn dry_run(device: D) -> Result<Self, Error> {
        Self::dry_run_with_options(device, Options::default())
    }

    pub(crate) fn dry_run_with_options(device: D, options: Options) -> Result<Self, Error> {
        Self::new(Arc::new(DryRunDevice::new(device)), None, options, None)
    }
}

impl<D: WritableDevice + 'static> Session<D> {
    /// Runs the guarded writer on a private in-memory test device without a
    /// rollback file. Every write and flush still reaches the supplied device.
    #[cfg(feature = "crash")]
    pub fn test_device(device: Arc<D>) -> Result<Self, Error> {
        Self::test_device_with_options(device, Options::default())
    }

    #[cfg(feature = "crash")]
    pub fn test_device_with_options(device: Arc<D>, options: Options) -> Result<Self, Error> {
        Self::new(device, None, options, None)
    }

    /// `test_device_with_options` on a volume that may be encrypted, with its key.
    #[cfg(feature = "crash")]
    pub fn test_device_keyed(
        device: Arc<D>,
        options: Options,
        key: Option<VolumeKey>,
    ) -> Result<Self, Error> {
        Self::new(device, None, options, key)
    }

    /// Uses a device already held exclusively by the caller, for example an image
    /// opened by the eligibility check or a RecordingDevice in the test harness.
    pub fn with_rollback(device: Arc<D>, path: PathBuf) -> Result<Self, Error> {
        Self::with_rollback_options(device, path, Options::default())
    }

    /// Uses the caller's session policy after the caller has checked eligibility
    /// and taken the exclusive write hold.
    pub fn with_rollback_options(
        device: Arc<D>,
        path: PathBuf,
        options: Options,
    ) -> Result<Self, Error> {
        Self::new(device, Some(path), options, None)
    }

    /// `with_rollback_options` on a volume that may be encrypted, with its key (step B).
    pub fn with_rollback_keyed(
        device: Arc<D>,
        path: PathBuf,
        options: Options,
        key: Option<VolumeKey>,
    ) -> Result<Self, Error> {
        Self::new(device, Some(path), options, key)
    }

    fn new(
        device: Arc<D>,
        rollback_path: Option<PathBuf>,
        options: Options,
        key: Option<VolumeKey>,
    ) -> Result<Self, Error> {
        let partition = Partition::open(device)?;
        let initial = Arc::new(Container::open(
            Arc::clone(&partition) as Arc<dyn BlockDevice>
        )?);
        if initial.size() > partition.len() {
            return Err(Error::Invalid(
                "container extends past the image or partition",
            ));
        }
        let infos = initial.volumes()?;
        let [info] = infos.as_slice() else {
            return Err(Error::Invalid("expected a single volume"));
        };
        let key = key.map(|key| (info.index, Arc::new(key)));
        let report = check::full(&initial, &check_keys(&key));
        if !report.is_clean() || !report.notes.is_empty() {
            return Err(Error::InitialCheck(report));
        }
        let reader_key = key
            .as_ref()
            .map(|(_, key)| VolumeKey::from_bytes(*key.bytes()));
        let volume = Volume::open(initial.clone(), info, reader_key, None)?;
        let mut orphan = false;
        volume.read_dir(InodeId(PRIV_DIR_INO_NUM), None, &mut |entry, _| {
            orphan = entry.name == unlinked_name(entry.id).as_bytes();
            !orphan
        })?;
        if orphan {
            return Err(Error::Invalid(
                "a file awaits cleanup in the private directory; mount the volume read-write on a Mac",
            ));
        }
        drop(volume);
        let block_size =
            NonZeroU32::new(initial.block_size()).ok_or(Error::Invalid("zero block size"))?;
        Layout::read(&initial)?;
        let allocator = Allocator::load(&initial)?;
        let initial_bitmap = allocator.committed_bitmap().clone();
        let allocation = options
            .release_session_blocks
            .then(|| allocator.session_allocation(initial.xid()).map(Arc::new))
            .transpose()?;
        drop(allocator);
        drop(initial);
        let partition =
            Arc::into_inner(partition).ok_or(Error::Invalid("shared unguarded partition"))?;
        let disk = Arc::new(GuardDevice::new(
            partition,
            block_size,
            initial_bitmap,
            Vec::new(),
        ));
        let current = Arc::new(Container::open(Arc::clone(&disk) as Arc<dyn BlockDevice>)?);
        Ok(Self {
            disk,
            current,
            mount: MountSession::default(),
            latest: None,
            rollback_path,
            journal: None,
            read_only: false,
            created: SessionCreated::default(),
            allocation,
            key,
        })
    }

    /// The key for `check::full` and the delta check: a copy, zeroised when dropped.
    fn keys(&self) -> Vec<(usize, VolumeKey)> {
        check_keys(&self.key)
    }

    /// A copy of the volume key, for a reader of the committed volume such as a
    /// mount's; zeroised when dropped.
    pub fn reader_key(&self) -> Option<VolumeKey> {
        self.key
            .as_ref()
            .map(|(_, key)| VolumeKey::from_bytes(*key.bytes()))
    }

    fn volume_key(&self) -> Option<Arc<VolumeKey>> {
        self.key.as_ref().map(|(_, key)| Arc::clone(key))
    }

    /// Reads file data from a committed or reserved block, using the extent's
    /// stored tweak to decrypt it on an encrypted volume.
    pub(crate) fn read_data(
        &self,
        phys: u64,
        crypto_id: u64,
        len: usize,
    ) -> Result<AlignedBuf, Error> {
        let mut bytes = self.current.blocks().read(phys, len, "file data")?;
        if let Some((_, key)) = &self.key {
            key.xts()
                .decrypt_units(first_unit(crypto_id, self.current.block_size()), &mut bytes);
        }
        Ok(bytes)
    }

    // A device read needed to stage an edit has the same failure policy as a write.
    pub(crate) fn read_data_for_edit(
        &mut self,
        phys: u64,
        crypto_id: u64,
        len: usize,
    ) -> Result<AlignedBuf, Error> {
        let result = self.read_data(phys, crypto_id, len);
        self.latch(&result);
        result
    }

    pub fn committed(&self) -> &Arc<Container> {
        &self.current
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub(crate) fn releases_main_queue(&self) -> bool {
        self.allocation.is_some()
    }

    /// Writes rejected by the guard before they reached the backing device.
    #[cfg(feature = "crash")]
    pub fn guard_refusals(&self) -> u64 {
        self.disk.refused()
    }

    /// Creates the rollback file now rather than at the first write, for a caller that
    /// cannot create files later, such as a mount that confines itself once mounted.
    /// It saves the fixed areas and writes nothing to the image.
    pub fn start_rollback(&mut self) -> Result<(), Error> {
        self.require_writable()?;
        let result = self.start_journal();
        self.latch(&result);
        result
    }

    pub fn begin(&self) -> Result<Txn, Error> {
        self.begin_with_floor(free_space_floor(&self.current))
    }

    /// `begin` with an explicit free-space floor in blocks, for images below the step A
    /// floor, such as the census's 40 MiB baselines. A mount never uses it.
    pub fn begin_with_floor(&self, floor: u64) -> Result<Txn, Error> {
        self.require_writable()?;
        Txn::begin_for_session(
            &self.current,
            floor,
            self.allocation.clone(),
            self.volume_key(),
        )
        .map_err(Into::into)
    }

    pub fn prepare(&self, transaction: Txn, modified_at_ns: u64) -> Result<Prepared, Error> {
        self.require_writable()?;
        if transaction.xid() != self.current.superblock().next_xid.get() {
            return Err(Error::Invalid(
                "transaction is not based on the committed checkpoint",
            ));
        }
        transaction
            .prepare(modified_at_ns, &self.mount)
            .map_err(Into::into)
    }

    /// Rehearse placement without touching the device. A refused delete leaves the
    /// open transaction intact, so the mount can commit it and retry.
    pub(crate) fn check_delete_fit(&self, tx: Txn, now: u64) -> Result<(), ops::Error> {
        let rehearse = || {
            let mut prepared = self.prepare(tx, now)?;
            let layout = Layout::read(&self.current)?;
            Checkpoint::place(&self.current, &layout, &mut prepared)?;
            Ok::<_, Error>(())
        };
        use crate::alloc::Error as Alloc;
        match rehearse() {
            Err(
                Error::RingFull
                | Error::Allocation(
                    Alloc::NoSpace { .. }
                    | Alloc::FreeSpaceFloor { .. }
                    | Alloc::MainQueueLimit { .. }
                    | Alloc::PoolQueueLimit { .. }
                    | Alloc::PoolExhausted,
                )
                | Error::Transaction(crate::txn::Error::Allocation(
                    Alloc::NoSpace { .. }
                    | Alloc::FreeSpaceFloor { .. }
                    | Alloc::MainQueueLimit { .. }
                    | Alloc::PoolQueueLimit { .. }
                    | Alloc::PoolExhausted,
                )),
            ) => Err(ops::Error::DeleteTooLarge),
            other => other.map_err(Into::into),
        }
    }

    /// Writes whole blocks to a data reservation. They are still invisible to the
    /// committed reader. The next commit must include the reservation and hashes.
    pub fn write_data(
        &mut self,
        transaction: &mut Txn,
        start: u64,
        bytes: &[u8],
    ) -> Result<(), Error> {
        self.require_writable()?;
        let bs = u64::from(self.current.block_size());
        let len = bytes.len() as u64;
        let end = start
            .checked_add(len.checked_div(bs).unwrap_or_default())
            .ok_or(Error::Invalid("data range wraps"))?;
        if transaction.xid() != self.current.superblock().next_xid.get()
            || len == 0
            || !len.is_multiple_of(bs)
            || !transaction.owns_data(&(start..end))
        {
            return Err(Error::Invalid(
                "data write is outside the transaction's reservation",
            ));
        }
        // Allocated, then encrypted, then written: the tweak is the block's address,
        // which the extent records as its crypto_id.
        let encrypted = transaction.xts().map(|xts| {
            let mut buf = AlignedBuf::zeroed(bytes.len());
            buf.copy_from_slice(bytes);
            xts.encrypt_units(first_unit(start, self.current.block_size()), &mut buf);
            buf
        });
        let bytes = encrypted.as_deref().unwrap_or(bytes);
        let result = self
            .start_journal()
            .and_then(|()| self.write(start, bytes, "data"));
        self.latch(&result);
        result?;
        transaction.streamed.push(start..end);
        Ok(())
    }

    pub fn commit(
        &mut self,
        prepared: Prepared,
        created: &[Created],
        written_ranges: &[WrittenRange],
    ) -> Result<CommitReport, Error> {
        self.require_writable()?;
        let result = self.commit_once(prepared, created, written_ranges);
        self.latch(&result);
        result
    }

    fn commit_once(
        &mut self,
        mut prepared: Prepared,
        created: &[Created],
        written_ranges: &[WrittenRange],
    ) -> Result<CommitReport, Error> {
        let old = self.current.superblock();
        if prepared.xid != old.next_xid.get() || prepared.base_checksum != old.header.checksum.get()
        {
            return Err(Error::Invalid("prepared transaction is stale"));
        }
        let data = prepared
            .data_extents
            .iter()
            .filter_map(|e| e.range())
            .collect::<Vec<_>>();
        let streamed = union(std::mem::take(&mut prepared.streamed));
        if union(data) != streamed {
            return Err(Error::Invalid(
                "data reservations and streamed writes differ",
            ));
        }
        let next_allocation = match &self.allocation {
            Some(allocation) if !prepared.data_retired.is_empty() => Some(Arc::new(
                allocation.with_retired_data(&prepared.data_retired)?,
            )),
            allocation => allocation.clone(),
        };
        let layout = Layout::read(&self.current)?;
        let current = self.current.blocks().read_object(
            layout.descriptor.superblock(),
            "committed container superblock",
        )?;
        let (header, _) = ObjHeader::ref_from_prefix(&current)
            .map_err(|_| Error::Invalid("committed superblock header"))?;
        if header.checksum.get() != prepared.base_checksum {
            return Err(Error::Invalid("committed superblock changed on the device"));
        }
        let checkpoint = Checkpoint::place(&self.current, &layout, &mut prepared)?;
        let pool = &prepared.allocation.pool_destinations;
        if !pool
            .iter()
            .copied()
            .eq(prepared.allocation.pool_writes.iter().map(|o| o.block))
            || !pool
                .iter()
                .all(|b| layout.pool.contains(b) || layout.pool_bitmap.contains(b))
        {
            return Err(Error::Invalid(
                "pool write differs from its reserved destination",
            ));
        }
        self.start_journal()?;
        if let Some(journal) = &mut self.journal {
            let ordinary = prepared
                .objects
                .iter()
                .map(|o| o.block..o.block.saturating_add(1));
            journal.save(&self.current, ordinary)?;
        }
        self.disk.allow(
            pool.iter()
                .copied()
                .chain(checkpoint.ephemeral.iter().map(|(b, _)| *b))
                .chain(checkpoint.maps.iter().map(|(b, _)| *b))
                .chain([checkpoint.superblock])
                .map(|b| b..b.saturating_add(1))
                .collect(),
        );

        let mut writes = streamed
            .into_iter()
            .map(|r| (r.start, r.end.saturating_sub(r.start)))
            .collect::<Vec<_>>();
        for object in &prepared.objects {
            self.write(object.block, &object.bytes, "ordinary object")?;
            writes.push((object.block, 1));
        }
        for object in &prepared.allocation.pool_writes {
            self.write(object.block, &object.bytes, "pool block")?;
            writes.push((object.block, 1));
        }
        for (at, bytes) in &checkpoint.ephemeral {
            self.write(*at, bytes, "ephemeral object")?;
            writes.push((*at, 1));
        }
        for (at, bytes) in &checkpoint.maps {
            self.write(*at, bytes, "checkpoint map")?;
            writes.push((*at, 1));
        }
        debug!("flush before checking checkpoint {}", prepared.xid);
        self.disk.flush()?;

        debug!(
            "check pending superblock at block {}",
            checkpoint.superblock
        );
        stamp(&mut prepared.container_superblock)?;
        let candidate =
            Candidate::open(&prepared.container_superblock, &self.current).map_err(Error::Check)?;
        let mut ranges = std::mem::take(&mut prepared.written_ranges);
        ranges.extend_from_slice(written_ranges);
        let eligible = |xid, range| {
            self.allocation
                .as_ref()
                .is_some_and(|session| session.eligible(xid, &range))
        };
        let release = self
            .allocation
            .as_ref()
            .map_or(MainQueueRelease::Disabled, |_| MainQueueRelease::Mount {
                eligible: &eligible,
            });
        let keys = self.keys();
        let report = check::delta_for_session_with_changes(
            &candidate,
            &self.current,
            &Expectation {
                written_blocks: &writes,
                created,
                written_ranges: &ranges,
                keys: &keys,
            },
            self.created.ids(),
            &prepared.deleted,
            &prepared.file_updates,
            &prepared.changes,
            release,
        );
        if !report.is_clean() {
            return Err(Error::Check(report));
        }
        if let Some(journal) = &mut self.journal {
            let volume = prepared
                .objects
                .iter()
                .filter_map(|o| ApfsSuperblock::ref_from_prefix(&o.bytes).ok())
                .map(|(sb, _)| sb)
                .find(|sb| sb.header.kind() == TYPE_FS)
                .ok_or(Error::Invalid("missing staged volume superblock"))?;
            journal.authorize(Anchor::new(
                prepared.xid,
                &prepared.container_superblock,
                volume,
            )?)?;
        }

        self.write(
            checkpoint.superblock,
            &prepared.container_superblock,
            "checkpoint superblock",
        )?;
        debug!("flush published checkpoint {}", prepared.xid);
        self.disk.flush()?;
        self.disk
            .advance(prepared.allocation.bitmap.build(), Vec::new());
        self.current = candidate.into_container();
        self.mount.mark_durable();
        self.created.extend(created);
        // The data this commit retired may leave the queue two transactions on.
        self.allocation = next_allocation;
        self.latest = Some(prepared.container_superblock);
        Ok(CommitReport {
            xid: prepared.xid,
            superblock: checkpoint.superblock,
            pre_publication_writes: writes,
            dry_run: self.rollback_path.is_none(),
        })
    }

    /// Finishes a clean unmount. Without a durable commit, the medium has no
    /// new superblock to copy. A failed session must be dropped as read-only.
    pub fn close_clean(&mut self) -> Result<(), Error> {
        self.require_writable()?;
        self.read_only = true;
        if let Some(bytes) = self.latest.take() {
            self.disk.declare_unmount();
            self.write(0, &bytes, "block zero at clean unmount")?;
            debug!("flush block zero after checkpoint {}", self.current.xid());
            self.disk.flush()?;
        }
        Ok(())
    }

    fn require_writable(&self) -> Result<(), Error> {
        if self.read_only {
            Err(Error::ReadOnly)
        } else {
            Ok(())
        }
    }

    fn latch<T>(&mut self, result: &Result<T, Error>) {
        if result.is_err() {
            self.read_only = true;
            self.disk.allow(Vec::new());
        }
    }

    fn start_journal(&mut self) -> Result<(), Error> {
        if self.journal.is_none()
            && let Some(path) = &self.rollback_path
        {
            let layout = Layout::read(&self.current)?;
            self.journal = Some(Journal::create(
                path,
                &self.current,
                self.disk.inner(),
                &layout,
            )?);
        }
        Ok(())
    }

    fn write(&mut self, at: u64, bytes: &[u8], what: &str) -> Result<(), Error> {
        let bs = u64::from(self.current.block_size());
        let offset = at
            .checked_mul(bs)
            .ok_or(Error::Invalid("write offset wraps"))?;
        check_write(offset, bytes, self.disk.len())?;
        if bytes.is_empty() || !(bytes.len() as u64).is_multiple_of(bs) {
            return Err(Error::Invalid("write is not a whole container block"));
        }
        let blocks = (bytes.len() as u64)
            .checked_div(bs)
            .ok_or(Error::Invalid("zero block size"))?;
        if let Some(journal) = &mut self.journal {
            journal.save(
                &self.current,
                std::iter::once(at..at.saturating_add(blocks)),
            )?;
        }
        debug!("write {what} at container block {at}, {blocks} blocks");
        self.disk.write_at(offset, bytes)?;
        Ok(())
    }
}

fn check_keys(key: &Option<(usize, Arc<VolumeKey>)>) -> Vec<(usize, VolumeKey)> {
    key.iter()
        .map(|(index, key)| (*index, VolumeKey::from_bytes(*key.bytes())))
        .collect()
}

fn union(mut runs: Vec<Range<u64>>) -> Vec<Range<u64>> {
    runs.sort_unstable_by_key(|r| r.start);
    let mut merged: Vec<Range<u64>> = Vec::new();
    for r in runs {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

struct Partition<D> {
    disk: Arc<D>,
    offset: u64,
    len: u64,
}

impl<D: WritableDevice> Partition<D> {
    fn open(disk: Arc<D>) -> Result<Arc<Self>, Error> {
        let range = gpt::apfs_partition_range(disk.as_ref())?.unwrap_or(0..disk.len());
        if !range.start.is_multiple_of(ALIGN as u64) || range.is_empty() {
            return Err(Error::Invalid(
                "APFS partition is outside the image or unaligned",
            ));
        }
        Ok(Arc::new(Self {
            disk,
            offset: range.start,
            len: range.end.saturating_sub(range.start),
        }))
    }
}

impl<D: WritableDevice> BlockDevice for Partition<D> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.disk.read_at(
            self.offset
                .checked_add(offset)
                .ok_or(io::ErrorKind::UnexpectedEof)?,
            buf,
        )
    }

    fn len(&self) -> u64 {
        self.len
    }
}

impl<D: WritableDevice> WritableDevice for Partition<D> {
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        check_write(offset, buf, self.len)?;
        self.disk.write_at(
            self.offset
                .checked_add(offset)
                .ok_or(io::ErrorKind::UnexpectedEof)?,
            buf,
        )
    }

    fn flush(&self) -> io::Result<()> {
        self.disk.flush()
    }
}

#[cfg(test)]
mod release_tests;
#[cfg(test)]
mod tests;
