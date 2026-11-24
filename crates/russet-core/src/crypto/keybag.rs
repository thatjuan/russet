//! Reading keybags: locate the blocks, decrypt them when they are not plaintext, check
//! type and checksum, split the entries, and decode the key blobs inside them.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use zerocopy::FromBytes;

use super::der;
use super::xts::{Xts, first_unit};
use crate::device::Blocks;
use crate::ondisk::keybag::{
    ENTRY_ALIGN, ENTRY_MAX_KEYLEN, KEYBAG_VERSION, KbLocker, KeybagEntryHeader,
};
use crate::ondisk::{ObjHeader, Prange, parse};
use crate::{Result, checksum, corrupt};

/// A keybag larger than this many blocks is treated as corrupt.
const MAX_BLOCKS: u64 = 16;
const OBJ_LEN: usize = size_of::<ObjHeader>();
const LOCKER_LEN: usize = size_of::<KbLocker>();
const ENTRY_HEADER_LEN: usize = size_of::<KeybagEntryHeader>();

/// One keybag entry. Its data holds wrapped keys, never plain ones.
pub struct KeybagEntry {
    pub uuid: [u8; 16],
    pub tag: u16,
    pub data: Vec<u8>,
}

/// A decoded keybag.
pub struct Keybag {
    entries: Vec<KeybagEntry>,
}

impl Keybag {
    /// Reads the keybag at `at`, whose object type word must be `kind`. When the blocks
    /// are not already a valid object of that type they are decrypted with XTS, `uuid`
    /// as both keys and the first block's address as the tweak base.
    pub fn read(blocks: &Blocks, at: Prange, uuid: &[u8; 16], kind: u32) -> Result<Keybag> {
        let (start, count) = (at.start.get(), at.block_count.get());
        if count == 0 || count > MAX_BLOCKS {
            return Err(corrupt("keybag location", start));
        }
        let len = usize::try_from(count)
            .ok()
            .and_then(|n| n.checked_mul(blocks.block_size() as usize))
            .ok_or(corrupt("keybag location", start))?;
        let mut buf = blocks.read(start, len, "keybag")?;
        if !is_object(&buf, kind) {
            let unit = first_unit(start, blocks.block_size());
            Xts::new(uuid, uuid).decrypt_units(unit, &mut buf);
            if !is_object(&buf, kind) {
                return Err(corrupt("keybag type or checksum", start));
            }
        }
        Keybag::parse(&buf, start)
    }

    /// Splits a verified keybag object into entries, bounds-checking every length
    /// against `kl_nbytes` and the buffer. `block` names the keybag in errors.
    pub fn parse(object: &[u8], block: u64) -> Result<Keybag> {
        let bad = |what| corrupt(what, block);
        let locker_bytes = object.get(OBJ_LEN..).unwrap_or_default();
        let locker: &KbLocker = parse(locker_bytes, "keybag header", block)?;
        if locker.version.get() != KEYBAG_VERSION {
            return Err(bad("keybag version"));
        }
        let end = usize::try_from(locker.nbytes.get())
            .ok()
            .and_then(|n| n.checked_add(OBJ_LEN))
            .filter(|&end| end <= object.len())
            .ok_or(bad("keybag length"))?;
        let body = object.get(..end).ok_or(bad("keybag length"))?;

        let mut entries = Vec::new();
        let mut off = OBJ_LEN.saturating_add(LOCKER_LEN);
        for _ in 0..locker.nkeys.get() {
            let header_bytes = body.get(off..).ok_or(bad("keybag entry"))?;
            let header: &KeybagEntryHeader = parse(header_bytes, "keybag entry", block)?;
            let keylen = header.keylen.get();
            if keylen > ENTRY_MAX_KEYLEN {
                return Err(bad("keybag entry length"));
            }
            // Every term is bounded by the buffer length or by 512, so no sum overflows.
            let data_start = off.saturating_add(ENTRY_HEADER_LEN);
            let data_end = data_start.saturating_add(usize::from(keylen));
            let data = body
                .get(data_start..data_end)
                .ok_or(bad("keybag entry length"))?;
            entries.push(KeybagEntry {
                uuid: header.uuid,
                tag: header.tag.get(),
                data: data.to_vec(),
            });
            off = data_end.next_multiple_of(ENTRY_ALIGN);
        }
        Ok(Keybag { entries })
    }

