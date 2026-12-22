//! The Content Decryption Module (CDM) interface and the key system registry.
//!
//! Aries ships one CDM: the open Clear Key system (`org.w3.clearkey`).
//! **Widevine (`com.widevine.alpha`) is not included and is not available
//! here.** It needs Google's licence and the proprietary Widevine CDM binary.
//! A licensed module plugs in through [`register_factory`]: implement
//! [`CdmFactory`] and [`ContentDecryptionModule`] (an adapter that loads the
//! licensed library), register it at start-up, and `requestMediaKeySystemAccess`
//! for that key system starts to succeed with no other change. Until then it
//! rejects with `NotSupportedError`.

use crate::crypto::{Scheme, Subsample};
use parking_lot::RwLock;
use std::{collections::HashMap, fmt, sync::Arc, sync::LazyLock};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionType {
    Temporary,
    PersistentLicense,
}

impl SessionType {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "temporary" => Some(Self::Temporary),
            "persistent-license" => Some(Self::PersistentLicense),
            _ => None,
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Temporary => "temporary",
            Self::PersistentLicense => "persistent-license",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyStatus {
    Usable,
    Expired,
    Released,
    OutputRestricted,
    OutputDownscaled,
    StatusPending,
    InternalError,
}

impl KeyStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usable => "usable",
            Self::Expired => "expired",
            Self::Released => "released",
            Self::OutputRestricted => "output-restricted",
            Self::OutputDownscaled => "output-downscaled",
            Self::StatusPending => "status-pending",
            Self::InternalError => "internal-error",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageType {
    LicenseRequest,
    LicenseRenewal,
    LicenseRelease,
    IndividualizationRequest,
}

impl MessageType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LicenseRequest => "license-request",
            Self::LicenseRenewal => "license-renewal",
            Self::LicenseRelease => "license-release",
            Self::IndividualizationRequest => "individualization-request",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CdmMessage {
    pub kind: MessageType,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CdmUpdate {
    pub messages: Vec<CdmMessage>,
    pub key_statuses_changed: bool,
    pub expiration_ms: Option<f64>,
}

/// An error that maps onto a DOMException (or TypeError) name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CdmError {
    Type(String),
    NotSupported(String),
    InvalidState(String),
    InvalidAccess(String),
    QuotaExceeded(String),
    Unknown(String),
}

impl CdmError {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Type(_) => "TypeError",
            Self::NotSupported(_) => "NotSupportedError",
            Self::InvalidState(_) => "InvalidStateError",
            Self::InvalidAccess(_) => "InvalidAccessError",
            Self::QuotaExceeded(_) => "QuotaExceededError",
            Self::Unknown(_) => "UnknownError",
        }
    }
}

impl fmt::Display for CdmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Type(m) | Self::NotSupported(m) | Self::InvalidState(m) | Self::InvalidAccess(m)
        | Self::QuotaExceeded(m) | Self::Unknown(m)) = self;
        f.write_str(m)
    }
}

impl std::error::Error for CdmError {}

/// One protected region to decrypt in place.
pub struct DecryptRequest<'a> {
    pub key_id: &'a [u8],
    pub scheme: Scheme,
    pub iv: &'a [u8],
    pub subsamples: &'a [Subsample],
    /// `(crypt_byte_block, skip_byte_block)` for the pattern schemes.
    pub pattern: (u8, u8),
    pub data: &'a mut [u8],
}

/// One license session of a CDM.
pub trait CdmSession: Send {
    fn session_type(&self) -> SessionType;
    /// The `MediaKeySession.sessionId` value (stable for persistent sessions).
    fn session_id(&self) -> &str;
    fn generate_request(&mut self, init_data_type: &str, init_data: &[u8]) -> Result<Vec<CdmMessage>, CdmError>;
    /// Loads a stored persistent session; `Ok(false)` when none exists.
    fn load(&mut self, _session_id: &str) -> Result<bool, CdmError> {
        Ok(false)
    }
    fn update(&mut self, response: &[u8]) -> Result<CdmUpdate, CdmError>;
    fn close(&mut self) -> Result<(), CdmError>;
    fn remove(&mut self) -> Result<CdmUpdate, CdmError>;
    fn key_statuses(&self) -> Vec<(Vec<u8>, KeyStatus)>;
    fn expiration_ms(&self) -> Option<f64> {
        None
    }
}

/// What `requestMediaKeySystemAccess` may be answered with for a key system.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Capabilities {
    pub init_data_types: Vec<&'static str>,
    pub session_types: Vec<&'static str>,
    /// Container MIME prefixes, for example `video/mp4`.
    pub video_mime_types: Vec<&'static str>,
    pub audio_mime_types: Vec<&'static str>,
    /// Accepted robustness strings; the empty string is always allowed.
    pub robustness: Vec<&'static str>,
    pub persistent_state: bool,
    pub distinctive_identifier: bool,
}

/// One instance per `MediaKeys` object.
pub trait ContentDecryptionModule: Send + Sync {
    fn key_system(&self) -> &str;
    fn create_session(&self, kind: SessionType, session_id: String) -> Result<Box<dyn CdmSession>, CdmError>;
    /// `Ok(false)` when the key system does not use server certificates.
    fn set_server_certificate(&self, _certificate: &[u8]) -> Result<bool, CdmError> {
        Ok(false)
    }
    /// True when a usable key for `key_id` is present in any open session.
    fn has_key(&self, key_id: &[u8]) -> bool;
    /// Decrypts `request.data` in place.
    fn decrypt(&self, request: &mut DecryptRequest<'_>) -> Result<(), CdmError>;
}

/// Who a `MediaKeys` object belongs to.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CdmContext {
    /// Serialized origin of the document; `"null"` disables persistent state.
    pub origin: String,
}

pub trait CdmFactory: Send + Sync {
    fn key_system(&self) -> &str;
    fn capabilities(&self) -> Capabilities;
    fn create(&self, context: &CdmContext) -> Result<Arc<dyn ContentDecryptionModule>, CdmError>;
}

static FACTORIES: LazyLock<RwLock<HashMap<String, Arc<dyn CdmFactory>>>> = LazyLock::new(|| {
    let mut map: HashMap<String, Arc<dyn CdmFactory>> = HashMap::new();
    let clearkey: Arc<dyn CdmFactory> = Arc::new(crate::clearkey::ClearKeyFactory);
    map.insert(clearkey.key_system().to_owned(), clearkey);
    RwLock::new(map)
});

/// Registers (or replaces) the factory for its key system. This is how a
/// licensed CDM module is plugged in.
pub fn register_factory(factory: Arc<dyn CdmFactory>) {
    FACTORIES.write().insert(factory.key_system().to_owned(), factory);
}

pub fn factory(key_system: &str) -> Option<Arc<dyn CdmFactory>> {
    FACTORIES.read().get(key_system).cloned()
}

/// Key systems that are registered, sorted.
pub fn key_systems() -> Vec<String> {
    let mut names: Vec<String> = FACTORIES.read().keys().cloned().collect();
    names.sort();
    names
}
