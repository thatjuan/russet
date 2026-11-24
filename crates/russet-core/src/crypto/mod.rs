//! Software encryption: keybags, unlock with a password or recovery key, and the
//! XTS-AES-128 transform. The layout macOS 27 writes is in `docs/format/keybag.md`.

pub mod der;
pub mod keybag;
pub mod unlock;
pub mod xts;

pub use unlock::{EncryptionState, RecordKind, UnlockRecord, VolumeKey, encryption_state, unlock};
pub use xts::Xts;
