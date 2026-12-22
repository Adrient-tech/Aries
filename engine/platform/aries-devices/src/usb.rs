//! WebUSB over libusb (`rusb`). libusb starts on the first call.
//!
//! Linux needs read and write access to `/dev/bus/usb/*`, normally through a
//! udev rule for the device. Without it `open` fails with NotAllowedError.

use crate::error::{DeviceError, Result};
use crate::permission::{self, DeviceCandidate, DeviceKind};
use crate::util::{arg_bytes, arg_str, arg_u64, b64, hex4, lock};
use rusb::{Context, Device, DeviceHandle, Direction, TransferType, UsbContext};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);

static CTX: OnceLock<std::result::Result<Context, String>> = OnceLock::new();
static OPEN: Mutex<Option<HashMap<String, Arc<DeviceHandle<Context>>>>> = Mutex::new(None);
static CLAIMED: Mutex<Option<HashMap<String, HashSet<u8>>>> = Mutex::new(None);
// (bus, address, vid, pid) -> manufacturer, product, serial
type Strings = (Option<String>, Option<String>, Option<String>);
static STRINGS: Mutex<Option<HashMap<(u8, u8, u16, u16), Strings>>> = Mutex::new(None);

fn ctx() -> Result<&'static Context> {
    CTX.get_or_init(|| Context::new().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| DeviceError::not_supported(format!("libusb is unavailable: {e}")))
}

fn map_err(error: rusb::Error) -> DeviceError {
    match error {
        rusb::Error::Access => DeviceError::not_allowed(
            "the system denied access to the USB device (a udev rule is needed)",
        ),
        rusb::Error::NoDevice | rusb::Error::NotFound => {
            DeviceError::not_found("the USB device is no longer connected")
        }
        rusb::Error::Busy => DeviceError::invalid_state("the USB interface is busy"),
        rusb::Error::NotSupported => DeviceError::not_supported("not supported by this device"),
        rusb::Error::InvalidParam => DeviceError::type_error("invalid USB parameter"),
        other => DeviceError::network(other.to_string()),
    }
}

struct Found {
    key: String,
    device: Device<Context>,
    desc: rusb::DeviceDescriptor,
    strings: Strings,
}

/// Interface classes WebUSB must not hand to a page (HID, mass storage,
/// smart card, audio, video, wireless controller).
fn protected_class(class: u8, sub: u8, proto: u8) -> bool {
    matches!(class, 0x01 | 0x03 | 0x08 | 0x0B | 0x0E | 0x10) || (class == 0xE0 && sub == 1 && proto == 1)
}

fn read_strings(device: &Device<Context>, desc: &rusb::DeviceDescriptor) -> Strings {
    let id = (device.bus_number(), device.address(), desc.vendor_id(), desc.product_id());
    if let Some(found) = lock(&STRINGS).as_ref().and_then(|m| m.get(&id)) {
        return found.clone();
    }
    // Reading names needs the device open. Without access we just show ids.
    let strings = match device.open() {
        Ok(handle) => (
            handle.read_manufacturer_string_ascii(desc).ok(),
            handle.read_product_string_ascii(desc).ok(),
            handle.read_serial_number_string_ascii(desc).ok(),
        ),
        Err(_) => (None, None, None),
    };
    lock(&STRINGS)
        .get_or_insert_with(HashMap::new)
        .insert(id, strings.clone());
    strings
}

fn enumerate() -> Result<Vec<Found>> {
    let list = ctx()?.devices().map_err(map_err)?;
    let mut found = Vec::new();
    for device in list.iter() {
        let Ok(desc) = device.device_descriptor() else { continue };
        if desc.class_code() == 0x09 {
            continue; // hubs are never offered
        }
        let strings = read_strings(&device, &desc);
        // The serial number keeps the key stable across replugging and restarts.
        let tail = match &strings.2 {
            Some(serial) if !serial.is_empty() => serial.clone(),
            _ => format!("{}-{}", device.bus_number(), device.address()),
        };
        let key = format!("usb:{}:{}:{tail}", hex4(desc.vendor_id()), hex4(desc.product_id()));
        found.push(Found { key, device, desc, strings });
    }
    Ok(found)
}

