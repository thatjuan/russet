//! An open volume: its catalog, read through the volume's object map, and the calls the
//! FUSE server and `russet verify` make on it.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, PoisonError};

use zerocopy::FromBytes;

use crate::btree::BTree;
use crate::cache::{Cache, CacheSizes, NodeCache, VolumeCacheStats, Weight, node_cache};
use crate::catalog::{
    DirCursor, DirEntry, DrecKey, Inode, InodeId, compare_document_ids, compare_keys, decode_drec,
    decode_inode, hashed_drec_key, key_header, named_key, plain_key, split_key,
};
use crate::container::{feature_refusal, read_volume_superblock};
use crate::crypto::Xts;
use crate::data::{self, Extent, Layout, Mapping, StreamId};
use crate::decmpfs::{self, ChunkRef, Payload};
use crate::device::Blocks;
use crate::names::{self, NameRule};
use crate::omap::Omap;
use crate::ondisk::ApfsSuperblock;
use crate::ondisk::catalog::{
    DECMPFS_EA_NAME, DREC_HASH_SHIFT, RESOURCE_FORK_EA_NAME, ROOT_DIR_INO_NUM, SYMLINK_EA_NAME,
    TYPE_DIR_REC, TYPE_INODE, TYPE_XATTR, UF_COMPRESSED, XATTR_DATA_EMBEDDED, XATTR_DATA_STREAM,
    XattrDstream, XattrVal,
};
use crate::ondisk::object::{OBJ_PHYSICAL, OBJ_STORAGE_MASK};
use crate::ondisk::omap::VAL_ENCRYPTED;
use crate::ondisk::volume::{
    FS_UNENCRYPTED, INCOMPAT_CASE_INSENSITIVE, INCOMPAT_NORMALIZATION_INSENSITIVE,
    INCOMPAT_SEALED_VOLUME,
};
use crate::snapshot::{self, SnapshotInfo, SnapshotSelector};
use crate::{Container, Error, Result, Unsupported, VolumeInfo, VolumeKey, corrupt};

thread_local! {
    /// Each thread's list of the mappings under one read, reused so that reading
    /// allocates nothing once the caches hold the file.
    static MAPPINGS: RefCell<Vec<Mapping>> = const { RefCell::new(Vec::new()) };
}

/// The largest attribute value `Volume::xattr` returns whole; read larger ones, such
/// as big resource forks, with `Volume::xattr_read`.
pub const MAX_XATTR_LEN: u64 = 64 << 20;
/// The most bytes of extents a file's cached state holds whole. A more fragmented file
/// keeps only a window of extents around its last read.
const MAX_WHOLE_EXTENTS: u64 = 8 << 20;
/// The most extents in one such window.
const MAX_WINDOW: usize = 4096;
/// A file's cached state, without the bytes it holds, rounded up.
const STATE_OVERHEAD: u64 = 64;
/// The files cache is split into shards of at least this much, so that one file's
/// state of up to `MAX_WHOLE_EXTENTS` fits in a shard.
const FILE_SHARD: u64 = 2 * MAX_WHOLE_EXTENTS;

/// A volume opened for reading. Every call takes `&self`, and the volume can be shared
/// between threads.
pub struct Volume {
    container: Arc<Container>,
    /// The superblock read from: the live one, or the one saved for the snapshot.
    sb: Box<ApfsSuperblock>,
    /// The live superblock, whose snapshot metadata tree lists the snapshots.
    live: Box<ApfsSuperblock>,
    rule: NameRule,
    blocks: Blocks,
    /// What the catalog and the document-id index are read through: the volume key's
    /// decrypting view on an encrypted volume, else `blocks`.
    virtual_blocks: Blocks,
    catalog: BTree,
    /// A sealed volume's file-extent tree, which replaces the catalog's extent records.
    fext: Option<BTree>,
    /// The volume key's XTS on an encrypted volume, for file extents with a nonzero
    /// `crypto_id`.
    xts: Option<Xts>,
    /// The volume's object map, whose translations the catalog resolver caches.
    omap: Arc<Omap>,
    /// The xid the object map is read at: the checkpoint's, or the snapshot's.
    xid: u64,
    /// The nodes of the object map, catalog and file-extent trees.
    nodes: NodeCache,
    /// How to read each file, by inode, built on its first read.
    files: Cache<u64, Arc<Content>>,
    /// The most extents a stream's `Extents::Whole` holds, and one window's size.
    whole_extents: usize,
    window_extents: usize,
}

/// An attribute's value: in its record, or in a data stream.
pub(crate) enum XattrValue {
    Embedded(Vec<u8>),
    Stream(StreamId),
}

