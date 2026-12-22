//! The single native function behind the EME script: `native(op, ...args)`.
//! Errors are thrown as `Name|message`. State (CDMs, sessions, segment
//! decryptors) lives in per-thread tables keyed by small integers the script keeps.

use aries_eme::{CdmSession, ContentDecryptionModule, Decryptor, SessionType};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

#[derive(Default)]
struct Table {
    next: u32,
    cdms: HashMap<u32, Arc<dyn ContentDecryptionModule>>,
    sessions: HashMap<u32, (u32, Box<dyn CdmSession>)>,
    /// Shared with the decrypt thread (`processAsync`).
    decryptors: HashMap<u32, Arc<std::sync::Mutex<Decryptor>>>,
}

thread_local! {
    static TABLE: RefCell<Table> = RefCell::new(Table::default());
}

/// Segment decryption off the page thread. `processAsync` queues a job on
/// the `aries-eme-decrypt` thread and returns its id; `takeResult` returns
/// the packed result once it is ready (undefined before). The page thread
/// neither copies the segment (the job holds the ArrayBuffer's backing
/// store) nor runs AES.
mod jobs {
    use super::{ContentDecryptionModule, Decryptor};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, mpsc};

    pub(super) struct Job {
        pub(super) id: u32,
        pub(super) decryptor: Arc<Mutex<Decryptor>>,
        pub(super) cdm: Arc<dyn ContentDecryptionModule>,
        pub(super) bytes: bytes::Bytes,
    }

    static NEXT: AtomicU32 = AtomicU32::new(1);
    static DONE: OnceLock<Mutex<HashMap<u32, Vec<u8>>>> = OnceLock::new();
    static QUEUE: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();

    fn done() -> &'static Mutex<HashMap<u32, Vec<u8>>> {
        DONE.get_or_init(Mutex::default)
    }

    pub(super) fn next_id() -> u32 {
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    /// Queues a job; `false` when the decrypt thread could not start.
    pub(super) fn submit(job: Job) -> bool {
        let queue = QUEUE.get_or_init(|| {
            let (sender, receiver) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("aries-eme-decrypt".into())
                .spawn(move || {
                    for job in receiver {
                        let packed = {
                            let mut decryptor = job.decryptor.lock().unwrap_or_else(|p| p.into_inner());
                            // The copy into a writable buffer happens here, not on the page.
                            let processed = decryptor.process(job.bytes.to_vec(), job.cdm.as_ref());
                            super::pack(&processed)
                        };
                        done().lock().unwrap_or_else(|p| p.into_inner()).insert(job.id, packed);
                    }
                })
                .ok()
                .map(|_| sender)
        });
        match queue {
            Some(sender) => sender.send(job).is_ok(),
            None => false,
        }
    }

    pub(super) fn take(id: u32) -> Option<Vec<u8>> {
        done().lock().unwrap_or_else(|p| p.into_inner()).remove(&id)
    }
}

/// Packs a decrypt result for the script: u32 missing count, blobs; u32 keyId
/// count, blobs; u32 initData count, (blob type, blob data)*; u32 decrypted;
/// rest = data. A blob is u32 length + bytes.
fn pack(processed: &aries_eme::Processed) -> Vec<u8> {
    let mut out = Vec::with_capacity(processed.data.len() + 64);
    let blob = |out: &mut Vec<u8>, bytes: &[u8]| {
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
    };
    for list in [&processed.missing, &processed.key_ids] {
        out.extend_from_slice(&(list.len() as u32).to_le_bytes());
        for kid in list {
            blob(&mut out, kid);
        }
    }
    out.extend_from_slice(&(processed.init_data.len() as u32).to_le_bytes());
    for (kind, data) in &processed.init_data {
        blob(&mut out, kind.as_bytes());
        blob(&mut out, data);
    }
    out.extend_from_slice(&(processed.decrypted_samples as u32).to_le_bytes());
    out.extend_from_slice(&processed.data);
    out
}

enum Reply {
    Undefined,
    Bool(bool),
    Number(f64),
    Text(String),
    Bytes(Vec<u8>),
}

fn fail(error: &aries_eme::CdmError) -> String {
    format!("{}|{error}", error.name())
}

fn message_json(messages: &[aries_eme::CdmMessage]) -> serde_json::Value {
    serde_json::Value::Array(
        messages
            .iter()
            .map(|m| serde_json::json!({ "type": m.kind.as_str(), "payload": STANDARD.encode(&m.payload) }))
            .collect(),
    )
}

fn status_json(session: &dyn CdmSession) -> serde_json::Value {
    serde_json::Value::Array(
        session
            .key_statuses()
            .iter()
            .map(|(kid, status)| serde_json::json!({ "kid": STANDARD.encode(kid), "status": status.as_str() }))
            .collect(),
    )
}

