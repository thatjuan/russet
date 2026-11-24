//! Deciding whether a volume can be unlocked here, and unlocking it: PBKDF2 over the
//! secret, RFC 3394 unwrap of the key-encryption key, then of the volume key, checked
//! by decrypting the catalog root.

use aes_kw::{KeyInit, KwAes128, KwAes256};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use zerocopy::FromBytes;
use zeroize::Zeroizing;

use super::keybag::{BLOB_CORESTORAGE, BLOB_HARDWARE, KeyBlob, Keybag};
use super::xts::{Xts, first_unit};
use crate::cache::{SMALL_NODE_BYTES, node_cache};
use crate::container::Container;
use crate::omap::Omap;
use crate::ondisk::keybag::{
    TAG_VOLUME_KEY, TAG_VOLUME_UNLOCK_RECORDS, TYPE_CONTAINER_KEYBAG, TYPE_VOLUME_KEYBAG,
};
use crate::ondisk::omap::{OMAP_DECRYPTING, OMAP_ENCRYPTING, OMAP_KEYROLLING, VAL_ENCRYPTED};
use crate::ondisk::superblock::NX_CRYPTO_SW;
use crate::ondisk::volume::{FS_ONEKEY, FS_UNENCRYPTED};
use crate::ondisk::{ApfsSuperblock, Prange};
use crate::{Error, Result, Unsupported, checksum, corrupt};

/// Records asking for more PBKDF2 iterations than this are not tried.
pub const MAX_ITERATIONS: u64 = 10_000_000;

/// What a volume's encryption allows, as `russet info` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncryptionState {
    Unencrypted,
    /// Every key is on the disk; the volume can be unlocked with one of these records.
    Software {
        records: Vec<UnlockRecord>,
    },
    /// The keys are tied to the Secure Enclave of the Mac that made the volume.
    HardwareBound,
    PerFileKeys,
    /// Encryption, decryption or key rolling is in progress.
    InTransition,
}

impl EncryptionState {
    /// The refusal this state calls for, `None` when the volume can be opened.
    pub fn refusal(&self) -> Option<Unsupported> {
        match self {
            EncryptionState::Unencrypted | EncryptionState::Software { .. } => None,
            EncryptionState::HardwareBound => Some(Unsupported::HardwareBound),
            EncryptionState::PerFileKeys => Some(Unsupported::PerFileKeys),
            EncryptionState::InTransition => Some(Unsupported::EncryptionInTransition),
        }
    }
}

/// One crypto user of a volume: an entry of its volume keybag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnlockRecord {
    pub uuid: [u8; 16],
    pub kind: RecordKind,
    /// PBKDF2 iterations, zero when the record has none.
    pub iterations: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordKind {
    /// The user `diskutil` creates with a passphrase; its UUID is the volume's.
    DiskUser,
    /// An Open Directory user, named by the account's GeneratedUID.
    User,
    PersonalRecoveryKey,
    Institutional,
    ICloud,
    /// A record whose key blob could not be decoded.
    Unknown,
}

impl RecordKind {
    /// Whether a password or recovery key can unlock a record of this kind.
    fn takes_secret(self) -> bool {
        matches!(
            self,
            RecordKind::DiskUser | RecordKind::User | RecordKind::PersonalRecoveryKey
        )
    }
}

/// The fixed crypto-user UUIDs of recovery records, as stored.
const PERSONAL_RECOVERY: [u8; 16] = uuid(0xEBC6C064_0000_11AA_AA11_00306543ECAC);
const INSTITUTIONAL_RECOVERY: [u8; 16] = uuid(0xC064EBC6_0000_11AA_AA11_00306543ECAC);
const INSTITUTIONAL_USER: [u8; 16] = uuid(0x2FA31400_BAFF_4DE7_AE2A_C3AA6E1FD340);
const ICLOUD_RECOVERY: [u8; 16] = uuid(0x64C0C6EB_0000_11AA_AA11_00306543ECAC);
const ICLOUD_USER: [u8; 16] = uuid(0xEC1C2AD9_B618_4ED6_BD8D_50F361C27507);

/// A UUID's bytes in the order it is written.
const fn uuid(value: u128) -> [u8; 16] {
    value.to_be_bytes()
}

/// A volume encryption key: two 16-byte XTS-AES-128 keys. Zeroed on drop; it has no
/// `Debug` output.
pub struct VolumeKey(Zeroizing<[u8; 32]>);

impl VolumeKey {
    /// A key from its 32 raw bytes, such as a `--key-file`.
    pub fn from_bytes(bytes: [u8; 32]) -> VolumeKey {
        VolumeKey(Zeroizing::new(bytes))
    }

