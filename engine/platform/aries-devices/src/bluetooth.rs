//! Web Bluetooth over BlueZ on the system D-Bus (`zbus`, blocking API).
//!
//! The D-Bus connection opens on the first call. Devices are found with a
//! short BlueZ discovery run, listed in the chooser, and granted by address.
//! A grant also records which GATT services the page may use (the services in
//! its filters plus `optionalServices`); every GATT call is checked against
//! that list. Notifications come from one listener thread that starts with
//! the first `startNotifications` and feeds a per-origin queue.
//!
//! Not done: the service allow-list is kept in memory only, so after a browser
//! restart a remembered device needs a new `requestDevice` before GATT use.

use crate::error::{DeviceError, Result};
use crate::permission::{self, DeviceCandidate, DeviceKind};
use crate::util::{arg_bool, arg_bytes, arg_str, b64, lock};
use serde_json::{Value as Json, json};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::fdo::ManagedObjects;
use zbus::zvariant::{OwnedValue, Value};

const DISCOVERY: Duration = Duration::from_secs(5);
const BLUEZ: &str = "org.bluez";

static CONN: OnceLock<std::result::Result<Connection, String>> = OnceLock::new();
// (origin, device key) -> normalised service UUIDs the page may use
static ALLOWED: Mutex<Option<HashMap<(String, String), BTreeSet<String>>>> = Mutex::new(None);
// characteristic path -> origin that subscribed
static SUBSCRIBED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
// origin -> (characteristic path, value)
static NOTIFIED: Mutex<Option<HashMap<String, VecDeque<(String, Vec<u8>)>>>> = Mutex::new(None);
static LISTENER: OnceLock<()> = OnceLock::new();

type Props = HashMap<String, OwnedValue>;

fn conn() -> Result<&'static Connection> {
    CONN.get_or_init(|| Connection::system().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| DeviceError::not_supported(format!("the system D-Bus is unavailable: {e}")))
}

fn bus_error(error: zbus::Error) -> DeviceError {
    let text = error.to_string();
    if text.contains("NotAuthorized") || text.contains("NotPermitted") || text.contains("AccessDenied") {
        DeviceError::not_allowed(text)
    } else if text.contains("DoesNotExist") || text.contains("UnknownObject") || text.contains("NotFound") {
        DeviceError::not_found(text)
    } else if text.contains("NotSupported") {
        DeviceError::not_supported(text)
    } else if text.contains("NotConnected") {
        DeviceError::network("GATT server is disconnected")
    } else {
        DeviceError::network(text)
    }
}

fn proxy(path: &str, interface: &str) -> Result<Proxy<'static>> {
    Proxy::new(conn()?, BLUEZ, path.to_owned(), interface.to_owned()).map_err(bus_error)
}

fn managed() -> Result<ManagedObjects> {
    proxy("/", "org.freedesktop.DBus.ObjectManager")?
        .call::<_, _, ManagedObjects>("GetManagedObjects", &())
        .map_err(bus_error)
}

fn iface<'a>(objects: &'a ManagedObjects, path: &str, name: &str) -> Option<&'a Props> {
    objects
        .iter()
        .find(|(p, _)| p.as_str() == path)
        .and_then(|(_, ifaces)| ifaces.iter().find(|(n, _)| n.as_str() == name).map(|(_, props)| props))
}

fn prop_str(props: &Props, key: &str) -> Option<String> {
    match &**props.get(key)? {
        Value::Str(s) => Some(s.as_str().to_owned()),
        Value::ObjectPath(p) => Some(p.as_str().to_owned()),
        _ => None,
    }
}

