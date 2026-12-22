//! Desktop notifications through `org.freedesktop.Notifications` (session bus).
//!
//! `show` returns at once with the server's notification id. Clicks, action
//! buttons and closing arrive later as events (`notification-click`,
//! `notification-close`) for the owner that showed the notification.

use crate::{
    error::{Error, Result},
    events,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Once};
use zbus::{blocking::{Connection, Proxy}, zvariant::Value as ZValue};

const DEST: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const IFACE: &str = "org.freedesktop.Notifications";

struct Live {
    owner: u64,
    reference: u64,
}

static LIVE: Mutex<Option<HashMap<u32, Live>>> = Mutex::new(None);
/// (origin, tag) -> server id, so a notification with the same tag replaces the old one.
static TAGS: Mutex<Option<HashMap<(String, String), u32>>> = Mutex::new(None);
static LISTENERS: Once = Once::new();

fn proxy() -> Result<Proxy<'static>> {
    let connection = Connection::session()?;
    Ok(Proxy::new(&connection, DEST, PATH, IFACE)?)
}

fn start_listeners() {
    LISTENERS.call_once(|| {
        std::thread::Builder::new()
            .name("aries-notify-action".into())
            .spawn(|| {
                let Ok(proxy) = proxy() else { return };
                let Ok(signals) = proxy.receive_signal("ActionInvoked") else { return };
                for message in signals {
                    let Ok((id, key)) = message.body().deserialize::<(u32, String)>() else { continue };
                    let target = LIVE.lock().as_ref().and_then(|live| live.get(&id).map(|l| (l.owner, l.reference)));
                    if let Some((owner, reference)) = target {
                        let action = if key == "default" { "" } else { key.as_str() };
                        events::push(owner, "notification-click", json!({ "ref": reference, "action": action }));
                    }
                }
            })
            .ok();
        std::thread::Builder::new()
            .name("aries-notify-closed".into())
            .spawn(|| {
                let Ok(proxy) = proxy() else { return };
                let Ok(signals) = proxy.receive_signal("NotificationClosed") else { return };
                for message in signals {
                    let Ok((id, reason)) = message.body().deserialize::<(u32, u32)>() else { continue };
                    let target = LIVE.lock().as_mut().and_then(|live| live.remove(&id).map(|l| (l.owner, l.reference)));
                    if let Some((owner, reference)) = target {
                        // reason: 1 expired, 2 dismissed by the user, 3 closed by close(), 4 undefined
                        events::push(owner, "notification-close", json!({ "ref": reference, "reason": reason }));
                    }
                }
            })
            .ok();
    });
}

/// Turn an icon URL into something a notification server accepts. Only local
/// files are used; remote icons are not fetched here.
fn icon_path(icon: &str) -> String {
    if let Some(rest) = icon.strip_prefix("file://") {
        return percent_encoding::percent_decode_str(rest).decode_utf8_lossy().into_owned();
    }
    if icon.contains("://") || icon.starts_with("data:") {
        return String::new();
    }
    icon.to_owned()
}

/// `args`: origin, ref (page-chosen number), title, body, icon, tag, silent,
/// requireInteraction, actions [{action,title}].
pub fn show(owner: u64, args: &Value) -> Result<Value> {
    let proxy = proxy()?;
    start_listeners();
    let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    let origin = text("origin");
    let tag = text("tag");
    let reference = args.get("ref").and_then(Value::as_u64).unwrap_or(0);

    let replaces = if tag.is_empty() {
        0
    } else {
        TAGS.lock().as_ref().and_then(|tags| tags.get(&(origin.clone(), tag.clone())).copied()).unwrap_or(0)
    };

    // "default" is the action a click on the body triggers.
    let mut actions: Vec<String> = vec!["default".into(), "Open".into()];
    if let Some(list) = args.get("actions").and_then(Value::as_array) {
        for item in list.iter().take(3) {
            if let (Some(action), Some(title)) = (item.get("action").and_then(Value::as_str), item.get("title").and_then(Value::as_str)) {
                actions.push(action.to_owned());
                actions.push(title.to_owned());
            }
        }
    }
    let silent = args.get("silent").and_then(Value::as_bool).unwrap_or(false);
    let sticky = args.get("requireInteraction").and_then(Value::as_bool).unwrap_or(false);
    let mut hints: HashMap<&str, ZValue<'_>> = HashMap::new();
    hints.insert("urgency", ZValue::from(if sticky { 2u8 } else { 1u8 }));
    hints.insert("desktop-entry", ZValue::from("aries"));
    if silent {
        hints.insert("suppress-sound", ZValue::from(true));
    }
    let title = text("title");
    // The server shows the origin so a page cannot pose as another app.
    let host = origin.trim_start_matches("https://").trim_start_matches("http://");
    let body = if text("body").is_empty() { host.to_owned() } else { format!("{}\n{host}", text("body")) };
    let timeout: i32 = if sticky { 0 } else { -1 };
    let id: u32 = proxy.call(
        "Notify",
        &("Aries", replaces, icon_path(&text("icon")), title, body, actions, hints, timeout),
    )?;

    LIVE.lock().get_or_insert_with(HashMap::new).insert(id, Live { owner, reference });
    if !tag.is_empty() {
        TAGS.lock().get_or_insert_with(HashMap::new).insert((origin, tag), id);
    }
    events::push(owner, "notification-show", json!({ "ref": reference }));
    Ok(json!({ "id": id }))
}

/// Close a notification by the id `show` returned.
pub fn close(owner: u64, args: &Value) -> Result<Value> {
    let id = args.get("id").and_then(Value::as_u64).ok_or_else(|| Error::invalid("notify.close needs an id"))? as u32;
    // A page may only close notifications it showed itself.
    let mine = LIVE.lock().as_ref().and_then(|live| live.get(&id)).is_some_and(|live| live.owner == owner);
    if !mine {
        return Ok(Value::Null);
    }
    proxy()?.call::<_, _, ()>("CloseNotification", &(id,))?;
    Ok(Value::Null)
}