    pub fn entries(&self) -> &[KeybagEntry] {
        &self.entries
    }

    /// The data of the first entry for `uuid` with `tag`.
    pub fn get(&self, uuid: &[u8; 16], tag: u16) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|e| &e.uuid == uuid && e.tag == tag)
            .map(|e| e.data.as_slice())
    }
}

fn is_object(buf: &[u8], kind: u32) -> bool {
    let header = ObjHeader::read_from_prefix(buf).ok().map(|(h, _)| h);
    header.is_some_and(|h| h.type_and_flags.get() == kind) && checksum::verify(buf)
}

/// Key-blob flag: the key is bound to a Secure Enclave and cannot be unwrapped here.
pub const BLOB_HARDWARE: u32 = 0x1;
/// Key-blob flag: 128-bit keys, from a volume converted from CoreStorage.
pub const BLOB_CORESTORAGE: u32 = 0x2;

/// The six bytes that precede the salt in the key-blob HMAC key.
pub(crate) const HMAC_COOKIE: [u8; 6] = [0x01, 0x16, 0x20, 0x17, 0x15, 0x05];

/// PBKDF2 parameters of an unlock record.
#[derive(Clone)]
pub struct Kdf {
    pub iterations: u64,
    pub salt: Vec<u8>,
}

/// A wrapped volume key or key-encryption key, decoded from its DER structure.
pub struct KeyBlob {
    /// Field 81 of the inner element: the volume UUID in both kinds of blob seen so far.
    pub uuid: [u8; 16],
    /// The first four bytes of field 82, little-endian (`BLOB_*`).
    pub flags: u32,
    /// Field 83, the RFC 3394 wrapped key.
    pub wrapped: Vec<u8>,
    /// Fields 84 and 85, present on key-encryption-key records.
    pub kdf: Option<Kdf>,
    /// Whether the HMAC in field 81 of the outer element matches the inner element.
    pub hmac_valid: bool,
}

