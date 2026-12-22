//! Web Serial over `serialport`.
//!
//! An opened port has a reader thread that moves received bytes into a
//! bounded queue (the page's `readable` stream drains it with
//! `serial.drain`). When the queue is full the thread stops reading until the
//! page catches up, which is the backpressure Web Serial specifies.
//! Writes go straight to the port. Linux needs the user in the `dialout`
//! group (or equivalent) to open `/dev/tty*`.

use crate::error::{DeviceError, Result};
use crate::permission::{self, DeviceCandidate, DeviceKind};
use crate::util::{arg_bool, arg_bytes, arg_str, arg_u64, b64, hex4, lock};
use serde_json::{Value, json};
use serialport::{DataBits, FlowControl, Parity, SerialPort, SerialPortType, StopBits};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Open {
    port: Mutex<Box<dyn SerialPort>>,
    queue: Arc<Mutex<VecDeque<u8>>>,
    stop: Arc<AtomicBool>,
    /// Set by the reader thread when the device goes away.
    failed: Arc<AtomicBool>,
}

static OPEN: Mutex<Option<HashMap<String, Arc<Open>>>> = Mutex::new(None);

struct Entry {
    key: String,
    name: String,
    usb: Option<(u16, u16, Option<String>)>,
}

fn list() -> Result<Vec<Entry>> {
    let ports = serialport::available_ports().map_err(|e| DeviceError::network(e.to_string()))?;
    Ok(ports
        .into_iter()
        .map(|info| {
            let usb = match info.port_type {
                SerialPortType::UsbPort(u) => Some((u.vid, u.pid, u.product)),
                _ => None,
            };
            Entry { key: format!("serial:{}", info.port_name), name: info.port_name, usb }
        })
        .collect())
}

fn describe(entry: &Entry) -> Value {
    let mut info = json!({ "key": entry.key, "path": entry.name });
    if let Some((vid, pid, _)) = &entry.usb {
        info["usbVendorId"] = json!(vid);
        info["usbProductId"] = json!(pid);
    }
    info
}

fn granted(origin: &str, key: &str) -> Result<()> {
    if permission::is_granted(origin, DeviceKind::Serial, key) {
        Ok(())
    } else {
        Err(DeviceError::not_allowed("this site has no access to that serial port"))
    }
}

fn open_port(key: &str) -> Result<Arc<Open>> {
    lock(&OPEN)
        .as_ref()
        .and_then(|m| m.get(key).cloned())
        .ok_or_else(|| DeviceError::invalid_state("the serial port is not open"))
}

pub(crate) fn call(origin: &str, op: &str, args: &Value) -> Option<Result<Value>> {
    Some(match op {
        "getPorts" => list().map(|entries| {
            json!(entries
                .iter()
                .filter(|e| permission::is_granted(origin, DeviceKind::Serial, &e.key))
                .map(describe)
                .collect::<Vec<_>>())
        }),
        "requestPort" => request_port(origin, args),
        "open" => open(origin, args),
        "close" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            if let Some(open) = lock(&OPEN).as_mut().and_then(|m| m.remove(key)) {
                open.stop.store(true, Ordering::Relaxed);
            }
            Ok(json!({}))
        })(),
        "forget" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            if let Some(open) = lock(&OPEN).as_mut().and_then(|m| m.remove(key)) {
                open.stop.store(true, Ordering::Relaxed);
            }
            permission::revoke(origin, DeviceKind::Serial, Some(key));
            Ok(json!({}))
        })(),
        "write" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            let open = open_port(key)?;
            let data = arg_bytes(args, "data")?;
            let mut port = lock(&open.port);
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut sent = 0;
            while sent < data.len() {
                match port.write(&data[sent..]) {
                    Ok(n) => sent += n,
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {
                        if Instant::now() > deadline {
                            return Err(DeviceError::network("writing to the serial port timed out"));
                        }
                    }
                    Err(e) => return Err(DeviceError::network(e.to_string())),
                }
            }
            port.flush().map_err(|e| DeviceError::network(e.to_string()))?;
            Ok(json!({ "bytesWritten": sent }))
        })(),
        // Non-blocking: bytes received since the last drain.
        "drain" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            let Ok(open) = open_port(key) else { return Ok(json!({ "data": "", "closed": true })) };
            let max = arg_u64(args, "max").unwrap_or(65536) as usize;
            let mut queue = lock(&open.queue);
            let take = queue.len().min(max);
            let bytes: Vec<u8> = queue.drain(..take).collect();
            let closed = queue.is_empty() && open.failed.load(Ordering::Relaxed);
            Ok(json!({ "data": b64(&bytes), "closed": closed }))
        })(),
        "setSignals" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            let open = open_port(key)?;
            let mut port = lock(&open.port);
            let map = |e: serialport::Error| DeviceError::network(e.to_string());
            if let Some(level) = arg_bool(args, "dataTerminalReady") {
                port.write_data_terminal_ready(level).map_err(map)?;
            }
            if let Some(level) = arg_bool(args, "requestToSend") {
                port.write_request_to_send(level).map_err(map)?;
            }
            if let Some(level) = arg_bool(args, "break") {
                (if level { port.set_break() } else { port.clear_break() }).map_err(map)?;
            }
            Ok(json!({}))
        })(),
        "getSignals" => (|| -> Result<Value> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            let open = open_port(key)?;
            let mut port = lock(&open.port);
            let map = |e: serialport::Error| DeviceError::network(e.to_string());
            Ok(json!({
                "clearToSend": port.read_clear_to_send().map_err(map)?,
                "dataCarrierDetect": port.read_carrier_detect().map_err(map)?,
                "dataSetReady": port.read_data_set_ready().map_err(map)?,
                "ringIndicator": port.read_ring_indicator().map_err(map)?,
            }))
        })(),
        _ => return None,
    })
}

