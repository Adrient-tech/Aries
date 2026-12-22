//! Aries desktop bridge: the Linux desktop services behind Aries web platform APIs.
//!
//! # Using it
//!
//! Most callers use the one entry point, [`call`], which takes an operation name
//! and JSON arguments and returns JSON, and applies the security rules
//! (secure-context check, permission check, per-owner file grants) before any
//! desktop service is touched:
//!
//! ```ignore
//! let ctx = aries_desktop_bridge::Context { owner: 7, origin: "https://example.com", host_state: None };
//! let reply = aries_desktop_bridge::call_json(&ctx, "notify.show", r#"{"title":"Hi"}"#);
//! // reply = {"ok": {...}} or {"error": {"kind": "denied", "message": "..."}}
//! ```
//!
//! The typed modules ([`notify`], [`geoclue`], [`wake_lock`], [`speech`],
//! [`portal`], [`clipboard`], [`fsa`], [`push`], [`recognition`],
//! [`permissions`], [`events`]) can be used directly by other Aries code that
//! needs the same service (for example the window shell asking the file portal).
//!
//! # Threading
//!
//! Every call can block (D-Bus round trips, portal dialogs waiting for the user,
//! a permission prompt). Never call from the renderer's script thread or the UI
//! thread; run on a worker thread. Results that arrive later come through
//! [`events::drain`].
//!
//! # Operations
//!
//! | op | args | result | permission |
//! |---|---|---|---|
//! | `caps` | | `{notifications, geolocation, wakeLock, speech, recognition, clipboard, picker, push}` booleans | |
//! | `perm.query` / `perm.request` | `{name}` | `"granted"\|"denied"\|"prompt"` | |
//! | `notify.show` / `notify.close` | see [`notify`] | `{id}` | notifications |
//! | `geo.position` | `{timeoutMs}` | position fields | geolocation |
//! | `wake.acquire` / `wake.release` | `{reason}` / `{id}` | `{id}` | screen-wake-lock |
//! | `speech.voices` / `speech.speak` / `speech.cancel` / `speech.pause` / `speech.resume` | see [`speech`] | | |
//! | `recognition.start` / `recognition.stop` | `{ref, lang, maxMs}` / `{ref}` | | microphone |
//! | `clipboard.read` / `clipboard.write` | `{items:[{type,base64}]}` | `{items}` | clipboard-read / clipboard-write |
//! | `picker.open` / `picker.save` | see [`portal`], plus `mode` (`read`/`readwrite`) | `{paths}` | grants the picked paths |
//! | `picker.color` | | `{sRGBHex}` | |
//! | `fsa.stat/list/child/remove/read/begin_write/write/truncate/commit/abort` | see [`fsa`] | | picked paths only |
//! | `fsa.watch` / `fsa.changes` / `fsa.unwatch` | see [`fsa`] (`FileSystemObserver`) | `{id}` / `{stopped,batches}` | picked paths only |
//! | `payment.can_make` / `payment.show` | see [`payment`] | | |
//! | `push.subscribe/get/unsubscribe` | see [`push`] | | notifications |
//! | `events.drain` | | `{events:[{kind,data}]}` | |
//! | `owner.close` | | | frees everything the owner holds |

pub mod clipboard;
pub mod error;
pub mod events;
pub mod fsa;
pub mod geoclue;
pub mod notify;
pub mod paths;
pub mod payment;
pub mod permissions;
pub mod portal;
pub mod push;
pub mod recognition;
pub mod speech;
pub mod wake_lock;

pub use error::{Error, ErrorKind, Result};
use permissions::State;
use serde_json::{Value, json};

/// Who is calling. `owner` identifies the page realm (any unique number the
/// caller chooses); `origin` is the page's serialized origin, e.g. `https://example.com`.
pub struct Context<'a> {
    pub owner: u64,
    pub origin: &'a str,
    /// An outside source of permission decisions that wins over the saved ones
    /// (the renderer passes DevTools permission overrides here). Return `None`
    /// to defer to the saved decision.
    pub host_state: Option<&'a dyn Fn(&str) -> Option<State>>,
}

