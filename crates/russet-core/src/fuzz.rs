//! The fuzz targets' bodies, run by `fuzz/` under libFuzzer and by `tests/regress.rs`
//! over the inputs that once failed, plus the helpers that build their seeds. Every
//! target takes any bytes and must return: an error is fine, a panic, a hang or a
//! runaway allocation is a bug. `fuzz/README.md` describes each input's layout.
//!
//! Inputs that carry a second part after an image or a block put it after the last
//! whole 4096-byte block, so the fuzz mutator's checksum repair sees only the blocks.

use std::collections::HashSet;
use std::sync::Arc;

use aes_kw::{KeyInit, KwAes128, KwAes256};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use zerocopy::FromBytes;

use crate::btree::{BTree, FixedSizes, Node};
use crate::cache::{SMALL_NODE_BYTES, node_cache};
use crate::catalog::{DrecKey, compare_keys, decode_drec, decode_inode, split_key};
use crate::crypto::der;
use crate::crypto::keybag::{HMAC_COOKIE, KeyBlob, Keybag};
use crate::crypto::unlock::{record_kind, unwrap_kek};
use crate::crypto::xts::{Xts, first_unit};
use crate::data::{self, Layout};
use crate::decmpfs::{self, Payload};
use crate::device::{AlignedBuf, BlockDevice, Blocks, MemDevice};
use crate::names::{self, NameRule};
use crate::omap::Omap;
use crate::ondisk::catalog::{DECMPFS_EA_NAME, RESOURCE_FORK_EA_NAME};
use crate::ondisk::keybag::{TAG_VOLUME_UNLOCK_RECORDS, TYPE_CONTAINER_KEYBAG, TYPE_VOLUME_KEYBAG};
use crate::ondisk::omap::VAL_ENCRYPTED;
use crate::ondisk::volume::FS_UNENCRYPTED;
use crate::ondisk::{ApfsSuperblock, OmapVal, Prange, parse};
use crate::volume::{XattrValue, copy_at, decode_xattr, xattr_key_name};
use crate::{
    CacheSizes, Container, FileKind, InodeId, Result, Volume, VolumeKey, checksum, corrupt, crypto,
};

/// The largest whole image a target reads.
pub const MAX_IMAGE: usize = 4 << 20;
/// The block size of the checksum repair and of the single-block inputs.
pub const BLOCK: usize = 4096;
/// How deep `catalog_walk` descends, and how many entries it visits in all, so that a
/// directory that lists itself cannot make an input run for long.
const MAX_DEPTH: usize = 8;
const MAX_VISITS: usize = 2048;
/// How much of each file and attribute `catalog_walk` reads.
const READ_LEN: usize = 64 << 10;

/// A target's body.
pub type Target = fn(&[u8]);

/// Every target, by the name of its binary in `fuzz/`.
pub const TARGETS: &[(&str, Target)] = &[
    ("container_open", container_open),
    ("btree_node", btree_node),
    ("catalog_walk", catalog_walk),
    ("catalog_record", catalog_record),
    ("keybag", keybag),
    ("unlock", unlock),
    ("decmpfs", decmpfs),
    ("gpt", gpt),
];

/// Stamps a fresh Fletcher-64 checksum on every 4096-byte block of `data` whose first
/// eight bytes are not zero. The fuzz mutator applies it after half of its mutations,
/// so that mutated metadata gets past the checksum check.
pub fn repair_checksums(data: &mut [u8]) {
    for block in data.as_chunks_mut::<BLOCK>().0 {
        let (sum, rest) = block.split_at_mut(8);
        if sum.iter().any(|&b| b != 0) {
            sum.copy_from_slice(&checksum::fletcher64(rest).to_le_bytes());
        }
    }
}

/// Opens a container: the superblocks, the checkpoint scan, the object map, the
/// volume list with each volume's encryption state, the snapshot lists and the space
/// manager.
pub fn container_open(data: &[u8]) {
    let Some(container) = open(blocks_of(data).0) else {
        return;
    };
    let _ = container.free_blocks();
    let Ok(volumes) = container.volumes() else {
        return;
    };
    for volume in &volumes {
        let _ = container.snapshots(volume);
    }
}