/// How to read a file's content: what the files cache holds for each inode read.
enum Content {
    /// An uncompressed data stream.
    Stream(StreamId, Extents),
    /// Bytes in memory: a compressed file's inline payload, decoded once, or a resource
    /// fork stored in its attribute record.
    Bytes(Vec<u8>),
    /// A compressed file's chunks in its resource fork, which is a `Stream` or `Bytes`;
    /// `codec` is `None` for the stored form.
    Fork {
        codec: Option<russet_codecs::Codec>,
        chunks: Box<[ChunkRef]>,
        fork: Box<Content>,
        size: u64,
    },
}

impl Content {
    /// The bytes the content holds in memory.
    fn held(&self) -> u64 {
        match self {
            Content::Stream(_, extents) => extents.held(),
            Content::Bytes(bytes) => bytes.len() as u64,
            Content::Fork { chunks, fork, .. } => {
                let chunks = (chunks.len() as u64).saturating_mul(size_of::<ChunkRef>() as u64);
                chunks.saturating_add(fork.held())
            }
        }
    }

    /// The length of a resource fork.
    fn len(&self) -> u64 {
        match self {
            Content::Stream(stream, _) => stream.size,
            Content::Bytes(bytes) => bytes.len() as u64,
            Content::Fork { size, .. } => *size,
        }
    }
}

impl Weight for Arc<Content> {
    fn weight(&self) -> u64 {
        self.held().saturating_add(STATE_OVERHEAD)
    }
}

/// A stream's extents: all of them, or for a stream with more than `whole_extents`, the
/// window around the last read.
enum Extents {
    Whole(Box<[Extent]>),
    Windowed {
        /// The most extents a window holds.
        size: usize,
        last: Mutex<Arc<Window>>,
    },
}

impl Extents {
    fn held(&self) -> u64 {
        let count = match self {
            Extents::Whole(all) => all.len(),
            Extents::Windowed { size, .. } => *size,
        };
        (count as u64).saturating_mul(size_of::<Extent>() as u64)
    }
}

/// Consecutive extents of a stream, which give the layout of its bytes in `[start, end)`.
struct Window {
    start: u64,
    end: u64,
    extents: Vec<Extent>,
}

/// What a volume's space looks like, for `statfs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatFs {
    pub block_size: u32,
    /// Blocks in the container, which its volumes share.
    pub blocks: u64,
    /// Free blocks of the container.
    pub free_blocks: u64,
    /// Blocks this volume uses.
    pub used_blocks: u64,
    /// Files, directories, symlinks and other objects in the volume.
    pub files: u64,
}

/// The notice `Volume::notice` gives for a sealed volume.
pub const SEALED_NOTICE: &str = "hashes of sealed volumes are not verified";

impl Volume {
    /// Opens `volume` of `container`, from `Container::find_volume` or `volumes`, with
    /// caches of the default size. With `snapshot` it opens that snapshot, read-only like
    /// everything here, at the snapshot's xid. An encrypted volume needs its key, from
    /// `crypto::unlock`; without one it is `Locked`. Every refusal that can be judged
    /// before reading files is raised here.
    pub fn open(
        container: Arc<Container>,
        volume: &VolumeInfo,
        key: Option<VolumeKey>,
        snapshot: Option<&SnapshotSelector>,
    ) -> Result<Volume> {
        Self::open_sized(container, volume, key, snapshot, CacheSizes::default())
    }