impl Context<'_> {
    fn state(&self, name: &str) -> State {
        self.host_state.and_then(|f| f(name)).unwrap_or_else(|| permissions::query(self.origin, name))
    }
}

/// Secure contexts: https, the browser's own pages, local files, and localhost.
pub fn is_secure_origin(origin: &str) -> bool {
    if origin.starts_with("https://") || origin.starts_with("aries://") || origin.starts_with("file://") {
        return true;
    }
    let host = origin.strip_prefix("http://").unwrap_or("");
    let host = host.split('/').next().unwrap_or("");
    let host = host.rsplit_once(':').filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit())).map_or(host, |(name, _)| name);
    host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "[::1]"
}

pub const PERMISSION_NAMES: &[&str] = &["notifications", "geolocation", "clipboard-read", "clipboard-write", "microphone", "screen-wake-lock"];

fn require(ctx: &Context<'_>, name: &str) -> Result<()> {
    match ctx.state(name) {
        State::Granted => Ok(()),
        State::Denied => Err(Error::denied(format!("The {name} permission is blocked for this site"))),
        State::Prompt => Err(Error::denied(format!("The {name} permission has not been granted. Call the permission request first."))),
    }
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| Error::invalid(format!("missing {key}")))
}

/// A copy of `args` (an object) with the caller's real origin; a page cannot choose it.
fn with_origin(args: &Value, origin: &str) -> Value {
    let mut copy = if args.is_object() { args.clone() } else { json!({}) };
    copy["origin"] = json!(origin);
    copy
}

fn session_bus_present() -> bool {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() || paths::runtime_dir().join("bus").exists()
}

fn capabilities() -> Value {
    let system_bus = std::path::Path::new("/run/dbus/system_bus_socket").exists() || std::path::Path::new("/var/run/dbus/system_bus_socket").exists();
    let clipboard_tool = (std::env::var_os("WAYLAND_DISPLAY").is_some() && paths::which("wl-copy").is_some())
        || (std::env::var_os("DISPLAY").is_some() && paths::which("xclip").is_some());
    json!({
        "notifications": session_bus_present(),
        "geolocation": system_bus,
        "wakeLock": system_bus,
        "speech": speech::available(),
        "recognition": recognition::available(),
        "clipboard": clipboard_tool,
        "picker": session_bus_present(),
        "payment": payment::available(),
        "push": push::configured(),
    })
}