fn prop_bool(props: &Props, key: &str) -> Option<bool> {
    match &**props.get(key)? {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

fn prop_strings(props: &Props, key: &str) -> Vec<String> {
    match props.get(key).map(|v| &**v) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::Str(s) => Some(s.as_str().to_owned()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn value_bytes(value: &Value<'_>) -> Option<Vec<u8>> {
    match value {
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::U8(b) => Some(*b),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// 16 and 32 bit UUIDs expand onto the Bluetooth base UUID.
fn norm_uuid(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    match lower.len() {
        4 => format!("0000{lower}-0000-1000-8000-00805f9b34fb"),
        8 => format!("{lower}-0000-1000-8000-00805f9b34fb"),
        _ => lower,
    }
}

fn address_of(key: &str) -> &str {
    key.strip_prefix("bt:").unwrap_or(key)
}

fn device_path(objects: &ManagedObjects, key: &str) -> Result<String> {
    let address = address_of(key);
    objects
        .iter()
        .find(|(_, ifaces)| {
            ifaces
                .iter()
                .find(|(n, _)| n.as_str() == "org.bluez.Device1")
                .and_then(|(_, props)| prop_str(props, "Address"))
                .is_some_and(|a| a.eq_ignore_ascii_case(address))
        })
        .map(|(p, _)| p.as_str().to_owned())
        .ok_or_else(|| DeviceError::not_found("the Bluetooth device is not known to the system"))
}

fn adapter_path(objects: &ManagedObjects) -> Result<String> {
    objects
        .iter()
        .find(|(_, ifaces)| ifaces.keys().any(|n| n.as_str() == "org.bluez.Adapter1"))
        .map(|(p, _)| p.as_str().to_owned())
        .ok_or_else(|| DeviceError::not_found("no Bluetooth adapter was found"))
}

fn granted(origin: &str, key: &str) -> Result<()> {
    if permission::is_granted(origin, DeviceKind::Bluetooth, key) {
        Ok(())
    } else {
        Err(DeviceError::not_allowed("this site has no access to that Bluetooth device"))
    }
}

fn allowed_services(origin: &str, key: &str) -> BTreeSet<String> {
    lock(&ALLOWED)
        .as_ref()
        .and_then(|m| m.get(&(origin.to_owned(), key.to_owned())).cloned())
        .unwrap_or_default()
}

/// The service `service_path` must belong to this device and be allowed.
fn check_service(origin: &str, key: &str, objects: &ManagedObjects, service_path: &str) -> Result<()> {
    granted(origin, key)?;
    let device = device_path(objects, key)?;
    let service = iface(objects, service_path, "org.bluez.GattService1")
        .ok_or_else(|| DeviceError::not_found("no such GATT service"))?;
    if prop_str(service, "Device").as_deref() != Some(device.as_str()) {
        return Err(DeviceError::not_found("that service belongs to another device"));
    }
    let uuid = prop_str(service, "UUID").unwrap_or_default();
    if !allowed_services(origin, key).contains(&uuid) {
        return Err(DeviceError::security("the page did not request access to that service"));
    }
    Ok(())
}

fn check_characteristic(origin: &str, key: &str, objects: &ManagedObjects, path: &str) -> Result<()> {
    let characteristic = iface(objects, path, "org.bluez.GattCharacteristic1")
        .ok_or_else(|| DeviceError::not_found("no such GATT characteristic"))?;
    let service = prop_str(characteristic, "Service").unwrap_or_default();
    check_service(origin, key, objects, &service)
}

fn flags(props: &Props) -> Json {
    let flags = prop_strings(props, "Flags");
    let has = |name: &str| flags.iter().any(|f| f == name);
    json!({
        "broadcast": has("broadcast"),
        "read": has("read"),
        "writeWithoutResponse": has("write-without-response"),
        "write": has("write"),
        "notify": has("notify"),
        "indicate": has("indicate"),
        "authenticatedSignedWrites": has("authenticated-signed-writes"),
        "reliableWrite": has("reliable-write"),
        "writableAuxiliaries": has("writable-auxiliaries"),
    })
}

fn no_options() -> HashMap<&'static str, Value<'static>> {
    HashMap::new()
}

pub(crate) fn call(origin: &str, op: &str, args: &Json) -> Option<Result<Json>> {
    Some(match op {
        "getAvailability" => Ok(json!({ "available": managed().and_then(|o| adapter_path(&o)).is_ok() })),
        "getDevices" => get_devices(origin),
        "requestDevice" => request_device(origin, args),
        "connect" => connect(origin, args),
        "disconnect" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            let objects = managed()?;
            let path = device_path(&objects, key)?;
            proxy(&path, "org.bluez.Device1")?.call::<_, _, ()>("Disconnect", &()).map_err(bus_error)?;
            Ok(json!({}))
        })(),
        "connected" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            let objects = managed()?;
            let path = device_path(&objects, key)?;
            let connected = iface(&objects, &path, "org.bluez.Device1")
                .and_then(|p| prop_bool(p, "Connected"))
                .unwrap_or(false);
            Ok(json!({ "connected": connected }))
        })(),
        "services" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            granted(origin, key)?;
            let wanted = args.get("uuid").and_then(Json::as_str).map(norm_uuid);
            let allowed = allowed_services(origin, key);
            if let Some(uuid) = &wanted
                && !allowed.contains(uuid)
            {
                return Err(DeviceError::security("the page did not request access to that service"));
            }
            let objects = managed()?;
            let device = device_path(&objects, key)?;
            let mut out = Vec::new();
            for (path, ifaces) in objects.iter() {
                let Some(props) = ifaces.iter().find(|(n, _)| n.as_str() == "org.bluez.GattService1").map(|(_, p)| p) else {
                    continue;
                };
                let uuid = prop_str(props, "UUID").unwrap_or_default();
                if prop_str(props, "Device").as_deref() != Some(device.as_str())
                    || !allowed.contains(&uuid)
                    || wanted.as_ref().is_some_and(|w| *w != uuid)
                {
                    continue;
                }
                out.push(json!({ "path": path.as_str(), "uuid": uuid, "isPrimary": prop_bool(props, "Primary").unwrap_or(true) }));
            }
            Ok(json!(out))
        })(),
        "characteristics" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            let service_path = arg_str(args, "servicePath")?;
            let wanted = args.get("uuid").and_then(Json::as_str).map(norm_uuid);
            let objects = managed()?;
            check_service(origin, key, &objects, service_path)?;
            let mut out = Vec::new();
            for (path, ifaces) in objects.iter() {
                let Some(props) = ifaces.iter().find(|(n, _)| n.as_str() == "org.bluez.GattCharacteristic1").map(|(_, p)| p) else {
                    continue;
                };
                let uuid = prop_str(props, "UUID").unwrap_or_default();
                if prop_str(props, "Service").as_deref() != Some(service_path)
                    || wanted.as_ref().is_some_and(|w| *w != uuid)
                {
                    continue;
                }
                out.push(json!({ "path": path.as_str(), "uuid": uuid, "properties": flags(props) }));
            }
            Ok(json!(out))
        })(),
        "readValue" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            let path = arg_str(args, "path")?;
            check_characteristic(origin, key, &managed()?, path)?;
            let data = proxy(path, "org.bluez.GattCharacteristic1")?
                .call::<_, _, Vec<u8>>("ReadValue", &(no_options(),))
                .map_err(bus_error)?;
            Ok(json!({ "data": b64(&data) }))
        })(),
        "writeValue" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            let path = arg_str(args, "path")?;
            check_characteristic(origin, key, &managed()?, path)?;
            let data = arg_bytes(args, "data")?;
            let mut options = no_options();
            let kind = if arg_bool(args, "withResponse").unwrap_or(true) { "request" } else { "command" };
            options.insert("type", Value::from(kind));
            proxy(path, "org.bluez.GattCharacteristic1")?
                .call::<_, _, ()>("WriteValue", &(data, options))
                .map_err(bus_error)?;
            Ok(json!({}))
        })(),
        "startNotifications" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            let path = arg_str(args, "path")?;
            check_characteristic(origin, key, &managed()?, path)?;
            start_listener()?;
            lock(&SUBSCRIBED).get_or_insert_with(HashMap::new).insert(path.to_owned(), origin.to_owned());
            proxy(path, "org.bluez.GattCharacteristic1")?
                .call::<_, _, ()>("StartNotify", &())
                .map_err(bus_error)?;
            Ok(json!({}))
        })(),
        "stopNotifications" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            let path = arg_str(args, "path")?;
            check_characteristic(origin, key, &managed()?, path)?;
            lock(&SUBSCRIBED).as_mut().map(|m| m.remove(path));
            proxy(path, "org.bluez.GattCharacteristic1")?
                .call::<_, _, ()>("StopNotify", &())
                .map_err(bus_error)?;
            Ok(json!({}))
        })(),
        // Non-blocking: characteristic values pushed since the last drain.
        "drain" => {
            let events: Vec<(String, Vec<u8>)> = lock(&NOTIFIED)
                .as_mut()
                .and_then(|m| m.get_mut(origin))
                .map(|q| q.drain(..).collect())
                .unwrap_or_default();
            Ok(json!({ "events": events.iter().map(|(p, d)| json!({ "path": p, "data": b64(d) })).collect::<Vec<_>>() }))
        }
        "forget" => (|| -> Result<Json> {
            let key = arg_str(args, "key")?;
            permission::revoke(origin, DeviceKind::Bluetooth, Some(key));
            lock(&ALLOWED).as_mut().map(|m| m.remove(&(origin.to_owned(), key.to_owned())));
            Ok(json!({}))
        })(),
        _ => return None,
    })
}

