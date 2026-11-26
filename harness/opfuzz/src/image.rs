use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use flate2::read::GzDecoder;
use russet_core::btree::{FixedSizes, Node};
use russet_core::device::{ALIGN, AlignedBuf};
use russet_core::gpt::{apfs_partition_range, container_device};
use russet_core::ondisk::snapshot::SFQ_MAIN;
use russet_core::ondisk::superblock::XP_NONCONTIGUOUS;
use russet_core::{BlockDevice, Container, InodeId, Volume, VolumeKey, WritableDevice, unlock};
use russet_damage::{Fault, damage};
use russet_model::content::splitmix64;
use russet_model::{Header, Kind, ManifestEntry, Model, Op, Step};
use russet_write::alloc::{Allocator, free_space_floor};
use russet_write::crash::{Image, Overlay};
use russet_write::device::{Bitmap, DryRunDevice};
use serde::Deserialize;

use crate::writer::Writer;
use crate::{Damage, Fixture};

fn read_fixture(volume: &Volume, id: InodeId, size: u64, path: &str) -> Result<Arc<[u8]>, String> {
    let mut bytes = vec![0; usize::try_from(size).map_err(show)?];
    if volume.read(id, 0, &mut bytes).map_err(show)? != bytes.len() {
        return Err(format!("{path}: short fixture read"));
    }
    Ok(bytes.into())
}

pub(crate) const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/out");

#[derive(Clone)]
pub(crate) struct Base(pub Arc<dyn BlockDevice>);

impl BlockDevice for Base {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(offset, buf)
    }

    fn len(&self) -> u64 {
        self.0.len()
    }
}

pub(crate) struct Template {
    /// The fixture's image, which `device` reads.
    pub image: Image,
    pub device: Base,
    pub model: Model,
    overwrite: OnceLock<Result<Model, String>>,
    pub floor: u64,
    /// Whether `floor` stands in for the production floor, which the fixture is below.
    pub waive_floor: bool,
    /// The volume key of an encrypted fixture.
    key: Option<VolumeKey>,
    pub offset: u64,
    bitmap: Bitmap,
    /// Allocated blocks a mount rewrites by design: block 0, the checkpoint
    /// descriptor and data areas, and the internal pool with its bitmap ring.
    fixed: Vec<Range<u64>>,
    block_size: u64,
    checked_blocks: Vec<u64>,
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(flatten)]
    header: Header,
    entries: Vec<ManifestEntry>,
}

impl Template {
    /// A copy of the volume key of an encrypted fixture, for a session or a reader.
    pub fn key(&self) -> Option<VolumeKey> {
        self.key.as_ref().map(|k| VolumeKey::from_bytes(*k.bytes()))
    }

    /// The key as the checker takes it: by volume index.
    pub fn keys(&self) -> Vec<(usize, VolumeKey)> {
        self.key().map(|k| (0, k)).into_iter().collect()
    }

    pub fn load(fixture: Fixture) -> Result<Self, String> {
        let path = format!("{FIXTURES}/{}", fixture.name());
        let mut bytes = Vec::new();
        GzDecoder::new(File::open(format!("{path}.img.gz")).map_err(show)?)
            .read_to_end(&mut bytes)
            .map_err(show)?;
        // The two 40 MiB fixtures predate the 64 MiB production reserve. The
        // harness gives them enough space for commits while exercising the same floor.
        let production_floor = matches!(fixture, Fixture::PlainCi | Fixture::PlainCi1g);
        Self::from_image(
            Image::from(bytes),
            Path::new(&format!("{path}.manifest.json")),
            production_floor,
        )
    }

    /// A template of a raw image too large for memory, such as a sparse file of a 2 TB
    /// container (#205), and the manifest of its walk. The file must not change while the
    /// template is in use; the writer keeps its writes in memory.
    pub fn load_raw(image: &Path, manifest: &Path) -> Result<Self, String> {
        let device = russet_core::FileDevice::open_image(image).map_err(show)?;
        Self::from_image(Image::new(Arc::new(device)), manifest, true)
    }

