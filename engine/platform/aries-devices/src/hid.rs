//! WebHID over `hidapi`.
//!
//! Each open device lives on its own worker thread. The thread opens the
//! device itself (so no HID handle ever crosses threads), reads input reports
//! in a loop and runs write and feature-report commands between reads.
//! Input reports wait in a queue that the page drains with `hid.drain`.
//!
//! Limits: a device is described by its top level usage page and usage only.
//! The report descriptor is parsed just far enough to know whether reports
//! carry a report id; `inputReports`, `outputReports` and `featureReports`
//! come back empty.

use crate::error::{DeviceError, Result};
use crate::permission::{self, DeviceCandidate, DeviceKind};
use crate::util::{arg_bytes, arg_str, arg_u64, b64, hex4, lock};
use hidapi::{HidApi, HidDevice};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const QUEUE_LIMIT: usize = 512;

enum Cmd {
    Write(Vec<u8>, Sender<std::result::Result<usize, String>>),
    SendFeature(Vec<u8>, Sender<std::result::Result<(), String>>),
    GetFeature(u8, Sender<std::result::Result<Vec<u8>, String>>),
    Close,
}

type Reports = Arc<Mutex<VecDeque<(u8, Vec<u8>)>>>;

struct Open {
    tx: Sender<Cmd>,
    reports: Reports,
}

static OPEN: Mutex<Option<HashMap<String, Open>>> = Mutex::new(None);

struct Entry {
    key: String,
    path: std::ffi::CString,
    vendor_id: u16,
    product_id: u16,
    product: String,
    usage_page: u16,
    usage: u16,
}

fn hid_error(error: hidapi::HidError) -> DeviceError {
    DeviceError::network(error.to_string())
}

/// FIDO authenticators and keyboards or mice stay off limits.
fn protected_usage(page: u16, usage: u16) -> bool {
    page == 0xF1D0 || (page == 0x0001 && matches!(usage, 0x0002 | 0x0006 | 0x0007))
}

fn list() -> Result<Vec<Entry>> {
    let api = HidApi::new().map_err(hid_error)?;
    let mut entries = Vec::new();
    for info in api.device_list() {
        if protected_usage(info.usage_page(), info.usage()) {
            continue;
        }
        let tail = info
            .serial_number()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| info.path().to_string_lossy().into_owned());
        let key = format!(
            "hid:{}:{}:{}:{}:{}:{}",
            hex4(info.vendor_id()),
            hex4(info.product_id()),
            tail,
            info.interface_number(),
            info.usage_page(),
            info.usage()
        );
        entries.push(Entry {
            key,
            path: info.path().to_owned(),
            vendor_id: info.vendor_id(),
            product_id: info.product_id(),
            product: info.product_string().unwrap_or("HID device").to_owned(),
            usage_page: info.usage_page(),
            usage: info.usage(),
        });
    }
    Ok(entries)
}

fn describe(entry: &Entry, open: bool) -> Value {
    json!({
        "key": entry.key,
        "opened": open,
        "vendorId": entry.vendor_id,
        "productId": entry.product_id,
        "productName": entry.product,
        "collections": [{
            "usagePage": entry.usage_page,
            "usage": entry.usage,
            "type": 1,
            "children": [],
            "inputReports": [], "outputReports": [], "featureReports": [],
        }],
    })
}

fn is_open(key: &str) -> bool {
    lock(&OPEN).as_ref().is_some_and(|m| m.contains_key(key))
}

fn matches(filter: &Value, entry: &Entry) -> bool {
    let eq = |key: &str, value: u16| filter.get(key).and_then(Value::as_u64).is_none_or(|v| v == value as u64);
    eq("vendorId", entry.vendor_id)
        && eq("productId", entry.product_id)
        && eq("usagePage", entry.usage_page)
        && eq("usage", entry.usage)
}

/// True when the report descriptor declares Report ID items (tag 0x85).
fn uses_report_ids(descriptor: &[u8]) -> bool {
    let mut i = 0;
    while i < descriptor.len() {
        let prefix = descriptor[i];
        if prefix == 0xFE {
            // Long item: the next byte is the data length.
            i += 3 + descriptor.get(i + 1).copied().unwrap_or(0) as usize;
            continue;
        }
        if prefix & 0xFC == 0x84 {
            return true;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            n => n as usize,
        };
        i += 1 + size;
    }
    false
}