fn start_listener() -> Result<()> {
    let connection = conn()?.clone();
    let mut started = Ok(());
    LISTENER.get_or_init(|| {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.DBus.Properties")
            .and_then(|b| b.member("PropertiesChanged"))
            .map(|b| b.build());
        let iterator = rule.and_then(|rule| MessageIterator::for_match_rule(rule, &connection, None));
        match iterator {
            Ok(iterator) => {
                let spawned = std::thread::Builder::new().name("aries-bluetooth".into()).spawn(move || {
                    for message in iterator.flatten() {
                        handle_signal(&message);
                    }
                });
                if let Err(e) = spawned {
                    started = Err(DeviceError::network(e.to_string()));
                }
            }
            Err(e) => started = Err(bus_error(e)),
        }
    });
    started
}

fn handle_signal(message: &zbus::Message) {
    let Some(path) = message.header().path().map(|p| p.as_str().to_owned()) else { return };
    let Some(origin) = lock(&SUBSCRIBED).as_ref().and_then(|m| m.get(&path).cloned()) else { return };
    let Ok((interface, changed, _)) = message.body().deserialize::<(String, Props, Vec<String>)>() else { return };
    if interface != "org.bluez.GattCharacteristic1" {
        return;
    }
    if let Some(bytes) = changed.get("Value").and_then(|v| value_bytes(v)) {
        let mut all = lock(&NOTIFIED);
        let queue = all.get_or_insert_with(HashMap::new).entry(origin).or_default();
        if queue.len() >= 1024 {
            queue.pop_front();
        }
        queue.push_back((path, bytes));
    }
}

