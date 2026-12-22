//! The open Clear Key CDM (`org.w3.clearkey`, W3C EME section 9).
//!
//! License request: `{"kids":["<base64url key id>", ...],"type":"temporary"}`.
//! License response (JSON Web Key Set):
//! `{"keys":[{"kty":"oct","kid":"<b64url>","k":"<b64url 16 bytes>"}],"type":"temporary"}`.
//!
//! `persistent-license` sessions keep their keys in the license store
//! (`crate::store`) under the document's origin. `load(sessionId)` restores
//! them. `remove()` sends a `license-release` message
//! `{"kids":[...]}`; the application's next `update()` (any JSON with
//! `"kids"`, the release acknowledgement) deletes the record.

use crate::cdm::{
    Capabilities, CdmContext, CdmError, CdmFactory, CdmMessage, CdmSession, CdmUpdate,
    ContentDecryptionModule, DecryptRequest, KeyStatus, MessageType, SessionType,
};
use crate::crypto::decrypt_sample;
use crate::store::{self, StoredKeys};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use std::{collections::HashMap, sync::Arc};

pub const KEY_SYSTEM: &str = "org.w3.clearkey";
/// System id of the W3C common PSSH box (also used by Clear Key).
const COMMON_SYSTEM_ID: [u8; 16] = [
    0x10, 0x77, 0xef, 0xec, 0xc0, 0xb2, 0x4d, 0x02, 0xac, 0xe3, 0x3c, 0x1e, 0x52, 0xe2, 0xfb, 0x4b,
];
const MAX_KEYS_PER_LICENSE: usize = 256;
const MAX_SESSIONS: usize = 64;

pub struct ClearKeyFactory;

impl CdmFactory for ClearKeyFactory {
    fn key_system(&self) -> &str {
        KEY_SYSTEM
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            init_data_types: vec!["cenc", "keyids", "webm"],
            session_types: vec!["temporary", "persistent-license"],
            video_mime_types: vec!["video/mp4", "video/webm"],
            audio_mime_types: vec!["audio/mp4", "audio/webm"],
            robustness: vec![],
            persistent_state: true,
            distinctive_identifier: false,
        }
    }
    fn create(&self, context: &CdmContext) -> Result<Arc<dyn ContentDecryptionModule>, CdmError> {
        Ok(Arc::new(ClearKeyCdm {
            shared: Arc::new(Mutex::new(Shared::default())),
            origin: context.origin.clone(),
        }))
    }
}

/// session id -> (key id -> key)
#[derive(Default)]
struct Shared {
    sessions: HashMap<String, StoredKeys>,
}

impl Shared {
    fn key(&self, key_id: &[u8]) -> Option<[u8; 16]> {
        self.sessions.values().find_map(|keys| keys.get(key_id).copied())
    }
}

pub struct ClearKeyCdm {
    shared: Arc<Mutex<Shared>>,
    origin: String,
}