fn interface_classes(device: &Device<Context>, desc: &rusb::DeviceDescriptor) -> Vec<(u8, u8, u8)> {
    let mut classes = Vec::new();
    for index in 0..desc.num_configurations() {
        let Ok(config) = device.config_descriptor(index) else { continue };
        for interface in config.interfaces() {
            for alt in interface.descriptors() {
                classes.push((alt.class_code(), alt.sub_class_code(), alt.protocol_code()));
            }
        }
    }
    classes
}

fn filter_matches(filter: &Value, found: &Found) -> bool {
    let d = &found.desc;
    let eq = |key: &str, value: u64| filter.get(key).and_then(Value::as_u64).is_none_or(|v| v == value);
    if !eq("vendorId", d.vendor_id() as u64) || !eq("productId", d.product_id() as u64) {
        return false;
    }
    if let Some(serial) = filter.get("serialNumber").and_then(Value::as_str)
        && found.strings.2.as_deref() != Some(serial)
    {
        return false;
    }
    let (class, sub, proto) = (
        filter.get("classCode").and_then(Value::as_u64),
        filter.get("subclassCode").and_then(Value::as_u64),
        filter.get("protocolCode").and_then(Value::as_u64),
    );
    if class.is_none() && sub.is_none() && proto.is_none() {
        return true;
    }
    let matches = |c: u8, s: u8, p: u8| {
        class.is_none_or(|v| v == c as u64)
            && sub.is_none_or(|v| v == s as u64)
            && proto.is_none_or(|v| v == p as u64)
    };
    matches(d.class_code(), d.sub_class_code(), d.protocol_code())
        || interface_classes(&found.device, d).iter().any(|&(c, s, p)| matches(c, s, p))
}

fn describe(found: &Found) -> Value {
    let d = &found.desc;
    let (usb, dev) = (d.usb_version(), d.device_version());
    let mut configurations = Vec::new();
    for index in 0..d.num_configurations() {
        let Ok(config) = found.device.config_descriptor(index) else { continue };
        let mut interfaces = Vec::new();
        for interface in config.interfaces() {
            let mut alternates = Vec::new();
            for alt in interface.descriptors() {
                let endpoints: Vec<Value> = alt
                    .endpoint_descriptors()
                    .map(|ep| {
                        json!({
                            "endpointNumber": ep.number(),
                            "direction": if ep.direction() == Direction::In { "in" } else { "out" },
                            "type": match ep.transfer_type() {
                                TransferType::Bulk => "bulk",
                                TransferType::Interrupt => "interrupt",
                                _ => "isochronous",
                            },
                            "packetSize": ep.max_packet_size(),
                        })
                    })
                    .collect();
                alternates.push(json!({
                    "alternateSetting": alt.setting_number(),
                    "interfaceClass": alt.class_code(),
                    "interfaceSubclass": alt.sub_class_code(),
                    "interfaceProtocol": alt.protocol_code(),
                    "endpoints": endpoints,
                }));
            }
            interfaces.push(json!({ "interfaceNumber": interface.number(), "alternates": alternates }));
        }
        configurations.push(json!({ "configurationValue": config.number(), "interfaces": interfaces }));
    }
    json!({
        "key": found.key,
        "vendorId": d.vendor_id(),
        "productId": d.product_id(),
        "usbVersionMajor": usb.major(), "usbVersionMinor": usb.minor(), "usbVersionSubminor": usb.sub_minor(),
        "deviceClass": d.class_code(), "deviceSubclass": d.sub_class_code(), "deviceProtocol": d.protocol_code(),
        "deviceVersionMajor": dev.major(), "deviceVersionMinor": dev.minor(), "deviceVersionSubminor": dev.sub_minor(),
        "manufacturerName": found.strings.0,
        "productName": found.strings.1,
        "serialNumber": found.strings.2,
        "configurations": configurations,
    })
}

