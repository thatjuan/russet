//! Catalog changes a create-only transaction makes: a new file or directory under a
//! directory, and, for the leaf variants, removing files this run created.

use russet_core::catalog::key_header;
use russet_core::names::{NameRule, hash};
use russet_core::ondisk::catalog::{DT_DIR, DT_REG, InodeVal, TYPE_DIR_REC, TYPE_INODE};
use zerocopy::{FromBytes, IntoBytes};

use crate::Result;
use crate::tx::Tx;

/// Owner and group of every new inode, as the design fixes them.
const OWNER: u32 = 99;
/// `INODE_NO_RSRC_FORK`, which `fsck_apfs` wants on every inode without a resource fork,
/// directories included.
const NO_RSRC_FORK: u64 = 0x8000;
const NAME_FIELD: u8 = 4;
/// `XF_DO_NOT_COPY`, which macOS sets on the name field.
const NAME_FLAGS: u8 = 0x02;

fn inode_key(id: u64) -> Vec<u8> {
    key_header(id, TYPE_INODE).to_vec()
}

/// A hashed directory-entry key (`j_drec_hashed_key_t`).
fn drec_key(rule: NameRule, dir: u64, name: &str) -> Result<Vec<u8>> {
    if !rule.hashed() {
        return Err("only hashed directory keys are handled".into());
    }
    let canonical = rule.canonical(name.as_bytes()).ok_or("name is not UTF-8")?;
    let len = name.len() as u32 + 1;
    let mut k = key_header(dir, TYPE_DIR_REC).to_vec();
    k.extend_from_slice(&((hash(&canonical) << 10) | len).to_le_bytes());
    k.extend_from_slice(name.as_bytes());
    k.push(0);
    Ok(k)
}

/// An inode value: the fixed fields and one extended field, the name.
fn inode_val(tx: &Tx, parent: u64, id: u64, name: &str, dir: bool) -> Vec<u8> {
    let mode: u16 = if dir { 0o040755 } else { 0o100644 };
    let v = InodeVal {
        parent_id: parent.into(),
        private_id: id.into(),
        create_time: tx.now.into(),
        mod_time: tx.now.into(),
        change_time: tx.now.into(),
        access_time: tx.now.into(),
        internal_flags: NO_RSRC_FORK.into(),
        nchildren_or_nlink: (if dir { 0 } else { 1 }).into(),
        default_protection_class: 0.into(),
        write_generation_counter: 0.into(),
        bsd_flags: 0.into(),
        owner: OWNER.into(),
        group: OWNER.into(),
        mode: mode.into(),
        pad1: 0.into(),
        uncompressed_size: 0.into(),
    };
    let mut out = v.as_bytes().to_vec();
    let size = name.len() + 1;
    let padded = size.div_ceil(8) * 8;
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(padded as u16).to_le_bytes());
    out.extend_from_slice(&[NAME_FIELD, NAME_FLAGS]);
    out.extend_from_slice(&(size as u16).to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out.resize(out.len() + padded - name.len(), 0);
    out
}

fn drec_val(tx: &Tx, id: u64, dir: bool) -> Vec<u8> {
    let mut v = id.to_le_bytes().to_vec();
    v.extend_from_slice(&tx.now.to_le_bytes());
    v.extend_from_slice(&(if dir { DT_DIR } else { DT_REG }).to_le_bytes());
    v
}

/// Changes directory `dir`'s child count by `delta` and sets its times to now.
fn touch_dir(tx: &mut Tx, dir: u64, delta: i32) -> Result<()> {
    let key = inode_key(dir);
    let mut val = tx
        .catalog
        .get(&key)
        .cloned()
        .flatten()
        .ok_or("parent inode not found")?;
    {
        let v = InodeVal::mut_from_prefix(&mut val).map_err(|_| "inode")?.0;
        v.nchildren_or_nlink = ((v.nchildren_or_nlink.get() as i32 + delta) as u32).into();
        v.mod_time = tx.now.into();
        v.change_time = tx.now.into();
    }
    tx.catalog.replace(&key, None, Some(val))
}

/// Creates an empty file, or an empty directory, named `name` in `dir`; returns its id.
pub fn create(tx: &mut Tx, dir: u64, name: &str, is_dir: bool) -> Result<u64> {
    let id = tx.volume().next_obj_id.get();
    tx.volume().next_obj_id = (id + 1).into();
    let mut next = tx.next_oid;
    let mut new_oid = || {
        next += 1;
        next - 1
    };
    let ikey = inode_key(id);
    let ival = inode_val(tx, dir, id, name, is_dir);
    let dkey = drec_key(tx.rule, dir, name)?;
    let dval = drec_val(tx, id, is_dir);
    tx.catalog.insert(ikey, Some(ival), &mut new_oid)?;
    tx.catalog.insert(dkey, Some(dval), &mut new_oid)?;
    tx.next_oid = next;
    touch_dir(tx, dir, 1)?;
    let v = tx.volume();
    if is_dir {
        v.num_directories = (v.num_directories.get() + 1).into();
    } else {
        v.num_files = (v.num_files.get() + 1).into();
    }
    Ok(id)
}

/// Removes an empty file this run created: its entry in `dir` and its inode.
pub fn remove_file(tx: &mut Tx, dir: u64, name: &str, id: u64) -> Result<()> {
    let dkey = drec_key(tx.rule, dir, name)?;
    tx.catalog.remove(&dkey)?;
    tx.catalog.remove(&inode_key(id))?;
    touch_dir(tx, dir, -1)?;
    let v = tx.volume();
    v.num_files = (v.num_files.get() - 1).into();
    Ok(())
}

/// The ids of the inode records in the catalog's last leaf.
pub fn last_leaf_inodes(tx: &Tx) -> (u64, Vec<u64>, usize) {
    let t = &tx.catalog;
    let mut id = t.root;
    loop {
        let n = t.node(id);
        if n.is_leaf() {
            let inodes = n
                .entries
                .iter()
                .filter_map(|(k, _)| {
                    let w = u64::from_le_bytes(k[..8].try_into().unwrap_or_default());
                    ((w >> 60) as u8 == TYPE_INODE).then_some(w & 0x0fff_ffff_ffff_ffff)
                })
                .collect();
            return (id, inodes, n.entries.len());
        }
        id = crate::tree::child(&n.entries.last().expect("entry").1);
    }
}