fn worker(
    path: std::ffi::CString,
    rx: mpsc::Receiver<Cmd>,
    reports: Reports,
    ready: Sender<std::result::Result<(), String>>,
) {
    let opened = HidApi::new()
        .map_err(|e| e.to_string())
        .and_then(|api| api.open_path(&path).map_err(|e| e.to_string()));
    let device: HidDevice = match opened {
        Ok(device) => device,
        Err(message) => {
            let _ = ready.send(Err(message));
            return;
        }
    };
    let mut descriptor = [0u8; 4096];
    let numbered = device
        .get_report_descriptor(&mut descriptor)
        .map(|n| uses_report_ids(&descriptor[..n]))
        .unwrap_or(false);
    let _ = ready.send(Ok(()));
    let mut buf = vec![0u8; 8192];
    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::Close => return,
                Cmd::Write(data, reply) => {
                    let _ = reply.send(device.write(&data).map_err(|e| e.to_string()));
                }
                Cmd::SendFeature(data, reply) => {
                    let _ = reply.send(device.send_feature_report(&data).map_err(|e| e.to_string()));
                }
                Cmd::GetFeature(id, reply) => {
                    let mut out = vec![0u8; 4096];
                    out[0] = id;
                    let result = device.get_feature_report(&mut out).map_err(|e| e.to_string()).map(|n| {
                        out.truncate(n);
                        if id != 0 && !out.is_empty() { out.remove(0); }
                        out
                    });
                    let _ = reply.send(result);
                }
            }
        }
        match device.read_timeout(&mut buf, 20) {
            Ok(0) => {}
            Ok(n) => {
                let (id, data) = if numbered { (buf[0], buf[1..n].to_vec()) } else { (0, buf[..n].to_vec()) };
                let mut queue = lock(&reports);
                if queue.len() >= QUEUE_LIMIT {
                    queue.pop_front();
                }
                queue.push_back((id, data));
            }
            Err(_) => return, // device unplugged
        }
    }
}

fn granted(origin: &str, key: &str) -> Result<()> {
    if permission::is_granted(origin, DeviceKind::Hid, key) {
        Ok(())
    } else {
        Err(DeviceError::not_allowed("this site has no access to that HID device"))
    }
}

fn send_cmd<T>(
    origin: &str,
    args: &Value,
    make: impl FnOnce(Sender<std::result::Result<T, String>>) -> Cmd,
) -> Result<T> {
    let key = arg_str(args, "key")?;
    granted(origin, key)?;
    let tx = lock(&OPEN)
        .as_ref()
        .and_then(|m| m.get(key).map(|o| o.tx.clone()))
        .ok_or_else(|| DeviceError::invalid_state("the HID device is not open"))?;
    let (reply_tx, reply_rx) = mpsc::channel();
    tx.send(make(reply_tx))
        .map_err(|_| DeviceError::network("the HID device was disconnected"))?;
    reply_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| DeviceError::network("the HID device did not answer"))?
        .map_err(DeviceError::network)
}

fn with_report_id(args: &Value) -> Result<Vec<u8>> {
    let id = arg_u64(args, "reportId").unwrap_or(0) as u8;
    let mut out = vec![id];
    out.extend(arg_bytes(args, "data").unwrap_or_default());
    Ok(out)
}