/// Decodes one node (the whole blocks of the input, up to 64 KiB) with each layout:
/// variable-size entries, and the fixed sizes of the object map and the free queue.
/// Then every key and value accessor, and as the root of a one-node tree, a seek and a
/// scan.
pub fn btree_node(data: &[u8]) {
    let (node, _) = blocks_of(data);
    if node.is_empty() || node.len() > 65536 {
        return;
    }
    let layouts = [
        None,
        Some(FixedSizes { key: 16, val: 16 }),
        Some(FixedSizes { key: 16, val: 8 }),
    ];
    for sizes in layouts {
        let mut bytes = AlignedBuf::zeroed(node.len());
        bytes.copy_from_slice(node);
        let Ok(node) = Node::decode(0, bytes, sizes) else {
            continue;
        };
        let _ = (node.info(), node.level(), node.is_root(), node.size());
        for i in 0..node.len() {
            let _ = (node.key(i), node.value(i), node.child(i));
        }
    }
    let blocks = Blocks::new(Arc::new(MemDevice::new(node.to_vec())), BLOCK as u32);
    let cmp = compare_keys(NameRule::CaseInsensitive);
    let Ok(tree) = BTree::open(blocks, node_cache(SMALL_NODE_BYTES), 0, cmp, Ok) else {
        return;
    };
    let _ = tree.get(&[0; 16]);
    let _ = tree.scan(&[], |_, _, _| Ok(true));
}

/// Opens the first volume that is not refused, encrypted ones with the all-zero key,
/// which a fuzzing build reads as plaintext. Walks its tree to depth 8, reading 64 KiB
/// of every file and of every attribute, each symlink's target, `statfs` and the
/// snapshot list.
pub fn catalog_walk(data: &[u8]) {
    let Some(container) = open(blocks_of(data).0) else {
        return;
    };
    let Ok(volumes) = container.volumes() else {
        return;
    };
    let Some(info) = volumes.iter().find(|v| v.refusal.is_none()) else {
        return;
    };
    let key = info.encrypted.then(|| VolumeKey::from_bytes([0; 32]));
    let sizes = CacheSizes::from_mb(CacheSizes::MIN_MB);
    let Ok(volume) = Volume::open_sized(container, info, key, None, sizes) else {
        return;
    };
    let _ = (volume.statfs(), volume.snapshots(), volume.notice());
    let mut visits = MAX_VISITS;
    visit(&volume, volume.root(), FileKind::Dir);
    walk(&volume, volume.root(), 0, &mut visits);
}

fn walk(volume: &Volume, dir: InodeId, depth: usize, visits: &mut usize) {
    if depth >= MAX_DEPTH {
        return;
    }
    let mut entries = Vec::new();
    let _ = volume.read_dir(dir, None, &mut |entry, _| {
        entries.push(entry.clone());
        entries.len() < *visits
    });
    for entry in entries {
        let Some(left) = visits.checked_sub(1) else {
            return;
        };
        *visits = left;
        let _ = volume.lookup(dir, &entry.name);
        visit(volume, entry.id, entry.kind);
        if entry.kind == FileKind::Dir {
            walk(volume, entry.id, depth.saturating_add(1), visits);
        }
    }
}

/// Reads what `russet mount` would of one object.
fn visit(volume: &Volume, id: InodeId, kind: FileKind) {
    let _ = volume.inode(id);
    let mut buf = vec![0; READ_LEN];
    match kind {
        FileKind::File => {
            let _ = volume.read(id, 0, &mut buf);
        }
        FileKind::Symlink => {
            let _ = volume.read_link(id);
        }
        _ => {}
    }
    for name in volume.xattr_names(id).unwrap_or_default() {
        let _ = volume.xattr_read(id, &name, 0, &mut buf);
    }
}