    /// Whether this is the all-zero key in a build made by `cargo fuzz`, which sets
    /// `cfg(fuzzing)`. `Volume::open` then reads the encrypted volume's metadata and
    /// data without decrypting, so that the fuzz seeds can hold them in plaintext and
    /// mutations reach the catalog decoders. Always false in other builds.
    pub(crate) fn is_fuzzing_plaintext(&self) -> bool {
        cfg!(fuzzing) && self.0.iter().all(|&b| b == 0)
    }

    /// The 32 raw bytes, XTS key 1 then key 2, for test tools that must encrypt with
    /// this key, such as the encrypted-extent experiment in `harness/experiments/`.
    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The XTS cipher for this volume's metadata and file data.
    pub fn xts(&self) -> Xts {
        let (key1, key2) = self.0.split_at(16);
        let half = |k: &[u8]| <[u8; 16]>::try_from(k).unwrap_or_default();
        Xts::new(&half(key1), &half(key2))
    }
}

/// The classification of a volume, plus its key blobs when it is software-encrypted.
enum Classified {
    Other(EncryptionState),
    Software(VolumeKeys),
}

/// A software-encrypted volume's wrapped volume key and unlock records.
struct VolumeKeys {
    vek: KeyBlob,
    records: Vec<(UnlockRecord, Option<KeyBlob>)>,
}

/// Classifies `volume`, a volume of `container`, reading its keybags when needed.
pub fn encryption_state(container: &Container, volume: &ApfsSuperblock) -> Result<EncryptionState> {
    Ok(match classify(container, volume)? {
        Classified::Other(state) => state,
        Classified::Software(keys) => EncryptionState::Software {
            records: keys.records.into_iter().map(|(r, _)| r).collect(),
        },
    })
}

/// Finds the volume key of `volume` with `secret`, a password or personal recovery key,
/// trying every record that takes one, or only the record `only_user`. The key is
/// returned only once it decrypts the catalog root to a valid checksum.
pub fn unlock(
    container: &Container,
    volume: &ApfsSuperblock,
    secret: &[u8],
    only_user: Option<[u8; 16]>,
) -> Result<VolumeKey> {
    let keys = match classify(container, volume)? {
        Classified::Software(keys) => keys,
        Classified::Other(state) => {
            return Err(state.refusal().map_or(Error::NotFound, Error::from));
        }
    };
    let candidates: Vec<&KeyBlob> = keys
        .records
        .iter()
        .filter(|(r, _)| r.kind.takes_secret() && only_user.is_none_or(|u| u == r.uuid))
        .filter_map(|(_, blob)| blob.as_ref())
        .filter(|blob| blob.hmac_valid)
        .filter(|blob| {
            blob.kdf
                .as_ref()
                .is_some_and(|k| k.iterations <= MAX_ITERATIONS)
        })
        .collect();
    let keys_found = unwrap_volume_key(&candidates, &keys.vek, secret)?;
    for key in keys_found {
        if catalog_root_decrypts(container, volume, &key)? {
            return Ok(key);
        }
    }
    let block = container.keylocker().start.get();
    Err(corrupt("volume key (catalog root does not decrypt)", block))
}

/// Tries every variant of `secret` against every record, in parallel, and unwraps the
/// volume key with the first key-encryption key found. A 128-bit volume key under a
/// 256-bit KEK has two readings, so every candidate key is returned.
fn unwrap_volume_key(records: &[&KeyBlob], vek: &KeyBlob, secret: &[u8]) -> Result<Vec<VolumeKey>> {
    let variants = secret_variants(secret);
    let attempts: Vec<(&[u8], &KeyBlob)> = variants
        .iter()
        .flat_map(|v| records.iter().map(move |&r| (v.as_slice(), r)))
        .collect();
    let kek = attempts
        .par_iter()
        .find_map_first(|&(secret, record)| unwrap_kek(secret, record))
        .ok_or(Error::WrongSecret {
            records_tried: records.len(),
        })?;
    Ok(unwrap_vek(&kek, vek))
}

