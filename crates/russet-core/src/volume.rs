//! An open volume: its catalog, read through the volume's object map, and the calls the
//! FUSE server and `russet verify` make on it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zerocopy::FromBytes;

use crate::btree::BTree;
use crate::catalog::{
    DirCursor, DirEntry, DrecKey, Inode, InodeId, compare_keys, decode_drec, decode_inode,
    hashed_drec_key, key_header, named_key, plain_key, split_key,
};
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
use crate::{Container, Error, Result, Unsupported, VolumeKey, corrupt};

/// The largest attribute value `Volume::xattr` returns whole; read larger ones, such
/// as big resource forks, with `Volume::xattr_read`.
pub const MAX_XATTR_LEN: u64 = 64 << 20;

/// A volume opened for reading. Every call takes `&self`, and the volume can be shared
/// between threads.
pub struct Volume {
    sb: Box<ApfsSuperblock>,
    rule: NameRule,
    blocks: Blocks,
    catalog: BTree,
    /// A sealed volume's file-extent tree, which replaces the catalog's extent records.
    fext: Option<BTree>,
    /// The volume key's XTS on an encrypted volume, for file extents with a nonzero
    /// `crypto_id`.
    xts: Option<Xts>,
    /// Each stream's extents, loaded with one range scan. #13 sizes it.
    extents: Mutex<HashMap<u64, Arc<[Extent]>>>,
    /// Each compressed file's content index, by inode, built on its first read.
    compressed: Mutex<HashMap<u64, Arc<Compressed>>>,
}

/// An attribute's value: in its record, or in a data stream.
enum XattrValue {
    Embedded(Vec<u8>),
    Stream(StreamId),
}

/// How to read a compressed file's content.
enum Compressed {
    /// An inline payload, decoded once.
    Inline(Vec<u8>),
    /// Chunks in the resource fork; `codec` is `None` for the stored form.
    Fork {
        codec: Option<russet_codecs::Codec>,
        chunks: Box<[ChunkRef]>,
        fork: XattrValue,
        size: u64,
    },
}