/// Decodes one catalog record. The input is a selector byte, a little-endian 16-bit
/// key length, the key and then the value. The selector's low nibble picks the
/// decoder, its high nibble the volume's name rule (0 exact, 1 normalization-insensitive,
/// any other case-insensitive).
pub fn catalog_record(data: &[u8]) {
    let Some((&selector, rest)) = data.split_first() else {
        return;
    };
    let Some((key_len, rest)) = rest.split_first_chunk::<2>() else {
        return;
    };
    let Some((key, val)) = rest.split_at_checked(usize::from(u16::from_le_bytes(*key_len))) else {
        return;
    };
    let rules = [
        NameRule::Exact,
        NameRule::NormalizationInsensitive,
        NameRule::CaseInsensitive,
    ];
    let rule = rules
        .get(usize::from(selector >> 4))
        .copied()
        .unwrap_or(NameRule::CaseInsensitive);
    let oid = split_key(key).map_or(0, |(oid, _, _)| oid);
    match selector & 0x0f {
        0 => {
            if let Ok(inode) = decode_inode(InodeId(oid), val, 0) {
                let _ = (inode.stream(), inode.is_compressed());
            }
        }
        1 => {
            if let Ok(Some(drec)) = DrecKey::parse(key, rule, 0) {
                let _ = decode_drec(drec.name, val, 0);
                if let Some(name) = rule.canonical(drec.name) {
                    let _ = names::hash(&name);
                }
            }
        }
        2 => {
            let _ = split_key(key).and_then(|(_, _, tail)| xattr_key_name(tail));
            if let Ok(XattrValue::Embedded(value)) = decode_xattr(val, 0) {
                decmpfs_inline(&value);
            }
        }
        3 => extent(data::catalog_extent(key, val, 0)),
        4 => extent(data::fext_extent(key, val, 0)),
        _ => {
            let cmp = compare_keys(rule);
            let _ = (cmp(key, val), data::compare_fext_keys(key, val));
        }
    }
}

/// Maps the first 64 KiB of a decoded extent, as a read would.
fn extent(decoded: Result<Option<(u64, data::Extent)>>) {
    let Ok(Some((_, extent))) = decoded else {
        return;
    };
    let Ok(extents) = data::check_extents(vec![extent], 0) else {
        return;
    };
    let layout = Layout {
        block_size: BLOCK as u32,
        device_len: MAX_IMAGE as u64,
        encrypted: extent.crypto_id != 0,
    };
    let mut out = Vec::new();
    let size = extent.logical.saturating_add(extent.len);
    let _ = data::map_extents(&extents, size, 0, READ_LEN as u64, &layout, &mut out);
}

/// Decodes a `com.apple.decmpfs` value whose payload is inline.
fn decmpfs_inline(attr: &[u8]) {
    let Ok(header) = decmpfs::header(attr, 0) else {
        return;
    };
    if let Ok((codec, Payload::Inline)) = decmpfs::codec(header.kind) {
        let _ = decmpfs::decode_inline(codec, attr, 0);
    }
}

/// Reads a keybag from one or two blocks, as a container keybag and as a volume
/// keybag, decrypting with the UUID in the 16 bytes after the blocks when the blocks
/// are not plaintext. Then decodes every entry: its key blob with the DER reader, its
/// record kind, and its keybag location.
pub fn keybag(data: &[u8]) {
    let (blocks, tail) = blocks_of(data);
    let count = blocks.len() / BLOCK;
    if !(1..=2).contains(&count) {
        return;
    }
    let uuid = tail.first_chunk::<16>().copied().unwrap_or_default();
    let dev = Blocks::new(Arc::new(MemDevice::new(blocks.to_vec())), BLOCK as u32);
    let at = Prange {
        start: 0.into(),
        block_count: (count as u64).into(),
    };
    for kind in [TYPE_CONTAINER_KEYBAG, TYPE_VOLUME_KEYBAG] {
        let Ok(bag) = Keybag::read(&dev, at, &uuid, kind) else {
            continue;
        };
        for entry in bag.entries() {
            let _ = record_kind(&entry.uuid, &uuid);
            let _ = Prange::read_from_prefix(&entry.data);
            if let Some(blob) = KeyBlob::parse(&entry.data) {
                let _ = blob.kdf.map(|kdf| kdf.iterations);
            }
            let _ = der::elements(&entry.data).map(|e| der::find(&e, 0x30).map(der::uint));
        }
    }
}