    /// `production_floor` keeps the writer's own free-space floor; otherwise the floor is
    /// an eighth of the container, for the small fixtures below the production one.
    fn from_image(image: Image, manifest: &Path, production_floor: bool) -> Result<Self, String> {
        let mut manifest: Manifest =
            serde_json::from_reader(File::open(manifest).map_err(show)?).map_err(show)?;
        let device: Arc<dyn BlockDevice> = Arc::new(image.clone());
        let offset = apfs_partition_range(device.as_ref())
            .map_err(show)?
            .map_or(0, |p| p.start);
        let container = open(device.clone())?;
        // An encrypted fixture's key, from the passphrase its manifest records.
        let key = match &manifest.header.volume.passphrase {
            Some(passphrase) => {
                let (_, sb) = container
                    .volume_superblocks()
                    .map_err(show)?
                    .into_iter()
                    .next()
                    .ok_or("no volume")?;
                Some(unlock(&container, &sb, passphrase.as_bytes(), None).map_err(show)?)
            }
            None => None,
        };
        let allocator = Allocator::load(&container).map_err(show)?;
        let floor = if production_floor {
            free_space_floor(&container)
        } else {
            container.block_count() / 8
        };
        let block_size = u64::from(container.block_size());
        let fixed = fixed_areas(&container)?;
        let copy = |k: &VolumeKey| VolumeKey::from_bytes(*k.bytes());
        let volume = volume(container, key.as_ref().map(copy))?;
        // macOS mounts these images with ownership ignored. Compare raw IDs,
        // keeping the manifest's independently measured content and metadata.
        for entry in &mut manifest.entries {
            let id = entry
                .inode
                .ok_or_else(|| format!("{} has no recorded inode", entry.path))?;
            let ino = volume.inode(InodeId(id)).map_err(show)?;
            entry.uid = ino.uid;
            entry.gid = ino.gid;
        }
        let model =
            Model::from_entries(manifest.header, manifest.entries, Step::A).map_err(show)?;
        let mut nodes = BTreeSet::from([volume.catalog().root().addr()]);
        volume
            .catalog()
            .scan(&[], |_, _, block| {
                nodes.insert(block);
                Ok(true)
            })
            .map_err(show)?;
        Ok(Self {
            image,
            device: Base(device),
            model,
            overwrite: OnceLock::new(),
            floor,
            waive_floor: !production_floor,
            key,
            offset,
            bitmap: allocator.committed_bitmap().clone(),
            fixed,
            block_size,
            checked_blocks: nodes.into_iter().collect(),
        })
    }