impl Volume {
    /// Opens volume `index` of `container` at the container's checkpoint. An encrypted
    /// volume needs its key, from `crypto::unlock`; without one it is `Locked`.
    pub fn open(container: Arc<Container>, index: usize, key: Option<VolumeKey>) -> Result<Volume> {
        let sb = container.volume_superblock_at(index)?;
        let encrypted = sb.fs_flags.get() & FS_UNENCRYPTED == 0;
        let blocks = container.blocks().clone();
        // Catalog nodes of an encrypted volume are read through the volume key.
        let catalog_blocks = match (encrypted, &key) {
            (false, _) => blocks.clone(),
            (true, Some(key)) => blocks.decrypted(key.xts()),
            (true, None) => return Err(Error::Locked),
        };
        let omap_addr = sb.omap_oid.get();
        let omap = Arc::new(Omap::open(blocks.clone(), omap_addr)?);
        let xid = container.xid();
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
        let catalog = BTree::open(
            catalog_blocks,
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
                    BTree::open(blocks.clone(), root, cmp, Ok)?
                } else {
                    let resolve = move |oid| {
                        let entry = omap.lookup(oid, xid)?;
                        entry
                            .map(|e| e.paddr)
                            .ok_or(corrupt("file extent tree mapping", omap_addr))
                    };
                    BTree::open(blocks.clone(), root, cmp, resolve)?
                },
            )
        } else {
            None
        };
        // File extents decrypt with the same key, but their tweak comes from each
        // extent's crypto_id rather than the block address, so they read through the
        // plain blocks and `data::read_mappings` applies the XTS.
        let xts = key.as_ref().filter(|_| encrypted).map(VolumeKey::xts);
        Ok(Volume {
            sb,
            rule,
            blocks,
            catalog,
            fext,
            xts,
            extents: Mutex::new(HashMap::new()),
            compressed: Mutex::new(HashMap::new()),
        })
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
        let extents = self.extents(stream.id)?;
        let layout = Layout {
            block_size: self.blocks.block_size(),
            device_len: self.blocks.device_len(),
            // Sealed extents carry no crypto_id and are plaintext.
            encrypted: self.fext.is_none() && self.sb.fs_flags.get() & FS_UNENCRYPTED == 0,
        };
        data::map_extents(&extents, stream.size, offset, len, &layout)
    }

    /// Reads file content from `offset` into `buf`; returns the bytes read, short only at
    /// the end of the file. A compressed file is decoded from the chunks the range
    /// covers; one of a type this reader does not decode is `Unsupported`.
    pub fn read(&self, id: InodeId, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let cached = self
            .compressed
            .lock()
            .ok()
            .and_then(|m| m.get(&id.0).cloned());
        let index = match cached {
            Some(index) => index,
            None => match self.inode_and_decmpfs(id)? {
                (_, Some(attr)) => self.index_compressed(id, &attr)?,
                (inode, None) => return self.read_stream(inode.stream(), offset, buf),
            },
        };
        match &*index {
            Compressed::Inline(data) => Ok(copy_at(data, offset, buf)),
            Compressed::Fork {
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
                let mut read = |at, buf: &mut [u8]| self.read_value(fork, at, buf);
                decmpfs::read_chunks(*codec, chunks, *size, offset, buf, &mut read, id.0)?;
                Ok(len)
            }
        }
    }

    /// Builds and caches the content index of compressed file `id`, whose
    /// `com.apple.decmpfs` value is `attr`.
    fn index_compressed(&self, id: InodeId, attr: &[u8]) -> Result<Arc<Compressed>> {
        let header = decmpfs::header(attr, id.0)?;
        let (codec, payload) = decmpfs::codec(header.kind)?;
        let index = Arc::new(if payload == Payload::Inline {
            Compressed::Inline(decmpfs::decode_inline(codec, attr, id.0)?)
        } else {
            let fork = self
                .xattr_value(id, RESOURCE_FORK_EA_NAME)?
                .ok_or(corrupt("compressed file without a resource fork", id.0))?;
            let mut read = |at, buf: &mut [u8]| self.read_value(&fork, at, buf);
            let (size, fork_len) = (header.size, value_len(&fork));
            let chunks = decmpfs::chunk_index(payload, size, fork_len, &mut read, id.0)?;
            Compressed::Fork {
                codec,
                chunks: chunks.into(),
                fork,
                size,
            }
        });
        if let Ok(mut cache) = self.compressed.lock() {
            cache.insert(id.0, Arc::clone(&index));
        }
        Ok(index)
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
    fn xattr_whole(&self, id: InodeId, name: &[u8]) -> Result<Option<Vec<u8>>> {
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

    /// Reads a stream from `offset` into `buf` through `map`.
    fn read_stream(&self, stream: StreamId, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let mappings = self.map(stream, offset, buf.len() as u64)?;
        // Each mapping lies inside the requested range, so the total fits in `buf`.
        let total = mappings.iter().map(Mapping::len).sum::<u64>() as usize;
        let buf = buf
            .get_mut(..total)
            .ok_or(corrupt("file extents", stream.id))?;
        data::read_mappings(&self.blocks, self.xts.as_ref(), &mappings, buf)?;
        Ok(total)
    }

    fn xattr_value(&self, id: InodeId, name: &[u8]) -> Result<Option<XattrValue>> {
        let Some(key) = named_key(id.0, TYPE_XATTR, name) else {
            return Ok(None);
        };
        let cursor = self.catalog.seek(&key)?;
        let (at, val) = match cursor.entry() {
            Some((k, v)) if k == key.as_slice() => (cursor.addr(), v),
            _ => return Ok(None),
        };
        let bad = || corrupt("extended attribute", at);
        let (head, rest) = XattrVal::ref_from_prefix(val).map_err(|_| bad())?;
        let data = rest
            .get(..usize::from(head.xdata_len.get()))
            .ok_or_else(bad)?;
        let flags = head.flags.get();
        Ok(Some(if flags & XATTR_DATA_EMBEDDED != 0 {
            XattrValue::Embedded(data.to_vec())
        } else if flags & XATTR_DATA_STREAM != 0 {
            let (ds, _) = XattrDstream::ref_from_prefix(data).map_err(|_| bad())?;
            XattrValue::Stream(StreamId {
                id: ds.xattr_obj_id.get(),
                size: ds.dstream.size.get(),
            })
        } else {
            return Err(bad());
        }))
    }

    /// The extents of stream `id`, from the cache or one range scan of the catalog, or
    /// of the file-extent tree on a sealed volume.
    fn extents(&self, id: u64) -> Result<Arc<[Extent]>> {
        if let Some(found) = self.extents.lock().ok().and_then(|m| m.get(&id).cloned()) {
            return Ok(found);
        }
        let (tree, start, decode): (_, _, data::DecodeExtent) = match &self.fext {
            Some(fext) => (fext, data::fext_key(id, 0), data::fext_extent),
            None => (&self.catalog, data::extent_key(id, 0), data::catalog_extent),
        };
        let (mut extents, mut at) = (Vec::new(), 0);
        tree.scan(&start, |k, v, here| {
            at = here;
            Ok(match decode(k, v, here)? {
                Some((owner, extent)) if owner == id => {
                    extents.push(extent);
                    true
                }
                _ => false,
            })
        })?;
        let extents: Arc<[Extent]> = data::check_extents(extents, at)?.into();
        if let Ok(mut cache) = self.extents.lock() {
            cache.insert(id, Arc::clone(&extents));
        }
        Ok(extents)
    }

    /// How this volume compares names.
    pub fn name_rule(&self) -> NameRule {
        self.rule
    }

    /// The catalog tree, ordered by `catalog::compare_keys`.
    pub fn catalog(&self) -> &BTree {
        &self.catalog
    }
}

/// Copies `src` from `offset` into `buf`, as much as fits; returns the count.
fn copy_at(src: &[u8], offset: u64, buf: &mut [u8]) -> usize {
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
fn xattr_key_name(tail: &[u8]) -> Option<&[u8]> {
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