fn describe(objects: &ManagedObjects, key: &str) -> Option<Json> {
    let path = device_path(objects, key).ok()?;
    let props = iface(objects, &path, "org.bluez.Device1")?;
    let name = prop_str(props, "Name").or_else(|| prop_str(props, "Alias"));
    Some(json!({ "key": key, "id": address_of(key), "name": name }))
}

fn get_devices(origin: &str) -> Result<Json> {
    let objects = managed()?;
    let granted_keys: Vec<String> = permission::granted_devices()
        .into_iter()
        .filter(|(o, k, _)| o == origin && *k == DeviceKind::Bluetooth)
        .map(|(_, _, key)| key)
        .collect();
    Ok(json!(granted_keys.iter().filter_map(|k| describe(&objects, k)).collect::<Vec<_>>()))
}

struct Seen {
    key: String,
    name: Option<String>,
    uuids: Vec<String>,
    rssi: Option<i16>,
}

fn collect(objects: &ManagedObjects, seen: &mut HashMap<String, Seen>) {
    for (_, ifaces) in objects.iter() {
        let Some((_, props)) = ifaces.iter().find(|(n, _)| n.as_str() == "org.bluez.Device1") else { continue };
        let Some(address) = prop_str(props, "Address") else { continue };
        let rssi = match props.get("RSSI").map(|v| &**v) {
            Some(Value::I16(r)) => Some(*r),
            _ => None,
        };
        seen.insert(
            address.clone(),
            Seen {
                key: format!("bt:{address}"),
                name: prop_str(props, "Name").or_else(|| prop_str(props, "Alias")),
                uuids: prop_strings(props, "UUIDs").iter().map(|u| norm_uuid(u)).collect(),
                rssi,
            },
        );
    }
}