pub(crate) fn call(origin: &str, op: &str, args: &Value) -> Option<Result<Value>> {
    Some(match op {
        "getDevices" => list().map(|entries| {
            json!(entries
                .iter()
                .filter(|e| permission::is_granted(origin, DeviceKind::Hid, &e.key))
                .map(|e| describe(e, is_open(&e.key)))
                .collect::<Vec<_>>())
        }),
        "requestDevice" => request_device(origin, args),
        "open" => open(origin, args),
        "close" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            if let Some(open) = lock(&OPEN).as_mut().and_then(|m| m.remove(key)) {
                let _ = open.tx.send(Cmd::Close);
            }
            Ok(json!({}))
        })(),
        "forget" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            if let Some(open) = lock(&OPEN).as_mut().and_then(|m| m.remove(key)) {
                let _ = open.tx.send(Cmd::Close);
            }
            permission::revoke(origin, DeviceKind::Hid, Some(key));
            Ok(json!({}))
        })(),
        "sendReport" => with_report_id(args).and_then(|data| {
            send_cmd(origin, args, |reply| Cmd::Write(data, reply)).map(|_| json!({}))
        }),
        "sendFeatureReport" => with_report_id(args).and_then(|data| {
            send_cmd(origin, args, |reply| Cmd::SendFeature(data, reply)).map(|_| json!({}))
        }),
        "receiveFeatureReport" => {
            let id = arg_u64(args, "reportId").unwrap_or(0) as u8;
            send_cmd(origin, args, |reply| Cmd::GetFeature(id, reply))
                .map(|data| json!({ "data": b64(&data) }))
        }
        // Non-blocking: input reports that arrived since the last drain.
        "drain" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            let reports = lock(&OPEN).as_ref().and_then(|m| m.get(key).map(|o| o.reports.clone()));
            let Some(reports) = reports else { return Ok(json!({ "reports": [], "closed": true })) };
            let drained: Vec<(u8, Vec<u8>)> = lock(&reports).drain(..).collect();
            Ok(json!({ "reports": drained.iter().map(|(id, data)| json!({ "reportId": id, "data": b64(data) })).collect::<Vec<_>>() }))
        })(),
        _ => return None,
    })
}

fn request_device(origin: &str, args: &Value) -> Result<Value> {
    let filters: Vec<Value> = args.get("filters").and_then(Value::as_array).cloned().unwrap_or_default();
    let all = list()?;
    let matching: Vec<&Entry> = all
        .iter()
        .filter(|e| filters.is_empty() || filters.iter().any(|f| matches(f, e)))
        .collect();
    let candidates: Vec<DeviceCandidate> = matching
        .iter()
        .map(|e| DeviceCandidate {
            key: e.key.clone(),
            name: e.product.clone(),
            detail: format!("HID {}:{} usage {:04x}:{:04x}", hex4(e.vendor_id), hex4(e.product_id), e.usage_page, e.usage),
            vendor_id: Some(e.vendor_id),
            product_id: Some(e.product_id),
        })
        .collect();
    if candidates.is_empty() {
        return Err(DeviceError::not_found("no HID device matches the filters"));
    }
    let keys = permission::request(origin, DeviceKind::Hid, args.clone(), candidates)?;
    // WebHID may grant several collections of one physical device.
    Ok(json!(matching
        .iter()
        .filter(|e| keys.contains(&e.key))
        .map(|e| describe(e, is_open(&e.key)))
        .collect::<Vec<_>>()))
}

fn open(origin: &str, args: &Value) -> Result<Value> {
    let key = arg_str(args, "key")?.to_owned();
    granted(origin, &key)?;
    if is_open(&key) {
        return Ok(json!({}));
    }
    let entry = list()?
        .into_iter()
        .find(|e| e.key == key)
        .ok_or_else(|| DeviceError::not_found("the HID device is not connected"))?;
    let (tx, rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let reports: Reports = Arc::new(Mutex::new(VecDeque::new()));
    let thread_reports = reports.clone();
    std::thread::Builder::new()
        .name("aries-hid".into())
        .spawn(move || worker(entry.path, rx, thread_reports, ready_tx))
        .map_err(|e| DeviceError::network(e.to_string()))?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => {}
        Ok(Err(message)) => {
            return Err(if message.contains("ermission") {
                DeviceError::not_allowed("the system denied access to the HID device (a udev rule is needed)")
            } else {
                DeviceError::network(message)
            });
        }
        Err(_) => return Err(DeviceError::network("opening the HID device timed out")),
    }
    lock(&OPEN).get_or_insert_with(HashMap::new).insert(key, Open { tx, reports });
    Ok(json!({}))
}