/// PBKDF2-HMAC-SHA256 over `secret`, then RFC 3394 unwrap of the record's KEK. `None`
/// when the integrity check fails, which means the secret is wrong for this record.
pub(crate) fn unwrap_kek(secret: &[u8], record: &KeyBlob) -> Option<Zeroizing<Vec<u8>>> {
    let kdf = record.kdf.as_ref()?;
    let len = if record.flags & BLOB_CORESTORAGE != 0 {
        16
    } else {
        32
    };
    let mut derived = Zeroizing::new([0u8; 32]);
    let derived = derived.get_mut(..len)?;
    let rounds = u32::try_from(kdf.iterations).ok()?;
    // A fuzzing build derives with one round, so that each input runs in microseconds;
    // its seeds are rewrapped to match (`fuzz::rewrap_for_fuzzing`).
    let rounds = if cfg!(fuzzing) { 1 } else { rounds };
    pbkdf2::pbkdf2_hmac::<Sha256>(secret, &kdf.salt, rounds, derived);
    key_unwrap(derived, record.wrapped.get(..len.checked_add(8)?)?)
}

/// Unwraps the volume key with `kek`. A CoreStorage-flagged key is 16 bytes, and the
/// second XTS key is the first half of SHA-256 of it followed by the blob's UUID.
fn unwrap_vek(kek: &[u8], vek: &KeyBlob) -> Vec<VolumeKey> {
    if vek.flags & BLOB_CORESTORAGE == 0 {
        let key = vek.wrapped.get(..40).and_then(|w| key_unwrap(kek, w));
        return key.and_then(|k| volume_key(&k)).into_iter().collect();
    }
    let Some(wrapped) = vek.wrapped.get(..24) else {
        return Vec::new();
    };
    // Under a 256-bit KEK, sources disagree whether the KEK or its first half unwraps.
    let keks = [Some(kek), kek.get(..16).filter(|_| kek.len() == 32)];
    keks.into_iter()
        .flatten()
        .filter_map(|kek| key_unwrap(kek, wrapped))
        .filter_map(|key1| {
            let hash = Sha256::new()
                .chain_update(key1.as_slice())
                .chain_update(vek.uuid)
                .finalize();
            let mut key = Zeroizing::new([0u8; 32]);
            key.get_mut(..16)?.copy_from_slice(key1.get(..16)?);
            key.get_mut(16..)?.copy_from_slice(hash.get(..16)?);
            volume_key(key.as_slice())
        })
        .collect()
}

fn volume_key(bytes: &[u8]) -> Option<VolumeKey> {
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(bytes.get(..32).filter(|_| bytes.len() == 32)?);
    Some(VolumeKey(key))
}

/// RFC 3394 unwrap with a 128- or 256-bit key; `None` when the integrity value is wrong.
fn key_unwrap(kek: &[u8], wrapped: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(vec![0u8; wrapped.len().checked_sub(8)?]);
    let ok = match kek.len() {
        16 => KwAes128::new_from_slice(kek)
            .ok()?
            .unwrap_key(wrapped, &mut out)
            .is_ok(),
        32 => KwAes256::new_from_slice(kek)
            .ok()?
            .unwrap_key(wrapped, &mut out)
            .is_ok(),
        _ => false,
    };
    ok.then_some(out)
}

/// The forms of `secret` to try, in order and without repeats: the bytes as given, NFC,
/// NFD, and for a recovery-key string (six groups of four) the same without hyphens.
fn secret_variants(secret: &[u8]) -> Vec<Zeroizing<Vec<u8>>> {
    let mut out = vec![Zeroizing::new(secret.to_vec())];
    if let Ok(text) = std::str::from_utf8(secret) {
        out.push(Zeroizing::new(text.nfc().collect::<String>().into_bytes()));
        out.push(Zeroizing::new(text.nfd().collect::<String>().into_bytes()));
        if looks_like_recovery_key(text) {
            out.push(Zeroizing::new(text.replace('-', "").into_bytes()));
        }
    }
    let mut unique: Vec<Zeroizing<Vec<u8>>> = Vec::new();
    for v in out {
        if !unique.contains(&v) {
            unique.push(v);
        }
    }
    unique
}