    /// `open`, with caches of `sizes`.
    pub fn open_sized(
        container: Arc<Container>,
        volume: &VolumeInfo,
        key: Option<VolumeKey>,
        snapshot: Option<&SnapshotSelector>,
        sizes: CacheSizes,
    ) -> Result<Volume> {
        let live = container.volume_superblock_at(volume.index)?;
        if live.uuid != volume.uuid {
            return Err(Error::NotFound);
        }
        let encryption = crate::crypto::encryption_state(&container, &live)?;
        if let Some(refusal) = feature_refusal(&live).or_else(|| encryption.refusal()) {
            return Err(refusal.into());
        }
        let encrypted = live.fs_flags.get() & FS_UNENCRYPTED == 0;
        let blocks = container.blocks().clone();
        // Catalog nodes of an encrypted volume are read through the volume key.
        // A fuzzing build reads the key of all zeros as "stored in plaintext".
        let key = key.filter(|_| encrypted);
        let catalog_blocks = match &key {
            None if encrypted => return Err(Error::Locked),
            Some(key) if !key.is_fuzzing_plaintext() => blocks.decrypted(key.xts()),
            _ => blocks.clone(),
        };
        // The live volume's object map keeps the versions its snapshots need.
        let omap_addr = live.omap_oid.get();
        let nodes = node_cache(sizes.node_bytes);
        let omap = Omap::open(blocks.clone(), omap_addr, nodes.clone(), sizes.translations)?;
        let omap = Arc::new(omap);
        let (sb, xid) = match snapshot {
            None => (live.clone(), container.xid()),
            Some(selector) => {
                let tree = snapshot::tree(&blocks, nodes.clone(), &omap, container.xid(), &live)?;
                let found = snapshot::find(&snapshot::list(tree.as_ref())?, selector)?;
                if found.dataless {
                    return Err(Unsupported::DatalessSnapshot.into());
                }
                let sb = read_volume_superblock(&blocks, found.superblock)?;
                if sb.uuid != live.uuid {
                    return Err(corrupt("snapshot superblock UUID", found.superblock));
                }
                if let Some(refusal) = feature_refusal(&sb) {
                    return Err(refusal.into());
                }
                (sb, found.xid)
            }
        };
        let catalog_omap = Arc::clone(&omap);
        // Every node is encrypted on an encrypted volume and none on a plain one; a
        // mismatch would decrypt plaintext or hand ciphertext to the node decoder.
        let resolve = move |oid| {
            let entry = catalog_omap
                .lookup(oid, xid)?
                .ok_or(corrupt("catalog node mapping", omap_addr))?;
            if (entry.flags & VAL_ENCRYPTED != 0) != encrypted {
                return Err(corrupt("catalog node encryption flag", entry.paddr));
            }
            Ok(entry.paddr)
        };
        let rule = name_rule(&sb);
        let virtual_blocks = catalog_blocks.clone();
        let catalog = BTree::open(
            catalog_blocks,
            nodes.clone(),
            sb.root_tree_oid.get(),
            compare_keys(rule),
            resolve,
        )?;
        let fext = if sb.incompatible_features.get() & INCOMPAT_SEALED_VOLUME != 0 {
            // Typically a physical tree, though the reference also calls its identifier
            // virtual; follow the storage bits of its type. Its nodes are plaintext.
            let (root, cmp) = (sb.fext_tree_oid.get(), data::compare_fext_keys);
            Some(
                if sb.fext_tree_type.get() & OBJ_STORAGE_MASK == OBJ_PHYSICAL {
                    BTree::open(blocks.clone(), nodes.clone(), root, cmp, Ok)?
                } else {
                    let omap = Arc::clone(&omap);
                    let resolve = move |oid| {
                        let entry = omap.lookup(oid, xid)?;
                        entry
                            .map(|e| e.paddr)
                            .ok_or(corrupt("file extent tree mapping", omap_addr))
                    };
                    BTree::open(blocks.clone(), nodes.clone(), root, cmp, resolve)?
                },
            )
        } else {
            None
        };
        // File extents decrypt with the same key, but their tweak comes from each
        // extent's crypto_id rather than the block address, so they read through the
        // plain blocks and `data::read_mappings` applies the XTS.
        let xts = key
            .as_ref()
            .filter(|key| !key.is_fuzzing_plaintext())
            .map(VolumeKey::xts);
        let file_shards = (sizes.file_bytes / FILE_SHARD).max(1) as usize;
        let files = Cache::new(sizes.file_bytes, 1024, Some(file_shards));
        let whole = files
            .largest_value()
            .saturating_sub(STATE_OVERHEAD)
            .min(MAX_WHOLE_EXTENTS);
        let whole_extents = whole.checked_div(size_of::<Extent>() as u64).unwrap_or(0) as usize;
        Ok(Volume {
            container,
            sb,
            live,
            rule,
            blocks,
            virtual_blocks,
            catalog,
            fext,
            xts,
            omap,
            xid,
            nodes,
            files,
            whole_extents,
            // Two extents at least, so that each new window reaches past the read that
            // loaded it.
            window_extents: (whole_extents / 2).clamp(2, MAX_WINDOW),
        })
    }

    /// The counters of the volume's caches.
    pub fn cache_stats(&self) -> VolumeCacheStats {
        VolumeCacheStats {
            nodes: self.nodes.stats(),
            translations: self.omap.stats(),
            files: self.files.stats(),
        }
    }

    /// The volume's snapshots, oldest first; the same at a snapshot as on the live volume.
    pub fn snapshots(&self) -> Result<Vec<SnapshotInfo>> {
        let xid = self.container.xid();
        let tree = snapshot::tree(
            &self.blocks,
            self.nodes.clone(),
            &self.omap,
            xid,
            &self.live,
        )?;
        snapshot::list(tree.as_ref())
    }