fn find(key: &str) -> Result<Found> {
    enumerate()?
        .into_iter()
        .find(|f| f.key == key)
        .ok_or_else(|| DeviceError::not_found("the USB device is not connected"))
}

fn check_granted(origin: &str, key: &str) -> Result<()> {
    if permission::is_granted(origin, DeviceKind::Usb, key) {
        Ok(())
    } else {
        Err(DeviceError::not_allowed("this site has no access to that USB device"))
    }
}

fn handle_for(origin: &str, args: &Value) -> Result<(String, Arc<DeviceHandle<Context>>)> {
    let key = arg_str(args, "key")?.to_owned();
    check_granted(origin, &key)?;
    let handle = lock(&OPEN)
        .as_ref()
        .and_then(|m| m.get(&key).cloned())
        .ok_or_else(|| DeviceError::invalid_state("the device is not open"))?;
    Ok((key, handle))
}

fn recipient_bits(text: &str) -> Result<u8> {
    Ok(match text {
        "device" => 0,
        "interface" => 1,
        "endpoint" => 2,
        "other" => 3,
        _ => return Err(DeviceError::type_error("bad control recipient")),
    })
}

fn request_type(direction: u8, setup: &Value) -> Result<u8> {
    let kind = match arg_str(setup, "requestType")? {
        "standard" => 0,
        "class" => 1,
        "vendor" => 2,
        _ => return Err(DeviceError::type_error("bad control request type")),
    };
    Ok((direction << 7) | (kind << 5) | recipient_bits(arg_str(setup, "recipient")?)?)
}

fn status_for(error: rusb::Error) -> Result<&'static str> {
    match error {
        rusb::Error::Pipe => Ok("stall"),
        rusb::Error::Overflow => Ok("babble"),
        other => Err(map_err(other)),
    }
}

/// Bulk or interrupt, taken from the active configuration.
fn endpoint_type(handle: &DeviceHandle<Context>, address: u8) -> Result<TransferType> {
    let config = handle.device().active_config_descriptor().map_err(map_err)?;
    for interface in config.interfaces() {
        for alt in interface.descriptors() {
            for ep in alt.endpoint_descriptors() {
                if ep.address() == address {
                    return Ok(ep.transfer_type());
                }
            }
        }
    }
    Err(DeviceError::not_found("no such endpoint in the active configuration"))
}