fn update_json(update: &aries_eme::CdmUpdate, session: &dyn CdmSession) -> String {
    serde_json::json!({
        "messages": message_json(&update.messages),
        "changed": update.key_statuses_changed,
        "expiration": update.expiration_ms,
        "statuses": status_json(session),
    })
    .to_string()
}

fn run<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> Result<Reply, String> {
    let text = |scope: &mut v8::PinScope<'s, '_>, index: i32| args.get(index).to_rust_string_lossy(scope);
    let uint = |scope: &mut v8::PinScope<'s, '_>, index: i32| {
        let n = args.get(index).number_value(scope).unwrap_or(0.0);
        if n.is_finite() && n >= 0.0 { n.min(f64::from(u32::MAX)) as u32 } else { 0 }
    };
    let op = text(scope, 0);
    match op.as_str() {
        // (op, keySystem) -> capabilities JSON, or false when unknown
        "capabilities" => {
            let name = text(scope, 1);
            Ok(match aries_eme::factory(&name) {
                None => Reply::Bool(false),
                Some(factory) => {
                    let c = factory.capabilities();
                    Reply::Text(
                        serde_json::json!({
                            "initDataTypes": c.init_data_types, "sessionTypes": c.session_types,
                            "videoMimeTypes": c.video_mime_types, "audioMimeTypes": c.audio_mime_types,
                            "robustness": c.robustness, "persistentState": c.persistent_state,
                            "distinctiveIdentifier": c.distinctive_identifier,
                        })
                        .to_string(),
                    )
                }
            })
        }
        "createCdm" => {
            let name = text(scope, 1);
            let factory = aries_eme::factory(&name).ok_or_else(|| "NotSupportedError|unknown key system".to_owned())?;
            let origin = document_origin(scope);
            let cdm = factory.create(&aries_eme::CdmContext { origin }).map_err(|e| fail(&e))?;
            Ok(Reply::Number(TABLE.with(|t| {
                let mut t = t.borrow_mut();
                t.next += 1;
                let id = t.next;
                t.cdms.insert(id, cdm);
                f64::from(id)
            })))
        }
        "dropCdm" => {
            let id = uint(scope, 1);
            TABLE.with(|t| {
                let mut t = t.borrow_mut();
                t.cdms.remove(&id);
                t.sessions.retain(|_, (cdm, _)| *cdm != id);
            });
            Ok(Reply::Undefined)
        }
        // (op, cdm, bytes) -> bool
        "serverCertificate" => {
            let id = uint(scope, 1);
            let bytes = aries_v8_util::buffer_source_bytes_from_value(scope, args.get(2)).ok_or("TypeError|expected a buffer")?;
            let cdm = TABLE.with(|t| t.borrow().cdms.get(&id).cloned()).ok_or("InvalidStateError|the MediaKeys object is closed")?;
            cdm.set_server_certificate(&bytes).map(Reply::Bool).map_err(|e| fail(&e))
        }
        // (op, cdm, sessionType) -> session id
        "createSession" => {
            let id = uint(scope, 1);
            let kind = SessionType::parse(&text(scope, 2)).ok_or("TypeError|invalid session type")?;
            let cdm = TABLE.with(|t| t.borrow().cdms.get(&id).cloned()).ok_or("InvalidStateError|the MediaKeys object is closed")?;
            let session_number = TABLE.with(|t| {
                let mut t = t.borrow_mut();
                t.next += 1;
                t.next
            });
            let session = cdm.create_session(kind, format!("aries-{session_number}")).map_err(|e| fail(&e))?;
            TABLE.with(|t| t.borrow_mut().sessions.insert(session_number, (id, session)));
            Ok(Reply::Number(f64::from(session_number)))
        }
        // (op, session, initDataType, bytes) -> messages JSON
        "generate" => {
            let id = uint(scope, 1);
            let kind = text(scope, 2);
            let bytes = aries_v8_util::buffer_source_bytes_from_value(scope, args.get(3)).ok_or("TypeError|expected a buffer")?;
            with_session(id, |s| s.generate_request(&kind, &bytes).map(|m| Reply::Text(message_json(&m).to_string())))
        }
        "update" => {
            let id = uint(scope, 1);
            let bytes = aries_v8_util::buffer_source_bytes_from_value(scope, args.get(2)).ok_or("TypeError|expected a buffer")?;
            with_session(id, |s| s.update(&bytes).map(|u| Reply::Text(update_json(&u, s))))
        }
        "remove" => {
            let id = uint(scope, 1);
            with_session(id, |s| s.remove().map(|u| Reply::Text(update_json(&u, s))))
        }
        "sessionId" => {
            let id = uint(scope, 1);
            with_session(id, |s| Ok(Reply::Text(s.session_id().to_owned())))
        }
        // (op, session, sessionId) -> bool
        "load" => {
            let id = uint(scope, 1);
            let session_id = text(scope, 2);
            with_session(id, |s| s.load(&session_id).map(Reply::Bool))
        }
        "close" => {
            let id = uint(scope, 1);
            let removed = TABLE.with(|t| t.borrow_mut().sessions.remove(&id));
            if let Some((_, mut session)) = removed {
                session.close().map_err(|e| fail(&e))?;
            }
            Ok(Reply::Undefined)
        }
        "statuses" => {
            let id = uint(scope, 1);
            with_session(id, |s| Ok(Reply::Text(status_json(s).to_string())))
        }
        "decryptor" => Ok(Reply::Number(TABLE.with(|t| {
            let mut t = t.borrow_mut();
            t.next += 1;
            let id = t.next;
            t.decryptors.insert(id, Arc::new(std::sync::Mutex::new(Decryptor::new())));
            f64::from(id)
        }))),
        "dropDecryptor" => {
            let id = uint(scope, 1);
            TABLE.with(|t| t.borrow_mut().decryptors.remove(&id));
            Ok(Reply::Undefined)
        }
        // (op, decryptor, cdm, bytes) -> u32 missing count, blobs; u32 keyId count, blobs;
        // u32 initData count, (blob type, blob data)*; u32 decrypted; rest = data.
        // A blob is u32 length + bytes.
        "process" => {
            let (decryptor, cdm_id) = (uint(scope, 1), uint(scope, 2));
            let bytes = aries_v8_util::buffer_source_bytes_from_value(scope, args.get(3)).ok_or("TypeError|expected a buffer")?;
            let cdm = TABLE.with(|t| t.borrow().cdms.get(&cdm_id).cloned()).ok_or("InvalidStateError|the MediaKeys object is closed")?;
            let decryptor = TABLE.with(|t| t.borrow().decryptors.get(&decryptor).cloned());
            let decryptor = decryptor.ok_or("InvalidStateError|unknown decryptor")?;
            let processed = decryptor
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .process(bytes, cdm.as_ref());
            Ok(Reply::Bytes(pack(&processed)))
        }
        // (op, decryptor, cdm, bytes) -> job id. The same result as `process`,
        // computed on the decrypt thread; read it with `takeResult`.
        "processAsync" => {
            let (decryptor, cdm_id) = (uint(scope, 1), uint(scope, 2));
            let bytes = crate::context_bootstrap::shared_buffer::bytes_of_value(scope, args.get(3))
                .ok_or("TypeError|expected a non-shared buffer")?;
            let cdm = TABLE.with(|t| t.borrow().cdms.get(&cdm_id).cloned()).ok_or("InvalidStateError|the MediaKeys object is closed")?;
            let decryptor = TABLE.with(|t| t.borrow().decryptors.get(&decryptor).cloned());
            let decryptor = decryptor.ok_or("InvalidStateError|unknown decryptor")?;
            let id = jobs::next_id();
            if !jobs::submit(jobs::Job { id, decryptor, cdm, bytes }) {
                return Err("InvalidStateError|the decrypt thread is unavailable".to_owned());
            }
            Ok(Reply::Number(f64::from(id)))
        }
        // (op, job) -> packed result, or undefined while it runs.
        "takeResult" => match jobs::take(uint(scope, 1)) {
            Some(packed) => Ok(Reply::Bytes(packed)),
            None => Ok(Reply::Undefined),
        },
        other => Err(format!("TypeError|unknown EME operation {other}")),
    }
}

