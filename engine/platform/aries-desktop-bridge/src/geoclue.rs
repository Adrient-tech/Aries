//! Geolocation through GeoClue2 on the system bus.
//!
//! One GeoClue client is created on first use and kept for the life of the
//! process. GeoClue only answers apps listed in `/etc/geoclue/geoclue.conf`;
//! Aries registers itself with the desktop id `aries` (the `aries.desktop`
//! file must exist or be allowed in that config), otherwise `Start` fails with
//! AccessDenied and this module reports `denied`.

use crate::error::{Error, ErrorKind, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zbus::{blocking::{Connection, Proxy}, zvariant::OwnedObjectPath};

const DEST: &str = "org.freedesktop.GeoClue2";

struct Client {
    connection: Connection,
    client_path: String,
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);

fn ensure_client() -> Result<(Connection, String)> {
    let mut guard = CLIENT.lock();
    if let Some(client) = guard.as_ref() {
        return Ok((client.connection.clone(), client.client_path.clone()));
    }
    let connection = Connection::system()?;
    let manager = Proxy::new(&connection, DEST, "/org/freedesktop/GeoClue2/Manager", "org.freedesktop.GeoClue2.Manager")?;
    let path: OwnedObjectPath = manager.call("GetClient", &())?;
    let client_path = path.as_str().to_owned();
    let client = Proxy::new(&connection, DEST, client_path.clone(), "org.freedesktop.GeoClue2.Client")?;
    client.set_property("DesktopId", "aries").map_err(Error::from)?;
    // 8 = EXACT. Lower accuracy asks the service for less precise (city level) data.
    client.set_property("RequestedAccuracyLevel", 8u32).map_err(Error::from)?;
    client.call_method("Start", &()).map_err(|error| {
        let mapped = Error::from(error);
        if mapped.kind == ErrorKind::Denied {
            Error::denied("GeoClue refused location access for Aries. Allow the \"aries\" desktop id in /etc/geoclue/geoclue.conf or the desktop's location privacy settings.")
        } else {
            mapped
        }
    })?;
    *guard = Some(Client { connection: connection.clone(), client_path: client_path.clone() });
    Ok((connection, client_path))
}

/// `args`: timeoutMs (default 10000). Returns the GeolocationPosition fields.
pub fn position(args: &Value) -> Result<Value> {
    let timeout = args.get("timeoutMs").and_then(Value::as_u64).unwrap_or(10_000).clamp(100, 120_000);
    let (connection, client_path) = ensure_client()?;
    let client = Proxy::new(&connection, DEST, client_path.as_str(), "org.freedesktop.GeoClue2.Client")?;
    let deadline = Instant::now() + Duration::from_millis(timeout);
    let location_path = loop {
        let path: OwnedObjectPath = client.get_property("Location")?;
        if path.as_str() != "/" {
            break path;
        }
        if Instant::now() >= deadline {
            return Err(Error::new(ErrorKind::Timeout, "GeoClue has no location yet"));
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    let location = Proxy::new(&connection, DEST, location_path.as_str(), "org.freedesktop.GeoClue2.Location")?;
    let latitude: f64 = location.get_property("Latitude")?;
    let longitude: f64 = location.get_property("Longitude")?;
    let accuracy: f64 = location.get_property("Accuracy")?;
    let altitude: f64 = location.get_property("Altitude").unwrap_or(f64::MIN);
    let speed: f64 = location.get_property("Speed").unwrap_or(-1.0);
    let heading: f64 = location.get_property("Heading").unwrap_or(-1.0);
    // GeoClue uses the smallest f64 for "unknown altitude" and -1 for unknown speed/heading.
    let known = |value: f64, unknown: bool| if unknown { Value::Null } else { json!(value) };
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    Ok(json!({
        "latitude": latitude,
        "longitude": longitude,
        "accuracy": accuracy,
        "altitude": known(altitude, altitude <= -1.0e300),
        "altitudeAccuracy": null,
        "heading": known(heading, heading < 0.0 || heading.is_nan()),
        "speed": known(speed, speed < 0.0 || speed.is_nan()),
        "timestamp": timestamp,
    }))
}