impl KeyBlob {
    /// Decodes a blob, or `None` when a required field is missing or malformed.
    pub fn parse(data: &[u8]) -> Option<KeyBlob> {
        let top = der::elements(data)?;
        let seq = top.first().filter(|e| e.tag == 0x30)?;
        let outer = der::elements(seq.value)?;
        let mac = der::find(&outer, 0x81)?;
        let mac_salt = der::find(&outer, 0x82)?;
        let inner_el = outer.iter().find(|e| e.tag == 0xa3)?;
        let inner = der::elements(inner_el.value)?;

        let uuid = der::find(&inner, 0x81)?.try_into().ok()?;
        let meta = der::find(&inner, 0x82)?;
        let flags = u32::from_le_bytes(meta.first_chunk::<4>().copied()?);
        let wrapped = der::find(&inner, 0x83)?.to_vec();
        let kdf = match (der::find(&inner, 0x84), der::find(&inner, 0x85)) {
            (Some(iterations), Some(salt)) => Some(Kdf {
                iterations: der::uint(iterations)?,
                salt: salt.to_vec(),
            }),
            _ => None,
        };

        let mac_key = Sha256::new()
            .chain_update(HMAC_COOKIE)
            .chain_update(mac_salt)
            .finalize();
        let hmac_valid = Hmac::<Sha256>::new_from_slice(&mac_key)
            .map(|h| h.chain_update(inner_el.raw).verify_slice(mac).is_ok())
            .unwrap_or(false);
        Some(KeyBlob {
            uuid,
            flags,
            wrapped,
            kdf,
            hmac_valid,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A DER element with a short or one-byte long-form length.
    pub(crate) fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if value.len() < 0x80 {
            out.push(value.len() as u8);
        } else {
            out.extend([0x81, value.len() as u8]);
        }
        out.extend(value);
        out
    }

    /// Builds a key blob the way macOS 27 lays it out, with a valid HMAC.
    pub(crate) fn blob(
        uuid: [u8; 16],
        flags: u32,
        wrapped: &[u8],
        kdf: Option<(u32, [u8; 16])>,
    ) -> Vec<u8> {
        let mut meta = flags.to_le_bytes().to_vec();
        meta.extend([1, 0, 0xdc, 0xd5]);
        let mut inner = [
            tlv(0x80, &[0]),
            tlv(0x81, &uuid),
            tlv(0x82, &meta),
            tlv(0x83, wrapped),
        ]
        .concat();
        if let Some((iterations, salt)) = kdf {
            inner.extend(tlv(0x84, &iterations.to_be_bytes()));
            inner.extend(tlv(0x85, &salt));
        }
        let inner = tlv(0xa3, &inner);
        let mac_salt = [3u8; 8];
        let key = Sha256::new()
            .chain_update(HMAC_COOKIE)
            .chain_update(mac_salt)
            .finalize();
        let mac = Hmac::<Sha256>::new_from_slice(&key)
            .unwrap()
            .chain_update(&inner)
            .finalize()
            .into_bytes();
        let outer = [
            tlv(0x80, &[0]),
            tlv(0x81, &mac),
            tlv(0x82, &mac_salt),
            inner,
        ]
        .concat();
        tlv(0x30, &outer)
    }

    #[test]
    fn decodes_a_blob_and_checks_its_hmac() {
        let mut bytes = blob([9; 16], 0x10, &[7; 40], Some((100_000, [5; 16])));
        let b = KeyBlob::parse(&bytes).unwrap();
        assert_eq!((b.uuid, b.flags, b.wrapped.len()), ([9; 16], 0x10, 40));
        let kdf = b.kdf.unwrap();
        assert_eq!((kdf.iterations, kdf.salt), (100_000, vec![5; 16]));
        assert!(b.hmac_valid);

        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        assert!(!KeyBlob::parse(&bytes).unwrap().hmac_valid);
        assert!(KeyBlob::parse(&bytes[..bytes.len() - 2]).is_none());
    }

    /// An object header and locker followed by `entries` (uuid byte, tag, data).
    fn keybag(nbytes: Option<u32>, entries: &[(u8, u16, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (uuid, tag, data) in entries {
            body.extend([*uuid; 16]);
            body.extend(tag.to_le_bytes());
            body.extend((data.len() as u16).to_le_bytes());
            body.extend([0; 4]);
            body.extend(*data);
            body.resize(body.len().next_multiple_of(16), 0);
        }
        let mut out = vec![0u8; 32];
        out.extend(2u16.to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend(nbytes.unwrap_or(16 + body.len() as u32).to_le_bytes());
        out.extend([0; 8]);
        out.extend(body);
        out.resize(4096, 0);
        out
    }

    #[test]
    fn splits_entries_on_16_byte_boundaries() {
        let bag = Keybag::parse(
            &keybag(
                None,
                &[(1, 3, &[0xaa; 16]), (1, 2, &[0xbb; 5]), (2, 4, b"hint")],
            ),
            0,
        )
        .unwrap();
        assert_eq!(bag.entries().len(), 3);
        assert_eq!(bag.get(&[1; 16], 2), Some(&[0xbb; 5][..]));
        assert_eq!(bag.get(&[2; 16], 4), Some(&b"hint"[..]));
        assert_eq!(bag.get(&[2; 16], 3), None);
    }

    #[test]
    fn rejects_entries_past_kl_nbytes() {
        let bytes = keybag(Some(16 + 24 + 10), &[(1, 3, &[0xaa; 16])]);
        assert!(Keybag::parse(&bytes, 0).is_err());
        let bytes = keybag(Some(5000), &[(1, 3, &[0xaa; 16])]);
        assert!(Keybag::parse(&bytes, 0).is_err());
    }
}