/// Classifies each volume of an image and unlocks it with the passphrase after the
/// image's last whole block, up to the check that the key decrypts the catalog root.
/// A fuzzing build runs PBKDF2 with one round.
pub fn unlock(data: &[u8]) {
    let (image, secret) = blocks_of(data);
    let Some(container) = open(image) else {
        return;
    };
    let Ok(volumes) = container.volume_superblocks() else {
        return;
    };
    for (_, sb) in &volumes {
        let _ = crypto::encryption_state(&container, sb);
        let _ = crypto::unlock(&container, sb, secret, None);
    }
}

/// Builds the chunk index of a compressed file and reads its first 64 KiB and a piece
/// that ends inside a chunk. The input is a little-endian 16-bit length, the
/// `com.apple.decmpfs` value of that length and then the resource fork.
pub fn decmpfs(data: &[u8]) {
    let Some((len, rest)) = data.split_first_chunk::<2>() else {
        return;
    };
    let Some((attr, fork)) = rest.split_at_checked(usize::from(u16::from_le_bytes(*len))) else {
        return;
    };
    let Ok(header) = decmpfs::header(attr, 0) else {
        return;
    };
    let Ok((codec, payload)) = decmpfs::codec(header.kind) else {
        return;
    };
    if payload == Payload::Inline {
        let _ = decmpfs::decode_inline(codec, attr, 0);
        return;
    }
    let mut read = |at, buf: &mut [u8]| Ok(copy_at(fork, at, buf));
    let fork_len = fork.len() as u64;
    let Ok(chunks) = decmpfs::chunk_index(payload, header.size, fork_len, &mut read, 0) else {
        return;
    };
    let mut buf = vec![0; READ_LEN];
    for (offset, len) in [(0, READ_LEN), (100, 1000)] {
        let left = header.size.saturating_sub(offset);
        let len = len.min(usize::try_from(left).unwrap_or(usize::MAX));
        if let Some(part) = buf.get_mut(..len) {
            let _ = decmpfs::read_chunks(codec, &chunks, header.size, offset, part, &mut read, 0);
        }
    }
}

/// Looks for the APFS partition of a GUID partition table, in a disk of up to 64 KiB
/// (34 sectors hold the header and the usual 128 entries), and reads its first block.
pub fn gpt(data: &[u8]) {
    if data.len() > 65536 {
        return;
    }
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice::new(data.to_vec()));
    if let Ok(dev) = crate::gpt::container_device(dev) {
        let mut buf = AlignedBuf::zeroed(BLOCK);
        let _ = dev.read_at(0, &mut buf);
    }
}

/// The whole 4096-byte blocks at the start of `data`, and the bytes after them.
fn blocks_of(data: &[u8]) -> (&[u8], &[u8]) {
    data.split_at(data.len().saturating_sub(data.len() % BLOCK))
}

/// Opens a container held in memory, of at most `MAX_IMAGE` bytes.
fn open(image: &[u8]) -> Option<Arc<Container>> {
    if image.len() > MAX_IMAGE {
        return None;
    }
    let dev = Arc::new(MemDevice::new(image.to_vec()));
    Container::open(dev).ok().map(Arc::new)
}

// Seeds. `examples/fuzz-seeds.rs` calls these on the tiny images; none of them runs in
// a fuzz target.

/// The encrypted volumes of `container`.
fn encrypted_volumes(container: &Container) -> Result<Vec<ApfsSuperblock>> {
    let all = container
        .volume_superblocks()?
        .into_iter()
        .map(|(_, sb)| *sb);
    Ok(all
        .filter(|sb| sb.fs_flags.get() & FS_UNENCRYPTED == 0)
        .collect())
}