pub(crate) fn call(origin: &str, op: &str, args: &Value) -> Option<Result<Value>> {
    Some(match op {
        "getDevices" => get_devices(origin),
        "requestDevice" => request_device(origin, args),
        "open" => open(origin, args),
        "close" => close(origin, args),
        "forget" => forget(origin, args),
        "selectConfiguration" => with_handle(origin, args, |h, args| {
            let value = arg_u64(args, "value").unwrap_or(0) as u8;
            h.set_active_configuration(value).map_err(map_err)?;
            Ok(json!({}))
        }),
        "claimInterface" => claim(origin, args),
        "releaseInterface" => release(origin, args),
        "selectAlternateInterface" => with_handle(origin, args, |h, args| {
            let iface = arg_u64(args, "interfaceNumber").unwrap_or(0) as u8;
            let alt = arg_u64(args, "alternateSetting").unwrap_or(0) as u8;
            h.set_alternate_setting(iface, alt).map_err(map_err)?;
            Ok(json!({}))
        }),
        "controlTransferIn" => with_handle(origin, args, |h, args| {
            let setup = args.get("setup").ok_or_else(|| DeviceError::type_error("missing setup"))?;
            let mut buf = vec![0u8; arg_u64(args, "length").unwrap_or(0).min(65535) as usize];
            match h.read_control(
                request_type(1, setup)?,
                arg_u64(setup, "request").unwrap_or(0) as u8,
                arg_u64(setup, "value").unwrap_or(0) as u16,
                arg_u64(setup, "index").unwrap_or(0) as u16,
                &mut buf,
                TIMEOUT,
            ) {
                Ok(n) => Ok(json!({ "status": "ok", "data": b64(&buf[..n]) })),
                Err(e) => Ok(json!({ "status": status_for(e)? })),
            }
        }),
        "controlTransferOut" => with_handle(origin, args, |h, args| {
            let setup = args.get("setup").ok_or_else(|| DeviceError::type_error("missing setup"))?;
            let data = arg_bytes(args, "data").unwrap_or_default();
            match h.write_control(
                request_type(0, setup)?,
                arg_u64(setup, "request").unwrap_or(0) as u8,
                arg_u64(setup, "value").unwrap_or(0) as u16,
                arg_u64(setup, "index").unwrap_or(0) as u16,
                &data,
                TIMEOUT,
            ) {
                Ok(n) => Ok(json!({ "status": "ok", "bytesWritten": n })),
                Err(e) => Ok(json!({ "status": status_for(e)? })),
            }
        }),
        "transferIn" => with_handle(origin, args, |h, args| {
            let address = 0x80 | arg_u64(args, "endpointNumber").unwrap_or(0) as u8;
            let mut buf = vec![0u8; arg_u64(args, "length").unwrap_or(0).min(1 << 20) as usize];
            let result = match endpoint_type(h, address)? {
                TransferType::Bulk => h.read_bulk(address, &mut buf, TIMEOUT),
                TransferType::Interrupt => h.read_interrupt(address, &mut buf, TIMEOUT),
                _ => return Err(DeviceError::not_supported("isochronous transfers are not supported")),
            };
            match result {
                Ok(n) => Ok(json!({ "status": "ok", "data": b64(&buf[..n]) })),
                Err(e) => Ok(json!({ "status": status_for(e)? })),
            }
        }),
        "transferOut" => with_handle(origin, args, |h, args| {
            let address = arg_u64(args, "endpointNumber").unwrap_or(0) as u8 & 0x0f;
            let data = arg_bytes(args, "data").unwrap_or_default();
            let result = match endpoint_type(h, address)? {
                TransferType::Bulk => h.write_bulk(address, &data, TIMEOUT),
                TransferType::Interrupt => h.write_interrupt(address, &data, TIMEOUT),
                _ => return Err(DeviceError::not_supported("isochronous transfers are not supported")),
            };
            match result {
                Ok(n) => Ok(json!({ "status": "ok", "bytesWritten": n })),
                Err(e) => Ok(json!({ "status": status_for(e)? })),
            }
        }),
        "clearHalt" => with_handle(origin, args, |h, args| {
            let number = arg_u64(args, "endpointNumber").unwrap_or(0) as u8 & 0x0f;
            let address = if arg_str(args, "direction")? == "in" { number | 0x80 } else { number };
            h.clear_halt(address).map_err(map_err)?;
            Ok(json!({}))
        }),
        "reset" => with_handle(origin, args, |h, _| {
            h.reset().map_err(map_err)?;
            Ok(json!({}))
        }),
        _ => return None,
    })
}

fn with_handle(
    origin: &str,
    args: &Value,
    run: impl FnOnce(&DeviceHandle<Context>, &Value) -> Result<Value>,
) -> Result<Value> {
    let (_, handle) = handle_for(origin, args)?;
    run(&handle, args)
}

fn get_devices(origin: &str) -> Result<Value> {
    let devices: Vec<Value> = enumerate()?
        .iter()
        .filter(|f| permission::is_granted(origin, DeviceKind::Usb, &f.key))
        .map(describe)
        .collect();
    Ok(json!(devices))
}