fn request_port(origin: &str, args: &Value) -> Result<Value> {
    let filters: Vec<Value> = args.get("filters").and_then(Value::as_array).cloned().unwrap_or_default();
    let all = list()?;
    let matching: Vec<&Entry> = all
        .iter()
        .filter(|e| {
            filters.is_empty()
                || filters.iter().any(|f| {
                    let vid = f.get("usbVendorId").and_then(Value::as_u64);
                    let pid = f.get("usbProductId").and_then(Value::as_u64);
                    match &e.usb {
                        Some((v, p, _)) => vid.is_none_or(|x| x == *v as u64) && pid.is_none_or(|x| x == *p as u64),
                        None => vid.is_none() && pid.is_none(),
                    }
                })
        })
        .collect();
    let candidates: Vec<DeviceCandidate> = matching
        .iter()
        .map(|e| DeviceCandidate {
            key: e.key.clone(),
            name: e.usb.as_ref().and_then(|(_, _, product)| product.clone()).unwrap_or_else(|| e.name.clone()),
            detail: match &e.usb {
                Some((v, p, _)) => format!("{} (USB {}:{})", e.name, hex4(*v), hex4(*p)),
                None => e.name.clone(),
            },
            vendor_id: e.usb.as_ref().map(|u| u.0),
            product_id: e.usb.as_ref().map(|u| u.1),
        })
        .collect();
    if candidates.is_empty() {
        return Err(DeviceError::not_found("no serial port matches the filters"));
    }
    let keys = permission::request(origin, DeviceKind::Serial, args.clone(), candidates)?;
    matching
        .iter()
        .find(|e| keys.contains(&e.key))
        .map(|e| describe(e))
        .ok_or_else(|| DeviceError::not_found("no port was selected"))
}

fn open(origin: &str, args: &Value) -> Result<Value> {
    let key = arg_str(args, "key")?.to_owned();
    granted(origin, &key)?;
    if lock(&OPEN).as_ref().is_some_and(|m| m.contains_key(&key)) {
        return Err(DeviceError::invalid_state("the serial port is already open"));
    }
    let path = key.strip_prefix("serial:").unwrap_or(&key).to_owned();
    let baud = arg_u64(args, "baudRate").ok_or_else(|| DeviceError::type_error("baudRate is required"))? as u32;
    let data_bits = match arg_u64(args, "dataBits").unwrap_or(8) {
        7 => DataBits::Seven,
        8 => DataBits::Eight,
        _ => return Err(DeviceError::type_error("dataBits must be 7 or 8")),
    };
    let stop_bits = match arg_u64(args, "stopBits").unwrap_or(1) {
        1 => StopBits::One,
        2 => StopBits::Two,
        _ => return Err(DeviceError::type_error("stopBits must be 1 or 2")),
    };
    let parity = match args.get("parity").and_then(Value::as_str).unwrap_or("none") {
        "none" => Parity::None,
        "even" => Parity::Even,
        "odd" => Parity::Odd,
        _ => return Err(DeviceError::type_error("bad parity")),
    };
    let flow = match args.get("flowControl").and_then(Value::as_str).unwrap_or("none") {
        "hardware" => FlowControl::Hardware,
        _ => FlowControl::None,
    };
    let capacity = arg_u64(args, "bufferSize").unwrap_or(255).clamp(1, 16 * 1024 * 1024) as usize;
    let port = serialport::new(path, baud)
        .data_bits(data_bits)
        .stop_bits(stop_bits)
        .parity(parity)
        .flow_control(flow)
        .timeout(Duration::from_millis(20))
        .open()
        .map_err(|e| match e.kind() {
            serialport::ErrorKind::NoDevice => DeviceError::not_found(e.to_string()),
            serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied) => DeviceError::not_allowed(
                "the system denied access to the serial port (add your user to the dialout group)",
            ),
            _ => DeviceError::network(e.to_string()),
        })?;
    let mut reader = port.try_clone().map_err(|e| DeviceError::network(e.to_string()))?;
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicBool::new(false));
    {
        let (queue, stop, failed) = (queue.clone(), stop.clone(), failed.clone());
        std::thread::Builder::new()
            .name("aries-serial".into())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                while !stop.load(Ordering::Relaxed) {
                    if lock(&queue).len() >= capacity {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    match reader.read(&mut buf) {
                        Ok(0) => {}
                        Ok(n) => lock(&queue).extend(&buf[..n]),
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {}
                        Err(_) => {
                            failed.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                }
            })
            .map_err(|e| DeviceError::network(e.to_string()))?;
    }
    let open = Arc::new(Open { port: Mutex::new(port), queue, stop, failed });
    lock(&OPEN).get_or_insert_with(HashMap::new).insert(key, open);
    Ok(json!({}))
}