/// Decrypts in place every block that the object maps of `image`'s encrypted volumes
/// flag as encrypted, which unlock with `secret`, leaving the flags set. A fuzzing build
/// opens such a volume with the all-zero key and reads it without decrypting, so the
/// result is the encrypted seed of `catalog_walk`. File data stays encrypted.
pub fn plaintext_metadata(image: &mut [u8], secret: &[u8]) -> Result<()> {
    let container = Container::open(Arc::new(MemDevice::new(image.to_vec())))?;
    let blocks = container.blocks();
    let bs = blocks.block_size();
    for sb in encrypted_volumes(&container)? {
        let xts = crypto::unlock(&container, &sb, secret, None)?.xts();
        let omap_addr = sb.omap_oid.get();
        let omap = Omap::open(blocks.clone(), omap_addr, node_cache(SMALL_NODE_BYTES), 16)?;
        let mut found = HashSet::new();
        omap.tree().scan(&[], |_, val, at| {
            let val: &OmapVal = parse(val, "object map value", at)?;
            if val.flags.get() & VAL_ENCRYPTED != 0 {
                found.insert((val.paddr.get(), val.size.get()));
            }
            Ok(true)
        })?;
        for (addr, size) in found {
            let start = addr.saturating_mul(u64::from(bs));
            let range = usize::try_from(start)
                .ok()
                .and_then(|s| image.get_mut(s..s.checked_add(size as usize)?))
                .ok_or(corrupt("object map entry", omap_addr))?;
            xts.decrypt_units(first_unit(addr, bs), range);
        }
    }
    Ok(())
}

/// Rewraps the key-encryption key of every record of `image`'s encrypted volumes that
/// `secret` unlocks for PBKDF2 with one round, the count a fuzzing build derives with,
/// and stores the volume keybags in plaintext, which the reader also accepts. The
/// result is the seed of `unlock`.
pub fn rewrap_for_fuzzing(image: &mut [u8], secret: &[u8]) -> Result<()> {
    let container = Container::open(Arc::new(MemDevice::new(image.to_vec())))?;
    let blocks = container.blocks();
    let bs = blocks.block_size();
    let locker = container.keylocker();
    let bag = Keybag::read(blocks, locker, &container.uuid(), TYPE_CONTAINER_KEYBAG)?;
    for sb in encrypted_volumes(&container)? {
        let at = locker.start.get();
        let location = bag
            .get(&sb.uuid, TAG_VOLUME_UNLOCK_RECORDS)
            .and_then(|d| Prange::read_from_prefix(d).ok())
            .map(|(p, _)| p)
            .ok_or(corrupt("volume keybag entry", at))?;
        let start = location.start.get();
        let len = usize::try_from(location.block_count.get())
            .ok()
            .and_then(|n| n.checked_mul(bs as usize))
            .ok_or(corrupt("volume keybag location", start))?;
        let mut buf = blocks.read(start, len, "volume keybag")?;
        if !checksum::verify(&buf) {
            Xts::new(&sb.uuid, &sb.uuid).decrypt_units(first_unit(start, bs), &mut buf);
        }
        for entry in Keybag::parse(&buf, start)?.entries() {
            let Some(blob) = KeyBlob::parse(&entry.data) else {
                continue;
            };
            let Some(new) = rewrapped(&entry.data, &blob, secret) else {
                continue;
            };
            let offset = find(&buf, &entry.data).ok_or(corrupt("volume keybag", start))?;
            let end = offset.saturating_add(new.len());
            buf.get_mut(offset..end)
                .ok_or(corrupt("volume keybag", start))?
                .copy_from_slice(&new);
        }
        let (sum, rest) = buf.split_at_mut(8);
        sum.copy_from_slice(&checksum::fletcher64(rest).to_le_bytes());
        let dst = usize::try_from(start.saturating_mul(u64::from(bs)))
            .ok()
            .and_then(|s| image.get_mut(s..s.checked_add(len)?))
            .ok_or(corrupt("volume keybag location", start))?;
        dst.copy_from_slice(&buf);
    }
    Ok(())
}