/// Serialized origin of the calling window, or `"null"`.
fn document_origin(scope: &mut v8::PinScope<'_, '_>) -> String {
    let Some(host_ptr) = crate::util::context_host_ptr_from_global_bridge(scope) else {
        return "null".to_owned();
    };
    let host = unsafe { &*host_ptr };
    host.current_runtime_window_execution_context_binding(scope)
        .and_then(|binding| host.window_document_origin(binding.dispatch_scope()))
        .unwrap_or_else(|| "null".to_owned())
}

fn with_session(
    id: u32,
    work: impl FnOnce(&mut dyn CdmSession) -> Result<Reply, aries_eme::CdmError>,
) -> Result<Reply, String> {
    TABLE.with(|t| {
        let mut t = t.borrow_mut();
        let (_, session) = t.sessions.get_mut(&id).ok_or("InvalidStateError|the session is closed")?;
        work(session.as_mut()).map_err(|e| fail(&e))
    })
}

pub(super) fn call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    match run(&mut *scope, &args) {
        Ok(Reply::Undefined) => rv.set_undefined(),
        Ok(Reply::Bool(value)) => rv.set_bool(value),
        Ok(Reply::Number(value)) => rv.set_double(value),
        Ok(Reply::Text(text)) => {
            if let Some(value) = crate::util::v8_string(scope, &text) {
                rv.set(value.into());
            }
        }
        Ok(Reply::Bytes(bytes)) => {
            if let Some(buffer) = aries_v8_util::array_buffer_from_bytes(scope, bytes) {
                rv.set(buffer.into());
            }
        }
        Err(message) => aries_v8_util::throw_error(scope, &message),
    }
}