    pub fn overwrite_model(&self) -> Result<&Model, String> {
        self.overwrite
            .get_or_init(|| {
                let volume = volume(open(self.device.0.clone())?, self.key())?;
                let mut model = self.model.clone();
                model.set_step(Step::Overwrite);
                let mut seen = BTreeSet::new();
                let mut contents = BTreeMap::<u64, Arc<[u8]>>::new();
                for (path, id) in model.paths() {
                    if !seen.insert(id) {
                        continue;
                    }
                    let Some(node) = model.node(id) else {
                        continue;
                    };
                    let Kind::File(content) = &node.kind else {
                        continue;
                    };
                    let inode = node.inode.ok_or_else(|| format!("{path}: missing inode"))?;
                    let inode = volume.inode(InodeId(inode)).map_err(show)?;
                    let bytes = if inode.is_compressed() {
                        read_fixture(&volume, inode.id, content.size(), &path)?
                    } else if let Some(bytes) = contents.get(&inode.private_id) {
                        Arc::clone(bytes)
                    } else {
                        let bytes = read_fixture(&volume, inode.id, content.size(), &path)?;
                        contents.insert(inode.private_id, Arc::clone(&bytes));
                        bytes
                    };
                    model
                        .capture_file_data(id, bytes)
                        .map_err(|_| format!("{path}: fixture contents differ from manifest"))?;
                }
                Ok(model)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// This template after the writer has grown its main free queue to at least `nodes`
    /// nodes: in rounds, it creates 4,000 files of one block and deletes every other one,
    /// committing after every 250 creates or deletes. The session releases nothing it
    /// freed, so each deleted file's block stays on the queue as an entry of its own. For
    /// checkpoints whose map needs more than one block (#167).
    pub fn with_queue(&self, nodes: u64) -> Result<Self, String> {
        let device = Arc::new(self.image.overlay());
        let mut writer = Writer::mount(device.clone(), self.floor, self.waive_floor, self.key())?;
        let mut model = self.model.clone();
        let apply = |writer: &mut Writer<Overlay>, model: &mut Model, op: Op| {
            let result = writer.apply_unchecked(&op).map_err(show)?;
            let expected = model.apply(&op).map_err(|e| e.code());
            if result != expected {
                return Err(format!("{op}: expected {expected:?}, got {result:?}"));
            }
            Ok(())
        };
        let sync = Op::Fsync {
            path: String::new(),
        };
        let start = std::time::Instant::now();
        for round in 0.. {
            let have = space_of(&*open(device.clone())?)?.queue_nodes;
            eprintln!(
                "queue: {have} nodes after {round} rounds, {:.0}s",
                start.elapsed().as_secs_f64()
            );
            if have >= nodes {
                break;
            }
            if round == 50 {
                return Err(format!("the queue reached only {have} nodes"));
            }
            let path = |i: u64| format!("q{round:02}-{i:04}");
            for i in 0..4000 {
                apply(
                    &mut writer,
                    &mut model,
                    Op::Create {
                        path: path(i),
                        mode: 0o644,
                    },
                )?;
                apply(
                    &mut writer,
                    &mut model,
                    Op::Write {
                        path: path(i),
                        offset: 0,
                        len: 4096,
                        seed: splitmix64(round << 16 | i),
                    },
                )?;
                if i % 250 == 249 {
                    apply(&mut writer, &mut model, sync.clone())?;
                    writer.commit().map_err(show)?;
                }
            }
            // Each operation copies the open transaction, and each unlink rehearses its
            // commit, so commit every 250 to keep that cost from growing.
            for i in (1..4000).step_by(2) {
                apply(&mut writer, &mut model, Op::Unlink { path: path(i) })?;
                if i % 500 == 499 {
                    apply(&mut writer, &mut model, sync.clone())?;
                    writer.commit().map_err(show)?;
                }
            }
        }
        writer.close().map_err(show)?;
        drop(writer);
        let device = Arc::into_inner(device).ok_or("the grown template is still in use")?;
        let image = self.image.seal(device);
        let device: Arc<dyn BlockDevice> = Arc::new(image.clone());
        let container = open(device.clone())?;
        Ok(Self {
            bitmap: Allocator::load(&container)
                .map_err(show)?
                .committed_bitmap()
                .clone(),
            image,
            device: Base(device),
            model,
            key: self.key(),
            checked_blocks: Vec::new(),
            fixed: self.fixed.clone(),
            overwrite: OnceLock::new(),
            ..*self
        })
    }

    pub fn corrupt(&self, kind: Damage, seed: u64) -> Result<Base, String> {
        let image = DryRunDevice::new(self.device.clone());
        match kind {
            Damage::Corpus(name) => {
                let fault = Fault::from_name(&name).ok_or("unknown corpus fault")?;
                let size = usize::try_from(self.device.len()).map_err(show)?;
                let mut bytes = vec![0; size];
                self.device.read_at(0, &mut bytes).map_err(show)?;
                let damaged = damage(&bytes, fault)?;
                let mut page = AlignedBuf::zeroed(ALIGN);
                for (i, (before, after)) in bytes
                    .as_chunks::<ALIGN>()
                    .0
                    .iter()
                    .zip(damaged.as_chunks::<ALIGN>().0)
                    .enumerate()
                {
                    if before != after {
                        page.copy_from_slice(after);
                        image.write_at((i * ALIGN) as u64, &page).map_err(show)?;
                    }
                }
            }
            Damage::Random | Damage::Block => {
                let block = if matches!(kind, Damage::Random) {
                    // Choose metadata the current checkpoint actually reads, so a flip
                    // is detectable even when the writer has never opened the image.
                    self.checked_blocks
                        [(splitmix64(seed) % self.checked_blocks.len() as u64) as usize]
                } else {
                    self.allocated_block(seed)?
                };
                let offset = self.offset + block * self.block_size;
                let mut bytes = AlignedBuf::zeroed(self.block_size as usize);
                image.read_at(offset, &mut bytes).map_err(show)?;
                let at = (splitmix64(seed ^ 1) % self.block_size) as usize;
                bytes[at] ^= 1 << (splitmix64(seed ^ 2) % 8);
                image.write_at(offset, &bytes).map_err(show)?;
            }
        }
        Ok(Base(Arc::new(image)))
    }

    /// A block the original allocation bitmap marks used, chosen by `seed`.
    fn allocated_block(&self, seed: u64) -> Result<u64, String> {
        let allocated: Vec<u64> = (0..self.bitmap.len())
            .filter(|&b| self.bitmap.get(b))
            .collect();
        allocated
            .get((splitmix64(seed ^ 3) % allocated.len().max(1) as u64) as usize)
            .copied()
            .ok_or_else(|| "no allocated block".into())
    }

    /// Exact comparison of the original allocation bitmap's blocks, outside the fixed
    /// areas, whose rewriting the crash judge covers. The audit records all pages that
    /// reached the device, so untouched blocks need no copy.
    pub fn check_damage(&self, before: &Base, disk: &Disk) -> Result<(), String> {
        let mut old = AlignedBuf::zeroed(self.block_size as usize);
        let mut new = AlignedBuf::zeroed(self.block_size as usize);
        let touched = disk.touched.as_ref().ok_or("missing write audit")?;
        let touched = touched.lock().unwrap_or_else(PoisonError::into_inner);
        for &page in touched.iter() {
            if page < self.offset {
                return Err(format!("write before the APFS partition at byte {page}"));
            }
            let block = (page - self.offset) / self.block_size;
            if self.bitmap.get(block) && !self.fixed.iter().any(|r| r.contains(&block)) {
                let at = self.offset + block * self.block_size;
                before.read_at(at, &mut old).map_err(show)?;
                disk.read_at(at, &mut new).map_err(show)?;
                if *old != *new {
                    return Err(format!("originally allocated block {block} changed"));
                }
            }
        }
        Ok(())
    }
}

/// An isolated copy-on-write image. The writer still supplies its real guard.
pub(crate) struct Disk {
    overlay: DryRunDevice<Base>,
    touched: Option<Mutex<BTreeSet<u64>>>,
}

impl Disk {
    pub fn new(base: Base, audit: bool) -> Self {
        Self {
            overlay: DryRunDevice::new(base),
            touched: audit.then(Mutex::default),
        }
    }
}

impl BlockDevice for Disk {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.overlay.read_at(offset, buf)
    }

    fn len(&self) -> u64 {
        self.overlay.len()
    }
}

impl WritableDevice for Disk {
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.overlay.write_at(offset, buf)?;
        if let Some(touched) = &self.touched {
            touched
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend((offset..offset + buf.len() as u64).step_by(ALIGN));
        }
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        self.overlay.flush()
    }
}

pub(crate) fn open(device: Arc<dyn BlockDevice>) -> Result<Arc<Container>, String> {
    Container::open(container_device(device).map_err(show)?)
        .map(Arc::new)
        .map_err(show)
}

pub(crate) fn volume(container: Arc<Container>, key: Option<VolumeKey>) -> Result<Volume, String> {
    let infos = container.volumes().map_err(show)?;
    let [info] = infos.as_slice() else {
        return Err("expected a single volume".into());
    };
    Volume::open(container, info, key, None).map_err(show)
}

/// The block ranges of the container's fixed areas, from its superblock and space
/// manager.
fn fixed_areas(container: &Container) -> Result<Vec<Range<u64>>, String> {
    let sb = container.superblock();
    if sb.xp_desc_blocks.get() & XP_NONCONTIGUOUS != 0 {
        return Err("a checkpoint descriptor tree is not supported".into());
    }
    let sm = container.space_manager().map_err(show)?;
    let range = |base: u64, len: u64| base..base + len;
    Ok(vec![
        0..1,
        range(sb.xp_desc_base.get(), sb.xp_desc_blocks.get().into()),
        range(sb.xp_data_base.get(), sb.xp_data_blocks.get().into()),
        range(sm.ip_base.get(), sm.ip_block_count.get()),
        range(sm.ip_bm_base.get(), sm.ip_bm_block_count.get().into()),
    ])
}

/// What the committed checkpoint has left, read through the reader.
#[derive(Debug)]
pub(crate) struct Space {
    pub queue_nodes: u64,
    pub queue_limit: u16,
    pub free_blocks: u64,
    pub block_size: u64,
}

/// The committed main free queue's node count and limit, and the free blocks.
pub(crate) fn space(disk: &Arc<Disk>) -> Result<Space, String> {
    space_of(&*open(disk.clone())?)
}

/// `space` of an open container.
pub(crate) fn space_of(container: &Container) -> Result<Space, String> {
    let head = container.space_manager().map_err(show)?;
    let queue = head.free_queues.get(SFQ_MAIN).ok_or("no main free queue")?;
    let free_blocks = head
        .devices
        .first()
        .ok_or("no main device")?
        .free_count
        .get();
    let block_size = u64::from(container.block_size());
    let queue_limit = queue.tree_node_limit.get();
    let root = queue.tree_oid.get();
    let queue_nodes = if root == 0 {
        0
    } else {
        // The queue's root is ephemeral, found through the checkpoint's mappings.
        let addr = container
            .checkpoint_mappings()
            .iter()
            .find(|m| m.oid.get() == root)
            .map_or(root, |m| m.paddr.get());
        let bytes = container
            .blocks()
            .read_object(addr, "main free queue root")
            .map_err(show)?;
        // A free-queue key is an xid and an address; a value, a block count.
        let node = Node::decode(addr, bytes, Some(FixedSizes { key: 16, val: 8 })).map_err(show)?;
        let info = node
            .info()
            .ok_or("main free queue root without tree info")?;
        info.node_count.get()
    };
    Ok(Space {
        queue_nodes,
        queue_limit,
        free_blocks,
        block_size,
    })
}

pub(crate) fn show(err: impl std::fmt::Display) -> String {
    err.to_string()
}
