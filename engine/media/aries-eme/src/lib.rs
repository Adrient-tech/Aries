//! Encrypted Media Extensions core, with no JavaScript types.
//!
//! * [`cdm`]: the CDM interface and the key system registry. A licensed module
//!   (for example Widevine, which is **not** included) is plugged in with
//!   [`cdm::register_factory`].
//! * [`clearkey`]: the open Clear Key CDM.
//! * [`cenc`]: Common Encryption decryption of fragmented MP4 and (through
//!   `webm`) WebM Encryption.
//! * [`crypto`]: AES-CTR and AES-CBC sample decryption.

pub mod cdm;
pub mod cenc;
pub mod clearkey;
pub mod crypto;
mod store;
mod webm;

pub use cdm::{
    Capabilities, CdmContext, CdmError, CdmFactory, CdmMessage, CdmSession, CdmUpdate, ContentDecryptionModule,
    DecryptRequest, KeyStatus, MessageType, SessionType, factory, key_systems, register_factory,
};
pub use cenc::{Decryptor, Processed, Seig, TrackEncryption};
pub use store::set_license_store_root;