fn filter_matches(filter: &Json, seen: &Seen) -> bool {
    if let Some(services) = filter.get("services").and_then(Json::as_array)
        && !services.iter().filter_map(Json::as_str).all(|s| seen.uuids.contains(&norm_uuid(s)))
    {
        return false;
    }
    let name = seen.name.as_deref().unwrap_or("");
    if let Some(wanted) = filter.get("name").and_then(Json::as_str)
        && name != wanted
    {
        return false;
    }
    if let Some(prefix) = filter.get("namePrefix").and_then(Json::as_str)
        && !name.starts_with(prefix)
    {
        return false;
    }
    true
}

fn request_device(origin: &str, args: &Json) -> Result<Json> {
    let objects = managed()?;
    let adapter = adapter_path(&objects)?;
    let adapter_proxy = proxy(&adapter, "org.bluez.Adapter1")?;
    let powered = iface(&objects, &adapter, "org.bluez.Adapter1")
        .and_then(|p| prop_bool(p, "Powered"))
        .unwrap_or(false);
    if !powered {
        proxy(&adapter, "org.freedesktop.DBus.Properties")?
            .call::<_, _, ()>("Set", &("org.bluez.Adapter1", "Powered", Value::from(true)))
            .map_err(bus_error)?;
    }
    // Devices BlueZ already knows count too, so the chooser is never empty
    // just because a device is quiet during the scan.
    let mut seen = HashMap::new();
    collect(&objects, &mut seen);
    let scanning = adapter_proxy.call::<_, _, ()>("StartDiscovery", &()).is_ok();
    let deadline = Instant::now() + DISCOVERY;
    while scanning && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        if let Ok(objects) = managed() {
            collect(&objects, &mut seen);
        }
    }
    if scanning {
        let _ = adapter_proxy.call::<_, _, ()>("StopDiscovery", &());
    }
    let filters: Vec<Json> = args.get("filters").and_then(Json::as_array).cloned().unwrap_or_default();
    let all = args.get("acceptAllDevices").and_then(Json::as_bool).unwrap_or(false);
    let mut matching: Vec<&Seen> = seen
        .values()
        .filter(|s| all || filters.iter().any(|f| filter_matches(f, s)))
        .collect();
    matching.sort_by_key(|s| std::cmp::Reverse(s.rssi.unwrap_or(i16::MIN)));
    if matching.is_empty() {
        return Err(DeviceError::not_found("no Bluetooth device matches the filters"));
    }
    let candidates: Vec<DeviceCandidate> = matching
        .iter()
        .map(|s| DeviceCandidate {
            key: s.key.clone(),
            name: s.name.clone().unwrap_or_else(|| "Unknown device".to_owned()),
            detail: format!("{}{}", address_of(&s.key), s.rssi.map(|r| format!(" ({r} dBm)")).unwrap_or_default()),
            vendor_id: None,
            product_id: None,
        })
        .collect();
    let keys = permission::request(origin, DeviceKind::Bluetooth, args.clone(), candidates)?;
    let chosen = matching
        .iter()
        .find(|s| keys.contains(&s.key))
        .ok_or_else(|| DeviceError::not_found("no device was selected"))?;
    let mut services: BTreeSet<String> = BTreeSet::new();
    for filter in &filters {
        for s in filter.get("services").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str) {
            services.insert(norm_uuid(s));
        }
    }
    for s in args.get("optionalServices").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str) {
        services.insert(norm_uuid(s));
    }
    lock(&ALLOWED)
        .get_or_insert_with(HashMap::new)
        .insert((origin.to_owned(), chosen.key.clone()), services);
    Ok(json!({ "key": chosen.key, "id": address_of(&chosen.key), "name": chosen.name }))
}

fn connect(origin: &str, args: &Json) -> Result<Json> {
    let key = arg_str(args, "key")?;
    granted(origin, key)?;
    let objects = managed()?;
    let path = device_path(&objects, key)?;
    let device = proxy(&path, "org.bluez.Device1")?;
    device.call::<_, _, ()>("Connect", &()).map_err(bus_error)?;
    // GATT calls only work once BlueZ has resolved the services.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let objects = managed()?;
        if iface(&objects, &path, "org.bluez.Device1").and_then(|p| prop_bool(p, "ServicesResolved")).unwrap_or(false) {
            return Ok(json!({}));
        }
        if Instant::now() > deadline {
            return Err(DeviceError::network("GATT service discovery timed out"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