/// Run one operation. See the table in the crate docs.
pub fn call(ctx: &Context<'_>, op: &str, args: &Value) -> Result<Value> {
    let owner = ctx.owner;
    // Everything except harmless queries needs a secure context.
    if !matches!(op, "caps" | "events.drain" | "owner.close" | "perm.query") && !is_secure_origin(ctx.origin) {
        return Err(Error::denied("This API needs a secure context (https)"));
    }
    match op {
        "caps" => Ok(capabilities()),
        "events.drain" => {
            let drained: Vec<Value> = events::drain(owner).into_iter().map(|e| json!({ "kind": e.kind, "data": e.data })).collect();
            Ok(json!({ "events": drained }))
        }
        "owner.close" => {
            wake_lock::release_owner(owner);
            fsa::forget_owner(owner);
            events::discard(owner);
            Ok(Value::Null)
        }
        "perm.query" | "perm.request" => {
            let name = text(args, "name")?;
            if !PERMISSION_NAMES.contains(&name) {
                return Err(Error::invalid("unknown permission"));
            }
            let state = match (ctx.state(name), op) {
                (decided, _) if decided != State::Prompt => decided,
                (_, "perm.query") => State::Prompt,
                _ => permissions::request(ctx.origin, name),
            };
            Ok(json!(state.as_str()))
        }

        "notify.show" => {
            require(ctx, "notifications")?;
            notify::show(owner, &with_origin(args, ctx.origin))
        }
        "notify.close" => notify::close(owner, args),

        "geo.position" => {
            require(ctx, "geolocation")?;
            geoclue::position(args)
        }

        "wake.acquire" => {
            require(ctx, "screen-wake-lock")?;
            wake_lock::acquire(owner, args)
        }
        "wake.release" => wake_lock::release(args),

        "speech.voices" => speech::voices(),
        "speech.speak" => speech::speak(owner, args),
        "speech.cancel" => speech::cancel(),
        "speech.pause" => speech::pause(),
        "speech.resume" => speech::resume(),

        "recognition.start" => {
            // Asking here is allowed: the page called start(), which is a user-visible request.
            let state = match ctx.state("microphone") {
                State::Prompt => permissions::request(ctx.origin, "microphone"),
                decided => decided,
            };
            if state == State::Granted { recognition::start(owner, args) } else { Err(Error::denied("Microphone access was not granted")) }
        }
        "recognition.stop" => recognition::stop(owner, args),

        "clipboard.read" => {
            require(ctx, "clipboard-read")?;
            clipboard::read()
        }
        "clipboard.write" => {
            require(ctx, "clipboard-write")?;
            clipboard::write(args)
        }

        "picker.open" | "picker.save" => {
            let write = op == "picker.save" || args.get("mode").and_then(Value::as_str) == Some("readwrite");
            let reply = if op == "picker.open" { portal::open(args)? } else { portal::save(args)? };
            if let Some(list) = reply.get("paths").and_then(Value::as_array) {
                for path in list.iter().filter_map(Value::as_str) {
                    // Saving picks a name that may not exist yet; the handle must refer to a real file.
                    if op == "picker.save" {
                        std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
                    }
                    fsa::grant(owner, path, write)?;
                }
            }
            Ok(reply)
        }
        "picker.color" => portal::pick_color(),

        "payment.can_make" => payment::can_make(args),
        "payment.show" => payment::show(&with_origin(args, ctx.origin)),

        "fsa.stat" => fsa::stat(owner, args),
        "fsa.list" => fsa::list(owner, args),
        "fsa.child" => fsa::child(owner, args),
        "fsa.remove" => fsa::remove(owner, args),
        "fsa.read" => fsa::read(owner, args),
        "fsa.begin_write" => fsa::begin_write(owner, args),
        "fsa.write" => fsa::write_chunk(owner, args),
        "fsa.truncate" => fsa::truncate(owner, args),
        "fsa.commit" => fsa::commit(owner, args),
        "fsa.abort" => fsa::abort(owner, args),
        "fsa.watch" => fsa::watch(owner, args),
        "fsa.changes" => fsa::changes(owner, args),
        "fsa.unwatch" => fsa::unwatch(owner, args),

        "push.subscribe" | "push.get" | "push.unsubscribe" => {
            require(ctx, "notifications")?;
            let args = with_origin(args, ctx.origin);
            match op {
                "push.subscribe" => push::subscribe(&args),
                "push.get" => push::get(&args),
                _ => push::unsubscribe(&args),
            }
        }
        _ => Err(Error::invalid(format!("unknown operation {op}"))),
    }
}

/// [`call`] with JSON text in and out; errors become `{"error":{"kind","message"}}`.
pub fn call_json(ctx: &Context<'_>, op: &str, args_json: &str) -> String {
    let outcome = serde_json::from_str::<Value>(if args_json.is_empty() { "null" } else { args_json })
        .map_err(Error::from)
        .and_then(|args| call(ctx, op, &if args.is_null() { json!({}) } else { args }));
    match outcome {
        Ok(value) => json!({ "ok": value }).to_string(),
        Err(error) => json!({ "error": { "kind": error.kind.as_str(), "message": error.message } }).to_string(),
    }
}
