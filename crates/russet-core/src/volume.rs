//! An open volume: its catalog, read through the volume's object map, and the calls the
//! FUSE server and `russet verify` make on it.

use std::sync::Arc;

use crate::btree::BTree;
use crate::catalog::{
    DirCursor, DirEntry, DrecKey, Inode, InodeId, compare_keys, decode_drec, decode_inode,
    hashed_drec_key, key_header, named_key, plain_key,
};
use crate::names::{self, NameRule};
use crate::omap::Omap;
use crate::ondisk::ApfsSuperblock;
use crate::ondisk::catalog::{
    DREC_HASH_SHIFT, ROOT_DIR_INO_NUM, SYMLINK_EA_NAME, TYPE_DIR_REC, TYPE_INODE, TYPE_XATTR,
    XATTR_DATA_EMBEDDED, XattrVal,
};
use crate::ondisk::omap::VAL_ENCRYPTED;
use crate::ondisk::volume::{
    FS_UNENCRYPTED, INCOMPAT_CASE_INSENSITIVE, INCOMPAT_NORMALIZATION_INSENSITIVE,
};
use crate::{Container, Error, Result, Unsupported, VolumeKey, corrupt};

/// A volume opened for reading. Every call takes `&self`, and the volume can be shared
/// between threads.
pub struct Volume {
    sb: Box<ApfsSuperblock>,
    rule: NameRule,
    catalog: BTree,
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
        let omap = Omap::open(blocks, omap_addr)?;
        let xid = container.xid();
        // Every node is encrypted on an encrypted volume and none on a plain one; a
        // mismatch would decrypt plaintext or hand ciphertext to the node decoder.
        let resolve = move |oid| {
            let entry = omap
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
        Ok(Volume { sb, rule, catalog })
    }

    pub fn root(&self) -> InodeId {
        InodeId(ROOT_DIR_INO_NUM)
    }

    pub fn superblock(&self) -> &ApfsSuperblock {
        &self.sb
    }

    pub fn inode(&self, id: InodeId) -> Result<Inode> {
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
        let key = named_key(id.0, TYPE_XATTR, SYMLINK_EA_NAME).ok_or(Error::NotFound)?;
        let cursor = self.catalog.seek(&key)?;
        let (at, val) = match cursor.entry() {
            Some((k, v)) if k == key.as_slice() => (cursor.addr(), v),
            _ => return Err(Error::NotFound),
        };
        let bad = || corrupt("symlink target", at);
        let (head, data) = val
            .split_at_checked(size_of::<XattrVal>())
            .ok_or_else(bad)?;
        let head: &XattrVal = crate::ondisk::parse(head, "symlink target", at)?;
        if head.flags.get() & XATTR_DATA_EMBEDDED == 0 {
            return Err(Unsupported::StreamedSymlink.into());
        }
        let data = data
            .get(..usize::from(head.xdata_len.get()))
            .ok_or_else(bad)?;
        let target = data.strip_suffix(b"\0").unwrap_or(data);
        Ok(target.to_vec())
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