fn random_session_id() -> String {
    let mut bytes = [0_u8; 16];
    if openssl::rand::rand_bytes(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        bytes.copy_from_slice(&nanos.to_le_bytes());
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl ContentDecryptionModule for ClearKeyCdm {
    fn key_system(&self) -> &str {
        KEY_SYSTEM
    }

    fn create_session(&self, kind: SessionType, session_id: String) -> Result<Box<dyn CdmSession>, CdmError> {
        if kind == SessionType::PersistentLicense && (self.origin.is_empty() || self.origin == "null") {
            return Err(CdmError::NotSupported("persistent licenses need a document origin".into()));
        }
        let id = if kind == SessionType::PersistentLicense { random_session_id() } else { session_id };
        let mut shared = self.shared.lock();
        if shared.sessions.len() >= MAX_SESSIONS {
            return Err(CdmError::QuotaExceeded("too many open key sessions".into()));
        }
        shared.sessions.insert(id.clone(), StoredKeys::new());
        Ok(Box::new(ClearKeySession {
            id,
            kind,
            origin: self.origin.clone(),
            shared: self.shared.clone(),
            started: false,
            closed: false,
            releasing: false,
        }))
    }

    fn has_key(&self, key_id: &[u8]) -> bool {
        self.shared.lock().key(key_id).is_some()
    }

    fn decrypt(&self, request: &mut DecryptRequest<'_>) -> Result<(), CdmError> {
        let key = self
            .shared
            .lock()
            .key(request.key_id)
            .ok_or_else(|| CdmError::InvalidState("no key for this key id".into()))?;
        decrypt_sample(request.scheme, &key, request.iv, request.subsamples, request.pattern, request.data)
            .map_err(CdmError::Unknown)
    }
}

struct ClearKeySession {
    id: String,
    kind: SessionType,
    origin: String,
    shared: Arc<Mutex<Shared>>,
    started: bool,
    closed: bool,
    /// `remove()` sent a release message and waits for the acknowledgement.
    releasing: bool,
}

/// Key ids from `pssh` boxes. Boxes of other systems and version 0 boxes carry none.
fn kids_from_pssh(data: &[u8]) -> Vec<Vec<u8>> {
    let mut kids = Vec::new();
    let mut at = 0;
    while at + 32 <= data.len() {
        let size = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        if size < 32 || at + size > data.len() || &data[at + 4..at + 8] != b"pssh" {
            break;
        }
        let version = data[at + 8];
        if data[at + 12..at + 28] == COMMON_SYSTEM_ID && version == 1 {
            let count = u32::from_be_bytes([data[at + 28], data[at + 29], data[at + 30], data[at + 31]]) as usize;
            let mut cursor = at + 32;
            for _ in 0..count.min(MAX_KEYS_PER_LICENSE) {
                if cursor + 16 > at + size {
                    break;
                }
                kids.push(data[cursor..cursor + 16].to_vec());
                cursor += 16;
            }
        }
        at += size;
    }
    kids
}

fn kids_from_json(data: &[u8]) -> Result<Vec<Vec<u8>>, CdmError> {
    let invalid = || CdmError::Type("the keyids init data is not valid".into());
    let value: serde_json::Value = serde_json::from_slice(data).map_err(|_| invalid())?;
    let list = value.get("kids").and_then(|kids| kids.as_array()).ok_or_else(invalid)?;
    list.iter()
        .take(MAX_KEYS_PER_LICENSE)
        .map(|item| item.as_str().and_then(|text| URL_SAFE_NO_PAD.decode(text).ok()).ok_or_else(invalid))
        .collect()
}

impl ClearKeySession {
    fn keys(&self) -> StoredKeys {
        self.shared.lock().sessions.get(&self.id).cloned().unwrap_or_default()
    }

    fn kids_message(&self, kind: MessageType, kids: &[Vec<u8>]) -> CdmMessage {
        let encoded: Vec<String> = kids.iter().map(|kid| URL_SAFE_NO_PAD.encode(kid)).collect();
        let payload = serde_json::json!({ "kids": encoded, "type": self.kind.as_str() }).to_string().into_bytes();
        CdmMessage { kind, payload }
    }
}

impl CdmSession for ClearKeySession {
    fn session_type(&self) -> SessionType {
        self.kind
    }

    fn session_id(&self) -> &str {
        &self.id
    }

    fn generate_request(&mut self, init_data_type: &str, init_data: &[u8]) -> Result<Vec<CdmMessage>, CdmError> {
        if self.started {
            return Err(CdmError::InvalidState("generateRequest was already called".into()));
        }
        let kids = match init_data_type {
            "cenc" => kids_from_pssh(init_data),
            "keyids" => kids_from_json(init_data)?,
            "webm" if !init_data.is_empty() && init_data.len() <= 512 => vec![init_data.to_vec()],
            "cenc" | "keyids" | "webm" => Vec::new(),
            other => return Err(CdmError::NotSupported(format!("unsupported init data type {other}"))),
        };
        if kids.is_empty() {
            return Err(CdmError::Type("the init data holds no key ids".into()));
        }
        self.started = true;
        Ok(vec![self.kids_message(MessageType::LicenseRequest, &kids)])
    }

    fn load(&mut self, session_id: &str) -> Result<bool, CdmError> {
        if self.kind != SessionType::PersistentLicense {
            return Err(CdmError::Type("only persistent-license sessions can be loaded".into()));
        }
        if self.started {
            return Err(CdmError::InvalidState("the session is already in use".into()));
        }
        let Some(keys) = store::load(&self.origin, session_id) else { return Ok(false) };
        let mut shared = self.shared.lock();
        if shared.sessions.contains_key(session_id) && session_id != self.id {
            return Err(CdmError::QuotaExceeded("this session is already open".into()));
        }
        shared.sessions.remove(&self.id);
        shared.sessions.insert(session_id.to_owned(), keys);
        self.id = session_id.to_owned();
        self.started = true;
        Ok(true)
    }

    fn update(&mut self, response: &[u8]) -> Result<CdmUpdate, CdmError> {
        if self.closed || !self.started {
            return Err(CdmError::InvalidState("the session is not active".into()));
        }
        let invalid = |message: &str| CdmError::Type(message.to_owned());
        let value: serde_json::Value = serde_json::from_slice(response).map_err(|_| invalid("the license is not valid JSON"))?;
        if self.releasing {
            // Release acknowledgement: forget the stored record.
            if value.get("kids").is_none() {
                return Err(invalid("expected a license release acknowledgement"));
            }
            store::delete(&self.origin, &self.id).map_err(CdmError::Unknown)?;
            self.releasing = false;
            return Ok(CdmUpdate::default());
        }
        if let Some(kind) = value.get("type").and_then(|kind| kind.as_str())
            && kind != self.kind.as_str()
        {
            return Err(invalid("the license type does not match the session"));
        }
        let list = value.get("keys").and_then(|keys| keys.as_array()).ok_or_else(|| invalid("the license has no keys"))?;
        if list.is_empty() || list.len() > MAX_KEYS_PER_LICENSE {
            return Err(invalid("the license has no keys or too many"));
        }
        let mut parsed = Vec::new();
        for item in list {
            if item.get("kty").and_then(|kty| kty.as_str()) != Some("oct") {
                return Err(invalid("a license key is not of type oct"));
            }
            let kid = item.get("kid").and_then(|v| v.as_str()).and_then(|text| URL_SAFE_NO_PAD.decode(text).ok());
            let key = item.get("k").and_then(|v| v.as_str()).and_then(|text| URL_SAFE_NO_PAD.decode(text).ok());
            let (Some(kid), Some(key)) = (kid, key) else { return Err(invalid("a license key is malformed")) };
            let key: [u8; 16] = key.try_into().map_err(|_| invalid("a license key is not 128 bits"))?;
            if kid.is_empty() || kid.len() > 512 {
                return Err(invalid("a license key id has a bad length"));
            }
            parsed.push((kid, key));
        }
        let mut changed = false;
        let snapshot = {
            let mut shared = self.shared.lock();
            let keys = shared.sessions.get_mut(&self.id).ok_or_else(|| CdmError::InvalidState("the session is closed".into()))?;
            for (kid, key) in parsed {
                changed |= keys.insert(kid, key) != Some(key);
            }
            keys.clone()
        };
        if self.kind == SessionType::PersistentLicense {
            store::save(&self.origin, &self.id, &snapshot).map_err(CdmError::QuotaExceeded)?;
        }
        Ok(CdmUpdate { messages: Vec::new(), key_statuses_changed: changed, expiration_ms: None })
    }

    fn close(&mut self) -> Result<(), CdmError> {
        self.closed = true;
        self.shared.lock().sessions.remove(&self.id);
        Ok(())
    }

    fn remove(&mut self) -> Result<CdmUpdate, CdmError> {
        let kids: Vec<Vec<u8>> = self.keys().keys().cloned().collect();
        let had = {
            let mut shared = self.shared.lock();
            shared.sessions.get_mut(&self.id).is_some_and(|keys| {
                let had = !keys.is_empty();
                keys.clear();
                had
            })
        };
        let mut messages = Vec::new();
        if self.kind == SessionType::PersistentLicense {
            self.releasing = true;
            messages.push(self.kids_message(MessageType::LicenseRelease, &kids));
        }
        Ok(CdmUpdate { messages, key_statuses_changed: had, expiration_ms: None })
    }

    fn key_statuses(&self) -> Vec<(Vec<u8>, KeyStatus)> {
        let status = if self.releasing { KeyStatus::Released } else { KeyStatus::Usable };
        self.keys().into_keys().map(|kid| (kid, status)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Scheme, encrypt_sample};

    fn context() -> CdmContext {
        CdmContext { origin: "https://clearkey-test.example".into() }
    }

    fn pssh(kids: &[[u8; 16]]) -> Vec<u8> {
        let size = 32 + 16 * kids.len() + 4;
        let mut data = Vec::new();
        data.extend_from_slice(&(size as u32).to_be_bytes());
        data.extend_from_slice(b"pssh");
        data.extend_from_slice(&[1, 0, 0, 0]);
        data.extend_from_slice(&COMMON_SYSTEM_ID);
        data.extend_from_slice(&(kids.len() as u32).to_be_bytes());
        for kid in kids {
            data.extend_from_slice(kid);
        }
        data.extend_from_slice(&0_u32.to_be_bytes());
        data
    }

    fn license(kid: &[u8], key: &[u8; 16], kind: &str) -> Vec<u8> {
        serde_json::json!({ "keys": [{ "kty": "oct", "kid": URL_SAFE_NO_PAD.encode(kid), "k": URL_SAFE_NO_PAD.encode(key) }], "type": kind })
            .to_string()
            .into_bytes()
    }

    #[test]
    fn request_license_and_decrypt_round_trip() {
        let cdm = ClearKeyFactory.create(&context()).unwrap();
        let (kid, key) = ([7_u8; 16], *b"secret-key-16byt");
        let mut session = cdm.create_session(SessionType::Temporary, "s1".into()).unwrap();
        let messages = session.generate_request("cenc", &pssh(&[kid])).unwrap();
        assert_eq!(messages[0].kind, MessageType::LicenseRequest);
        let request: serde_json::Value = serde_json::from_slice(&messages[0].payload).unwrap();
        assert_eq!(request["kids"][0], URL_SAFE_NO_PAD.encode(kid));
        assert!(!cdm.has_key(&kid));
        let update = session.update(&license(&kid, &key, "temporary")).unwrap();
        assert!(update.key_statuses_changed);
        assert_eq!(session.key_statuses(), vec![(kid.to_vec(), KeyStatus::Usable)]);
        assert!(cdm.has_key(&kid));

        let clear = vec![42_u8; 48];
        let mut data = clear.clone();
        encrypt_sample(Scheme::Cenc, &key, &[1; 8], &[], (0, 0), &mut data);
        cdm.decrypt(&mut DecryptRequest { key_id: &kid, scheme: Scheme::Cenc, iv: &[1; 8], subsamples: &[], pattern: (0, 0), data: &mut data }).unwrap();
        assert_eq!(data, clear);

        session.close().unwrap();
        assert!(!cdm.has_key(&kid));
    }

    #[test]
    fn a_persistent_session_is_stored_loaded_and_released() {
        let (kid, key) = ([8_u8; 16], *b"persistent-key16");
        let id = {
            let cdm = ClearKeyFactory.create(&context()).unwrap();
            let mut session = cdm.create_session(SessionType::PersistentLicense, String::new()).unwrap();
            session.generate_request("cenc", &pssh(&[kid])).unwrap();
            session.update(&license(&kid, &key, "persistent-license")).unwrap();
            let id = session.session_id().to_owned();
            session.close().unwrap();
            id
        };
        let cdm = ClearKeyFactory.create(&context()).unwrap();
        let mut session = cdm.create_session(SessionType::PersistentLicense, String::new()).unwrap();
        assert!(session.load(&id).unwrap());
        assert_eq!(session.session_id(), id);
        assert!(cdm.has_key(&kid));
        let removed = session.remove().unwrap();
        assert_eq!(removed.messages[0].kind, MessageType::LicenseRelease);
        session.update(br#"{"kids":[]}"#).unwrap();
        let mut again = cdm.create_session(SessionType::PersistentLicense, String::new()).unwrap();
        assert!(!again.load(&id).unwrap());
    }

    #[test]
    fn bad_input_is_rejected_with_the_right_error() {
        let cdm = ClearKeyFactory.create(&context()).unwrap();
        let mut session = cdm.create_session(SessionType::Temporary, "s".into()).unwrap();
        assert_eq!(session.generate_request("cenc", b"junk").unwrap_err().name(), "TypeError");
        assert_eq!(session.generate_request("mystery", b"x").unwrap_err().name(), "NotSupportedError");
        session.generate_request("keyids", br#"{"kids":["AAAAAAAAAAAAAAAAAAAAAA"]}"#).unwrap();
        assert_eq!(session.update(b"nope").unwrap_err().name(), "TypeError");
        assert_eq!(session.update(br#"{"keys":[{"kty":"oct","kid":"AAAA","k":"AAAA"}]}"#).unwrap_err().name(), "TypeError");
        let opaque = ClearKeyFactory.create(&CdmContext { origin: "null".into() }).unwrap();
        assert!(opaque.create_session(SessionType::PersistentLicense, "p".into()).is_err());
    }

    #[test]
    fn only_clear_key_is_registered_by_default() {
        assert!(crate::cdm::factory(KEY_SYSTEM).is_some());
        assert!(crate::cdm::factory("com.widevine.alpha").is_none());
    }
}