fn request_device(origin: &str, args: &Value) -> Result<Value> {
    let filters: Vec<Value> = args
        .get("filters")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let all = enumerate()?;
    let matching: Vec<&Found> = all
        .iter()
        .filter(|f| filters.is_empty() || filters.iter().any(|flt| filter_matches(flt, f)))
        .collect();
    let candidates = matching
        .iter()
        .map(|f| DeviceCandidate {
            key: f.key.clone(),
            name: f.strings.1.clone().unwrap_or_else(|| "Unknown USB device".to_owned()),
            detail: format!(
                "USB {}:{}{}",
                hex4(f.desc.vendor_id()),
                hex4(f.desc.product_id()),
                f.strings.0.as_ref().map(|m| format!(" ({m})")).unwrap_or_default()
            ),
            vendor_id: Some(f.desc.vendor_id()),
            product_id: Some(f.desc.product_id()),
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Err(DeviceError::not_found("no USB device matches the filters"));
    }
    let keys = permission::request(origin, DeviceKind::Usb, args.clone(), candidates)?;
    let chosen = matching
        .iter()
        .find(|f| keys.contains(&f.key))
        .ok_or_else(|| DeviceError::not_found("no device was selected"))?;
    Ok(describe(chosen))
}

fn open(origin: &str, args: &Value) -> Result<Value> {
    let key = arg_str(args, "key")?.to_owned();
    check_granted(origin, &key)?;
    if lock(&OPEN).as_ref().is_some_and(|m| m.contains_key(&key)) {
        return Ok(json!({}));
    }
    let handle = find(&key)?.device.open().map_err(map_err)?;
    lock(&OPEN)
        .get_or_insert_with(HashMap::new)
        .insert(key, Arc::new(handle));
    Ok(json!({}))
}

fn close(origin: &str, args: &Value) -> Result<Value> {
    let key = arg_str(args, "key")?.to_owned();
    check_granted(origin, &key)?;
    let handle = lock(&OPEN).as_mut().and_then(|m| m.remove(&key));
    if let Some(handle) = handle {
        let claimed = lock(&CLAIMED).as_mut().and_then(|m| m.remove(&key)).unwrap_or_default();
        for iface in claimed {
            let _ = handle.release_interface(iface);
        }
    }
    Ok(json!({}))
}

fn forget(origin: &str, args: &Value) -> Result<Value> {
    let key = arg_str(args, "key")?;
    close(origin, args)?;
    permission::revoke(origin, DeviceKind::Usb, Some(key));
    Ok(json!({}))
}

fn claim(origin: &str, args: &Value) -> Result<Value> {
    let (key, handle) = handle_for(origin, args)?;
    let number = arg_u64(args, "interfaceNumber").unwrap_or(0) as u8;
    let config = handle.device().active_config_descriptor().map_err(map_err)?;
    for interface in config.interfaces().filter(|i| i.number() == number) {
        for alt in interface.descriptors() {
            if protected_class(alt.class_code(), alt.sub_class_code(), alt.protocol_code()) {
                return Err(DeviceError::security("that interface class is protected"));
            }
        }
    }
    // Needed so the kernel driver (cdc_acm, ...) steps aside. Not every
    // platform supports it, and then the claim itself reports the problem.
    let _ = handle.set_auto_detach_kernel_driver(true);
    handle.claim_interface(number).map_err(map_err)?;
    lock(&CLAIMED).get_or_insert_with(HashMap::new).entry(key).or_default().insert(number);
    Ok(json!({}))
}

fn release(origin: &str, args: &Value) -> Result<Value> {
    let (key, handle) = handle_for(origin, args)?;
    let number = arg_u64(args, "interfaceNumber").unwrap_or(0) as u8;
    handle.release_interface(number).map_err(map_err)?;
    if let Some(set) = lock(&CLAIMED).as_mut().and_then(|m| m.get_mut(&key)) {
        set.remove(&number);
    }
    Ok(json!({}))
}