    /// Space and file counts: the container's size and free blocks, and this volume's
    /// used blocks and objects, as of the snapshot when one is open.
    pub fn statfs(&self) -> Result<StatFs> {
        let sb = &self.sb;
        let files = [
            sb.num_files.get(),
            sb.num_directories.get(),
            sb.num_symlinks.get(),
            sb.num_other_fsobjects.get(),
        ];
        Ok(StatFs {
            block_size: self.container.block_size(),
            blocks: self.container.block_count(),
            free_blocks: self.container.free_blocks()?,
            used_blocks: sb.alloc_count.get(),
            files: files.into_iter().fold(0, u64::saturating_add),
        })
    }

    /// A notice to print once when the volume is opened: on a sealed volume, that its
    /// hashes are not verified.
    pub fn notice(&self) -> Option<&'static str> {
        let sealed = self.sb.incompatible_features.get() & INCOMPAT_SEALED_VOLUME != 0;
        sealed.then_some(SEALED_NOTICE)
    }

    pub fn root(&self) -> InodeId {
        InodeId(ROOT_DIR_INO_NUM)
    }

    pub fn superblock(&self) -> &ApfsSuperblock {
        &self.sb
    }

    /// `id`'s attributes. A compressed file's size is the uncompressed size from its
    /// `com.apple.decmpfs` header.
    pub fn inode(&self, id: InodeId) -> Result<Inode> {
        Ok(self.inode_and_decmpfs(id)?.0)
    }

    /// `id`'s attributes, and its `com.apple.decmpfs` value when it is compressed.
    fn inode_and_decmpfs(&self, id: InodeId) -> Result<(Inode, Option<Vec<u8>>)> {
        let mut inode = self.catalog_inode(id)?;
        if inode.bsd_flags & UF_COMPRESSED == 0 {
            return Ok((inode, None));
        }
        let Some(attr) = self.xattr_whole(id, DECMPFS_EA_NAME)? else {
            return Ok((inode, None));
        };
        let header = decmpfs::header(&attr, id.0)?;
        // Inline types carry their payload after the header; the others are in the fork.
        let payload = match attr.len().checked_sub(16) {
            Some(n @ 1..) => n as u64,
            _ => match self.xattr_value(id, RESOURCE_FORK_EA_NAME)? {
                Some(fork) => value_len(&fork),
                None => 0,
            },
        };
        let bs = u64::from(self.blocks.block_size());
        inode.size = header.size;
        inode.allocated = payload.div_ceil(bs).saturating_mul(bs);
        inode.compression = Some(header.kind);
        Ok((inode, Some(attr)))
    }

    /// The inode record as stored, without the compressed file's header applied.
    fn catalog_inode(&self, id: InodeId) -> Result<Inode> {
        let key = plain_key(id.0, TYPE_INODE);
        let cursor = self.catalog.seek(&key)?;
        match cursor.entry() {
            Some((k, v)) if k == key.as_slice() => decode_inode(id, v, cursor.addr()),
            _ => Err(Error::NotFound),
        }
    }

    /// The entry called `name` in directory `dir`, compared as the volume compares names.
    /// A name that is not valid UTF-8 is not found on a volume with hashed keys.
    pub fn lookup(&self, dir: InodeId, name: &[u8]) -> Result<Option<DirEntry>> {
        if !self.rule.hashed() {
            let Some(key) = named_key(dir.0, TYPE_DIR_REC, name) else {
                return Ok(None);
            };
            let cursor = self.catalog.seek(&key)?;
            return match cursor.entry() {
                Some((k, v)) if k == key.as_slice() => {
                    Ok(Some(decode_drec(name, v, cursor.addr())?))
                }
                _ => Ok(None),
            };
        }
        let Some(wanted) = self.rule.canonical(name) else {
            return Ok(None);
        };
        let hash = names::hash(&wanted);
        let mut cursor =
            self.catalog
                .seek(&hashed_drec_key(dir.0, hash << DREC_HASH_SHIFT, b""))?;
        while cursor.next()?.is_some() {
            let (at, Some((k, v))) = (cursor.addr(), cursor.entry()) else {
                break;
            };
            let Some(key) = DrecKey::parse(k, self.rule, at)? else {
                break;
            };
            if key.dir != dir.0 || key.field >> DREC_HASH_SHIFT != hash {
                break;
            }
            if self.rule.canonical(key.name).as_ref() == Some(&wanted) {
                return Ok(Some(decode_drec(key.name, v, at)?));
            }
        }
        Ok(None)
    }

    /// Calls `f` with each entry of `dir` in key order, starting after `after`, until `f`
    /// returns false. The cursor given with an entry resumes after it in a later call.
    ///
    /// On hashed volumes a cursor is the entry's length-and-hash word shifted left 16
    /// bits, plus its position among entries with the same word; otherwise it is the
    /// entry's ordinal, counting from 1. Neither is ever 0.
    pub fn read_dir(
        &self,
        dir: InodeId,
        after: Option<DirCursor>,
        f: &mut dyn FnMut(&DirEntry, DirCursor) -> bool,
    ) -> Result<()> {
        let after = after.map_or(0, |c| c.0);
        let (start, skip_word) = if self.rule.hashed() {
            let word = u32::try_from(after >> 16).unwrap_or(u32::MAX);
            (hashed_drec_key(dir.0, word, b""), u64::from(word))
        } else {
            // The smallest name: a length of zero sorts before every real entry.
            let mut key = key_header(dir.0, TYPE_DIR_REC).to_vec();
            key.extend_from_slice(&[0, 0]);
            (key, 0)
        };
        let mut cursor = self.catalog.seek(&start)?;
        let (mut word, mut position) = (None, 0u64);
        while cursor.next()?.is_some() {
            let (at, Some((k, v))) = (cursor.addr(), cursor.entry()) else {
                break;
            };
            let Some(key) = DrecKey::parse(k, self.rule, at)? else {
                break;
            };
            if key.dir != dir.0 {
                break;
            }
            let here = if self.rule.hashed() {
                position = if word == Some(key.field) {
                    position.checked_add(1).ok_or(corrupt("directory", at))?
                } else {
                    0
                };
                word = Some(key.field);
                if position > 0xffff {
                    return Err(corrupt("directory entries with one hash", at));
                }
                let here = (u64::from(key.field) << 16) | position;
                if u64::from(key.field) == skip_word && here <= after {
                    continue;
                }
                here
            } else {
                position = position.checked_add(1).ok_or(corrupt("directory", at))?;
                if position <= after {
                    continue;
                }
                position
            };
            let entry = decode_drec(key.name, v, at)?;
            if !f(&entry, DirCursor(here)) {
                break;
            }
        }
        Ok(())
    }

    /// A symlink's target, from its `com.apple.fs.symlink` attribute, without the NUL.
    pub fn read_link(&self, id: InodeId) -> Result<Vec<u8>> {
        let mut target = self.xattr(id, SYMLINK_EA_NAME)?.ok_or(Error::NotFound)?;
        if target.last() == Some(&0) {
            target.pop();
        }
        Ok(target)
    }

    /// The physical layout of `[offset, offset + len)` of a data stream, clipped to the
    /// stream's size.
    pub fn map(&self, stream: StreamId, offset: u64, len: u64) -> Result<Vec<Mapping>> {
        let mut out = Vec::new();
        self.map_extents(stream, &self.extents(stream.id)?, offset, len, &mut out)?;
        Ok(out)
    }

    /// `map`, through extents already loaded, appending to `out`. A window that does not
    /// cover the range is replaced by one loaded from the range's start, as often as the
    /// range needs.
    fn map_extents(
        &self,
        stream: StreamId,
        extents: &Extents,
        offset: u64,
        len: u64,
        out: &mut Vec<Mapping>,
    ) -> Result<()> {
        let layout = Layout {
            block_size: self.blocks.block_size(),
            device_len: self.blocks.device_len(),
            // Sealed extents carry no crypto_id and are plaintext.
            encrypted: self.fext.is_none() && self.sb.fs_flags.get() & FS_UNENCRYPTED == 0,
        };
        let (size, last) = match extents {
            Extents::Whole(all) => {
                return data::map_extents(all, stream.size, offset, len, &layout, out);
            }
            Extents::Windowed { size, last } => (*size, last),
        };
        let end = offset.saturating_add(len).min(stream.size);
        let mut pos = offset;
        while pos < end {
            let current = Arc::clone(&last.lock().unwrap_or_else(PoisonError::into_inner));
            let window = if current.start <= pos && pos < current.end {
                current
            } else {
                let window = Arc::new(self.window(stream.id, pos, size)?);
                *last.lock().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&window);
                window
            };
            let stop = end.min(window.end);
            let len = stop.saturating_sub(pos);
            data::map_extents(&window.extents, stream.size, pos, len, &layout, out)?;
            pos = stop;
        }
        Ok(())
    }

    /// Reads file content from `offset` into `buf`; returns the bytes read, short only at
    /// the end of the file, where the rest of `buf` may be overwritten. A compressed file
    /// is decoded from the chunks the range covers; one of a type this reader does not
    /// decode is `Unsupported`.
    pub fn read(&self, id: InodeId, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let content = self.files.get_or_load(&id.0, || {
            Ok(Arc::new(match self.inode_and_decmpfs(id)? {
                (_, Some(attr)) => self.compressed(id, &attr)?,
                (inode, None) => {
                    let stream = inode.stream();
                    Content::Stream(stream, self.extents(stream.id)?)
                }
            }))
        })?;
        self.read_content(&content, offset, buf, id.0)
    }

    /// Reads `content` from `offset` into `buf`, like `read`; `id` is the file's inode,
    /// for errors.
    fn read_content(
        &self,
        content: &Content,
        offset: u64,
        buf: &mut [u8],
        id: u64,
    ) -> Result<usize> {
        match content {
            Content::Stream(stream, extents) => self.read_extents(*stream, extents, offset, buf),
            Content::Bytes(bytes) => Ok(copy_at(bytes, offset, buf)),
            Content::Fork {
                codec,
                chunks,
                fork,
                size,
            } => {
                let len = size.saturating_sub(offset).min(buf.len() as u64) as usize;
                if len == 0 {
                    return Ok(0);
                }
                let buf = buf.get_mut(..len).unwrap_or_default();
                // A fork is never itself a `Fork`, so this recurses once.
                let mut read = |at, buf: &mut [u8]| self.read_content(fork, at, buf, id);
                decmpfs::read_chunks(*codec, chunks, *size, offset, buf, &mut read, id)?;
                Ok(len)
            }
        }
    }

    /// The content of compressed file `id`, whose `com.apple.decmpfs` value is `attr`:
    /// its inline payload decoded, or the index of the chunks in its resource fork.
    fn compressed(&self, id: InodeId, attr: &[u8]) -> Result<Content> {
        let header = decmpfs::header(attr, id.0)?;
        let (codec, payload) = decmpfs::codec(header.kind)?;
        if payload == Payload::Inline {
            return Ok(Content::Bytes(decmpfs::decode_inline(codec, attr, id.0)?));
        }
        let fork = match self.xattr_value(id, RESOURCE_FORK_EA_NAME)? {
            Some(XattrValue::Embedded(bytes)) => Content::Bytes(bytes),
            Some(XattrValue::Stream(stream)) => Content::Stream(stream, self.extents(stream.id)?),
            None => return Err(corrupt("compressed file without a resource fork", id.0)),
        };
        let mut read = |at, buf: &mut [u8]| self.read_content(&fork, at, buf, id.0);
        let chunks = decmpfs::chunk_index(payload, header.size, fork.len(), &mut read, id.0)?;
        Ok(Content::Fork {
            codec,
            chunks: chunks.into(),
            fork: Box::new(fork),
            size: header.size,
        })
    }

    /// The names of `id`'s extended attributes, in key order. The symlink target and
    /// `com.apple.decmpfs` are left out, and so is the resource fork of a compressed
    /// file, as macOS lists them.
    pub fn xattr_names(&self, id: InodeId) -> Result<Vec<Vec<u8>>> {
        // A name length of zero sorts before every real attribute.
        let mut start = key_header(id.0, TYPE_XATTR).to_vec();
        start.extend_from_slice(&[0, 0]);
        let mut names = Vec::new();
        self.catalog.scan(&start, |key, _, at| {
            let Some((oid, TYPE_XATTR, tail)) = split_key(key) else {
                return Ok(false);
            };
            if oid != id.0 {
                return Ok(false);
            }
            let name = xattr_key_name(tail).ok_or(corrupt("extended attribute key", at))?;
            if name != SYMLINK_EA_NAME {
                names.push(name.to_vec());
            }
            Ok(true)
        })?;
        let before = names.len();
        names.retain(|n| n != DECMPFS_EA_NAME);
        if names.len() < before && self.catalog_inode(id)?.bsd_flags & UF_COMPRESSED != 0 {
            names.retain(|n| n != RESOURCE_FORK_EA_NAME);
        }
        Ok(names)
    }

    /// Whether attribute `name` of `id` is one `xattr_names` leaves out.
    fn hidden(&self, id: InodeId, name: &[u8]) -> Result<bool> {
        Ok(name == DECMPFS_EA_NAME
            || (name == RESOURCE_FORK_EA_NAME && self.inode(id)?.is_compressed()))
    }

    /// The whole value of attribute `name`, or `None` if `id` has no such attribute or
    /// it is hidden (see `xattr_names`). Values over `MAX_XATTR_LEN` are `Unsupported`
    /// here; read them with `xattr_read`.
    pub fn xattr(&self, id: InodeId, name: &[u8]) -> Result<Option<Vec<u8>>> {
        match self.hidden(id, name)? {
            true => Ok(None),
            false => self.xattr_whole(id, name),
        }
    }

    /// `xattr` without hiding anything.
    pub(crate) fn xattr_whole(&self, id: InodeId, name: &[u8]) -> Result<Option<Vec<u8>>> {
        Ok(match self.xattr_value(id, name)? {
            None => None,
            Some(XattrValue::Embedded(value)) => Some(value),
            Some(XattrValue::Stream(stream)) => {
                if stream.size > MAX_XATTR_LEN {
                    return Err(Unsupported::LargeAttribute(stream.size).into());
                }
                let mut value = vec![0; stream.size as usize]; // at most 64 MiB
                let len = self.read_stream(stream, 0, &mut value)?;
                value.truncate(len);
                Some(value)
            }
        })
    }

    /// Reads attribute `name` from `offset` into `buf`, like `read`; `NotFound` if there
    /// is no such attribute or it is hidden.
    pub fn xattr_read(
        &self,
        id: InodeId,
        name: &[u8],
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize> {
        let value = self.xattr_value(id, name)?.ok_or(Error::NotFound)?;
        if self.hidden(id, name)? {
            return Err(Error::NotFound);
        }
        self.read_value(&value, offset, buf)
    }

    /// Reads an attribute's value from `offset` into `buf`, like `read`.
    fn read_value(&self, value: &XattrValue, offset: u64, buf: &mut [u8]) -> Result<usize> {
        match value {
            XattrValue::Embedded(value) => Ok(copy_at(value, offset, buf)),
            XattrValue::Stream(stream) => self.read_stream(*stream, offset, buf),
        }
    }

    /// Reads a stream from `offset` into `buf`, loading its extents.
    fn read_stream(&self, stream: StreamId, offset: u64, buf: &mut [u8]) -> Result<usize> {
        self.read_extents(stream, &self.extents(stream.id)?, offset, buf)
    }

    /// Reads a stream from `offset` into `buf` through its extents.
    fn read_extents(
        &self,
        stream: StreamId,
        extents: &Extents,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize> {
        MAPPINGS.with(|cell| {
            // A nested read, which no caller makes, gets a fresh list instead of a panic.
            let (mut reused, mut fresh) = (cell.try_borrow_mut(), Vec::new());
            let mappings = reused.as_deref_mut().unwrap_or(&mut fresh);
            mappings.clear();
            self.map_extents(stream, extents, offset, buf.len() as u64, mappings)?;
            // Each mapping lies inside the requested range, so the total fits in `buf`.
            let total = mappings.iter().map(Mapping::len).sum::<u64>() as usize;
            data::read_mappings(&self.blocks, self.xts.as_ref(), mappings, buf)?;
            Ok(total)
        })
    }

    fn xattr_value(&self, id: InodeId, name: &[u8]) -> Result<Option<XattrValue>> {
        let Some(key) = named_key(id.0, TYPE_XATTR, name) else {
            return Ok(None);
        };
        let cursor = self.catalog.seek(&key)?;
        match cursor.entry() {
            Some((k, v)) if k == key.as_slice() => decode_xattr(v, cursor.addr()).map(Some),
            _ => Ok(None),
        }
    }

    /// The extents of stream `id`, with one range scan: all of them, or an empty window
    /// when there are more than `whole_extents`.
    fn extents(&self, id: u64) -> Result<Extents> {
        let (extents, more) = self.scan_extents(id, 0, self.whole_extents)?;
        if !more {
            return Ok(Extents::Whole(extents.into()));
        }
        let empty = Window {
            start: 0,
            end: 0,
            extents: Vec::new(),
        };
        Ok(Extents::Windowed {
            size: self.window_extents,
            last: Mutex::new(Arc::new(empty)),
        })
    }

    /// Up to `size` extents of stream `id`, from the one that holds byte `from`.
    fn window(&self, id: u64, from: u64, size: usize) -> Result<Window> {
        let (extents, more) = self.scan_extents(id, from, size)?;
        let end = match (more, extents.last()) {
            (false, _) => u64::MAX,
            (true, Some(last)) => last.logical.saturating_add(last.len),
            (true, None) => from,
        };
        if end <= from {
            return Err(corrupt("file extents", id));
        }
        Ok(Window {
            start: from,
            end,
            extents,
        })
    }

    /// Up to `limit` extents of stream `id` in order, checked, from the last one that
    /// starts at or before byte `from`, and whether more follow. The records are in the
    /// catalog, or in the file-extent tree on a sealed volume.
    fn scan_extents(&self, id: u64, from: u64, limit: usize) -> Result<(Vec<Extent>, bool)> {
        let (tree, start, decode): (_, _, data::DecodeExtent) = match &self.fext {
            Some(fext) => (fext, data::fext_key(id, from), data::fext_extent),
            None => (
                &self.catalog,
                data::extent_key(id, from),
                data::catalog_extent,
            ),
        };
        // The cursor starts at the last record at or before the key, which is either an
        // extent of the stream or a record before its first extent, or before the tree.
        let mut cursor = tree.seek(&start)?;
        let mut present = cursor.entry().is_some() || cursor.next()?.is_some();
        let (mut extents, mut more, mut first, mut at) = (Vec::new(), false, true, 0);
        while present {
            at = cursor.addr();
            let Some((k, v)) = cursor.entry() else { break };
            match decode(k, v, at)? {
                Some((owner, extent)) if owner == id => {
                    if extents.len() >= limit {
                        more = true;
                        break;
                    }
                    extents.push(extent);
                }
                _ if first => {}
                _ => break,
            }
            first = false;
            present = cursor.next()?.is_some();
        }
        Ok((data::check_extents(extents, at)?, more))
    }

    /// How this volume compares names.
    pub fn name_rule(&self) -> NameRule {
        self.rule
    }

    /// The volume's object map.
    pub fn omap(&self) -> &Omap {
        &self.omap
    }

    /// The catalog tree, ordered by `catalog::compare_keys`.
    pub fn catalog(&self) -> &BTree {
        &self.catalog
    }

    /// The document-id index, document id to inode, ordered by
    /// `catalog::compare_document_ids` (docs/format/document-ids.md); `None` on a volume
    /// without one. On an encrypted volume its nodes are encrypted as the catalog's are.
    pub fn document_ids(&self) -> Result<Option<BTree>> {
        let root = self.sb.doc_id_tree_oid.get();
        if root == 0 {
            return Ok(None);
        }
        let encrypted = self.sb.fs_flags.get() & FS_UNENCRYPTED == 0;
        let (omap, xid) = (Arc::clone(&self.omap), self.xid);
        let resolve = move |oid| {
            let entry = omap
                .lookup(oid, xid)?
                .ok_or(corrupt("document-id index mapping", oid))?;
            if (entry.flags & VAL_ENCRYPTED != 0) != encrypted {
                return Err(corrupt("document-id index encryption flag", entry.paddr));
            }
            Ok(entry.paddr)
        };
        let tree = BTree::open(
            self.virtual_blocks.clone(),
            self.nodes.clone(),
            root,
            compare_document_ids,
            resolve,
        )?;
        Ok(Some(tree))
    }
}

/// Decodes an attribute record's value, found in block `at`.
pub(crate) fn decode_xattr(val: &[u8], at: u64) -> Result<XattrValue> {
    let bad = || corrupt("extended attribute", at);
    let (head, rest) = XattrVal::ref_from_prefix(val).map_err(|_| bad())?;
    let data = rest
        .get(..usize::from(head.xdata_len.get()))
        .ok_or_else(bad)?;
    let flags = head.flags.get();
    Ok(if flags & XATTR_DATA_EMBEDDED != 0 {
        XattrValue::Embedded(data.to_vec())
    } else if flags & XATTR_DATA_STREAM != 0 {
        let (ds, _) = XattrDstream::ref_from_prefix(data).map_err(|_| bad())?;
        XattrValue::Stream(StreamId {
            id: ds.xattr_obj_id.get(),
            size: ds.dstream.size.get(),
        })
    } else {
        return Err(bad());
    })
}

/// Copies `src` from `offset` into `buf`, as much as fits; returns the count.
pub(crate) fn copy_at(src: &[u8], offset: u64, buf: &mut [u8]) -> usize {
    let src = usize::try_from(offset)
        .ok()
        .and_then(|start| src.get(start..))
        .unwrap_or_default();
    let len = src.len().min(buf.len());
    if let (Some(dst), Some(src)) = (buf.get_mut(..len), src.get(..len)) {
        dst.copy_from_slice(src);
    }
    len
}

fn value_len(value: &XattrValue) -> u64 {
    match value {
        XattrValue::Embedded(bytes) => bytes.len() as u64,
        XattrValue::Stream(stream) => stream.size,
    }
}

/// The name in an attribute key's tail (a 16-bit length, then the name and its NUL),
/// without the NUL.
pub(crate) fn xattr_key_name(tail: &[u8]) -> Option<&[u8]> {
    let (len, name) = tail.split_first_chunk::<2>()?;
    let name = name.get(..usize::from(u16::from_le_bytes(*len)))?;
    name.strip_suffix(b"\0")
}

fn name_rule(sb: &ApfsSuperblock) -> NameRule {
    let incompat = sb.incompatible_features.get();
    if incompat & INCOMPAT_CASE_INSENSITIVE != 0 {
        NameRule::CaseInsensitive
    } else if incompat & INCOMPAT_NORMALIZATION_INSENSITIVE != 0 {
        NameRule::NormalizationInsensitive
    } else {
        NameRule::Exact
    }
}