fn looks_like_recovery_key(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 6
        && groups
            .iter()
            .all(|g| g.len() == 4 && g.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Whether `key` decrypts the catalog root of `volume` to a valid object. The root is
/// found through the volume's object map; its tweak base is its physical address.
fn catalog_root_decrypts(
    container: &Container,
    volume: &ApfsSuperblock,
    key: &VolumeKey,
) -> Result<bool> {
    let blocks = container.blocks();
    let omap_addr = volume.omap_oid.get();
    let omap = Omap::open(blocks.clone(), omap_addr, node_cache(SMALL_NODE_BYTES), 16)?;
    let root = omap
        .lookup(volume.root_tree_oid.get(), container.xid())?
        .ok_or(corrupt("catalog root mapping", omap_addr))?;
    if root.flags & VAL_ENCRYPTED == 0 {
        return Err(corrupt(
            "catalog root of an encrypted volume is not encrypted",
            root.paddr,
        ));
    }
    let size = blocks.block_size();
    let mut node = blocks.read(root.paddr, size as usize, "catalog root")?;
    key.xts()
        .decrypt_units(first_unit(root.paddr, size), &mut node);
    Ok(checksum::verify(&node))
}

fn classify(container: &Container, volume: &ApfsSuperblock) -> Result<Classified> {
    let omap = Omap::open(
        container.blocks().clone(),
        volume.omap_oid.get(),
        node_cache(SMALL_NODE_BYTES),
        16,
    )?;
    if volume.er_state_oid.get() != 0
        || omap.flags() & (OMAP_ENCRYPTING | OMAP_DECRYPTING | OMAP_KEYROLLING) != 0
    {
        return Ok(Classified::Other(EncryptionState::InTransition));
    }
    let fs_flags = volume.fs_flags.get();
    if fs_flags & FS_UNENCRYPTED != 0 {
        return Ok(Classified::Other(EncryptionState::Unencrypted));
    }
    if container.superblock().flags.get() & NX_CRYPTO_SW == 0 {
        return Ok(Classified::Other(EncryptionState::HardwareBound));
    }
    if fs_flags & FS_ONEKEY == 0 {
        return Ok(Classified::Other(EncryptionState::PerFileKeys));
    }
    let keys = read_keys(container, volume)?;
    let hardware = std::iter::once(Some(&keys.vek))
        .chain(keys.records.iter().map(|(_, b)| b.as_ref()))
        .flatten()
        .any(|b| b.flags & BLOB_HARDWARE != 0);
    if hardware {
        return Ok(Classified::Other(EncryptionState::HardwareBound));
    }
    Ok(Classified::Software(keys))
}

/// Where the volume keybag of volume `uuid` is, from the container keybag; `None` when the
/// container has no keybag or no entry for the volume.
pub(crate) fn volume_keybag_location(
    container: &Container,
    uuid: &[u8; 16],
) -> Result<Option<Prange>> {
    let locker = container.keylocker();
    if locker.block_count.get() == 0 {
        return Ok(None);
    }
    let bag = Keybag::read(
        container.blocks(),
        locker,
        &container.uuid(),
        TYPE_CONTAINER_KEYBAG,
    )?;
    Ok(bag
        .get(uuid, TAG_VOLUME_UNLOCK_RECORDS)
        .and_then(|d| Prange::read_from_prefix(d).ok())
        .map(|(p, _)| p))
}

/// Reads the container keybag, the volume's wrapped key in it, and its volume keybag.
fn read_keys(container: &Container, volume: &ApfsSuperblock) -> Result<VolumeKeys> {
    let blocks = container.blocks();
    let locker = container.keylocker();
    let at = locker.start.get();
    let bag = Keybag::read(blocks, locker, &container.uuid(), TYPE_CONTAINER_KEYBAG)?;
    let uuid = volume.uuid;
    let vek = bag
        .get(&uuid, TAG_VOLUME_KEY)
        .and_then(KeyBlob::parse)
        .ok_or(corrupt("volume key entry", at))?;
    let location = bag
        .get(&uuid, TAG_VOLUME_UNLOCK_RECORDS)
        .and_then(|d| Prange::read_from_prefix(d).ok())
        .map(|(p, _)| p)
        .ok_or(corrupt("volume keybag entry", at))?;
    let volume_bag = Keybag::read(blocks, location, &uuid, TYPE_VOLUME_KEYBAG)?;
    let records = volume_bag
        .entries()
        .iter()
        .filter(|e| e.tag == TAG_VOLUME_UNLOCK_RECORDS)
        .map(|e| {
            let blob = KeyBlob::parse(&e.data);
            let iterations = blob
                .as_ref()
                .and_then(|b| b.kdf.as_ref())
                .map_or(0, |k| u32::try_from(k.iterations).unwrap_or(u32::MAX));
            let kind = match &blob {
                None => RecordKind::Unknown,
                Some(_) => record_kind(&e.uuid, &uuid),
            };
            let record = UnlockRecord {
                uuid: e.uuid,
                kind,
                iterations,
            };
            (record, blob)
        })
        .collect();
    Ok(VolumeKeys { vek, records })
}

pub(crate) fn record_kind(user: &[u8; 16], volume: &[u8; 16]) -> RecordKind {
    match *user {
        u if &u == volume => RecordKind::DiskUser,
        PERSONAL_RECOVERY => RecordKind::PersonalRecoveryKey,
        INSTITUTIONAL_RECOVERY | INSTITUTIONAL_USER => RecordKind::Institutional,
        ICLOUD_RECOVERY | ICLOUD_USER => RecordKind::ICloud,
        _ => RecordKind::User,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::keybag::tests::blob;
    use aes_kw::KwAes256;

    fn wrap(kek: &[u8; 32], key: &[u8; 32]) -> Vec<u8> {
        let mut out = vec![0u8; 40];
        KwAes256::new_from_slice(kek)
            .unwrap()
            .wrap_key(key, &mut out)
            .unwrap();
        out
    }

    /// A KEK record for `secret` under `user` and the volume key it wraps, built with
    /// our own wrap code.
    fn record(user: [u8; 16], secret: &[u8], kek: [u8; 32], vek: [u8; 32]) -> (KeyBlob, KeyBlob) {
        let (salt, iterations) = ([0x11; 16], 1000);
        let mut derived = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha256>(secret, &salt, iterations, &mut derived);
        let kek_blob = blob(user, 0, &wrap(&derived, &kek), Some((iterations, salt)));
        let vek_blob = blob([0xaa; 16], 0, &wrap(&kek, &vek), None);
        (
            KeyBlob::parse(&kek_blob).unwrap(),
            KeyBlob::parse(&vek_blob).unwrap(),
        )
    }

    #[test]
    fn personal_recovery_key_unwraps_the_volume_key() {
        let key = "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ";
        let (kek, vek) = record(PERSONAL_RECOVERY, key.as_bytes(), [0x22; 32], [0x33; 32]);
        assert_eq!(
            record_kind(&PERSONAL_RECOVERY, &[0xaa; 16]),
            RecordKind::PersonalRecoveryKey
        );

        let found = unwrap_volume_key(&[&kek], &vek, key.as_bytes()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(*found[0].0, [0x33; 32]);

        let wrong = unwrap_volume_key(&[&kek], &vek, b"ABCD-EFGH-JKLM-NPQR-STUV-WXYA");
        assert!(matches!(
            wrong,
            Err(Error::WrongSecret { records_tried: 1 })
        ));
    }

    #[test]
    fn a_recovery_key_is_also_tried_without_hyphens() {
        let (kek, vek) = record(
            PERSONAL_RECOVERY,
            b"ABCDEFGHJKLMNPQRSTUVWXYZ",
            [1; 32],
            [2; 32],
        );
        let found = unwrap_volume_key(&[&kek], &vek, b"ABCD-EFGH-JKLM-NPQR-STUV-WXYZ").unwrap();
        assert_eq!(*found[0].0, [2; 32]);
    }

    #[test]
    fn passwords_are_tried_as_given_then_nfc_then_nfd() {
        let nfd = "cafe\u{301}";
        let variants = secret_variants(nfd.as_bytes());
        let got: Vec<&[u8]> = variants.iter().map(|v| v.as_slice()).collect();
        assert_eq!(got, [nfd.as_bytes(), "caf\u{e9}".as_bytes()]);
        assert_eq!(secret_variants(b"plain").len(), 1);
        assert_eq!(secret_variants(&[0xff, 0xfe]).len(), 1);
        assert!(!looks_like_recovery_key("ABCD-EFGH-JKLM-NPQR-STUV"));
    }

    #[test]
    fn corestorage_keys_derive_the_second_xts_key() {
        let mut kw = vec![0u8; 24];
        KwAes128::new_from_slice(&[4; 16])
            .unwrap()
            .wrap_key(&[5; 16], &mut kw)
            .unwrap();
        let vek = KeyBlob::parse(&blob(
            [6; 16],
            BLOB_CORESTORAGE,
            &[kw, vec![0; 16]].concat(),
            None,
        ))
        .unwrap();
        let keys = unwrap_vek(&[4; 16], &vek);
        assert_eq!(keys.len(), 1);
        let want = Sha256::new()
            .chain_update([5u8; 16])
            .chain_update([6u8; 16])
            .finalize();
        assert_eq!(&keys[0].0[..16], &[5; 16]);
        assert_eq!(&keys[0].0[16..], &want[..16]);
    }

    #[test]
    fn fixed_uuids_name_their_kinds() {
        assert_eq!(PERSONAL_RECOVERY[..4], [0xEB, 0xC6, 0xC0, 0x64]);
        assert_eq!(record_kind(&ICLOUD_USER, &[0; 16]), RecordKind::ICloud);
        assert_eq!(
            record_kind(&INSTITUTIONAL_RECOVERY, &[0; 16]),
            RecordKind::Institutional
        );
        assert_eq!(record_kind(&[7; 16], &[7; 16]), RecordKind::DiskUser);
        assert_eq!(record_kind(&[7; 16], &[8; 16]), RecordKind::User);
    }
}