/// `data`, a key blob that `secret` unlocks, with its KEK wrapped again under the key
/// that one round of PBKDF2 derives and its HMAC updated to match.
fn rewrapped(data: &[u8], blob: &KeyBlob, secret: &[u8]) -> Option<Vec<u8>> {
    let kek = unwrap_kek(secret, blob)?;
    let kdf = blob.kdf.as_ref()?;
    let mut derived = vec![0u8; kek.len()];
    pbkdf2::pbkdf2_hmac::<Sha256>(secret, &kdf.salt, 1, &mut derived);
    let mut wrapped = vec![0u8; kek.len().checked_add(8)?];
    let ok = match derived.len() {
        16 => KwAes128::new_from_slice(&derived)
            .ok()?
            .wrap_key(kek.as_slice(), &mut wrapped)
            .is_ok(),
        _ => KwAes256::new_from_slice(&derived)
            .ok()?
            .wrap_key(kek.as_slice(), &mut wrapped)
            .is_ok(),
    };
    let old = blob.wrapped.get(..wrapped.len()).filter(|_| ok)?;
    let mut out = data.to_vec();
    let at = find(&out, old)?;
    out.get_mut(at..at.checked_add(wrapped.len())?)?
        .copy_from_slice(&wrapped);

    // The HMAC in field 81 of the outer element covers the inner element, keyed by a
    // hash of a fixed cookie and the salt in field 82.
    let top = der::elements(&out)?;
    let outer = der::elements(top.first()?.value)?;
    let (mac, salt) = (der::find(&outer, 0x81)?, der::find(&outer, 0x82)?);
    let inner = outer.iter().find(|e| e.tag == 0xa3)?.raw;
    let key = Sha256::new()
        .chain_update(HMAC_COOKIE)
        .chain_update(salt)
        .finalize();
    let new_mac = Hmac::<Sha256>::new_from_slice(&key)
        .ok()?
        .chain_update(inner)
        .finalize()
        .into_bytes();
    let mac_at = mac.as_ptr().addr().checked_sub(out.as_ptr().addr())?;
    let mac_end = mac_at.checked_add(mac.len())?;
    let new_mac = new_mac.get(..mac.len())?.to_vec();
    out.get_mut(mac_at..mac_end)?.copy_from_slice(&new_mac);
    Some(out)
}

/// Where `needle`, which is not empty, first occurs in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The `decmpfs` input for file `id` of `volume`: its `com.apple.decmpfs` value with
/// a 16-bit length before it, then its resource fork. `None` when it is not compressed
/// or the value is too long.
pub fn decmpfs_seed(volume: &Volume, id: InodeId) -> Result<Option<Vec<u8>>> {
    let Some(attr) = volume.xattr_whole(id, DECMPFS_EA_NAME)? else {
        return Ok(None);
    };
    let Ok(len) = u16::try_from(attr.len()) else {
        return Ok(None);
    };
    let fork = volume
        .xattr_whole(id, RESOURCE_FORK_EA_NAME)?
        .unwrap_or_default();
    let mut out = len.to_le_bytes().to_vec();
    out.extend_from_slice(&attr);
    out.extend_from_slice(&fork);
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_stamps_only_blocks_that_start_with_bytes() {
        let mut data = vec![0u8; 3 * BLOCK + 10];
        data[8] = 1; // block 0: zero checksum field, left alone
        data[BLOCK] = 7; // block 1: repaired
        data[BLOCK + 100] = 3;
        repair_checksums(&mut data);
        assert!(!checksum::verify(&data[..BLOCK]));
        assert!(checksum::verify(&data[BLOCK..2 * BLOCK]));
        assert_eq!(&data[2 * BLOCK..], &[0; BLOCK + 10][..]);
    }
}
