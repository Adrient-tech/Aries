//! W18 page commands: updates, relaunch, start at login, Windows-only stubs.
//!
//! Updates come from `aries-update`: a signed manifest on adrient.com (or the
//! GitHub releases of Adrient-tech/Aries), checked with an ed25519 key baked
//! in at build time through `ARIES_UPDATE_PUBLIC_KEY`. A build without that
//! key reports `unavailable`, as does a binary run from a Cargo `target`
//! folder, so a development build never replaces itself.
//!
//! Also here: [`notify`] for desktop notifications (finished downloads) and
//! [`apply_staged_update`] for the window's quit path.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::Duration,
};

use aries_update::{State, Updater};
use serde_json::{Value, json};

use super::Answer;

/// Name of the autostart entry and of the installed desktop file.
const DESKTOP_ID: &str = "org.adrient.aries";

/// Asks the window to quit; set once by the window. Until then the process
/// exits directly.
static QUIT_HOOK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Registers the function that closes Aries the orderly way (saves tabs and
/// settings). Called once from the window code.
pub fn set_quit_hook(hook: impl Fn() + Send + Sync + 'static) {
    let _ = QUIT_HOOK.set(Box::new(hook));
}

/// Quits shortly after the page got its answer, so the reply is not cut off.
fn quit_soon() {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(400));
        match QUIT_HOOK.get() {
            Some(hook) => hook(),
            None => std::process::exit(0),
        }
    });
}

fn exe_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let text = exe.to_string_lossy();
    Some(match text.strip_suffix(" (deleted)") {
        Some(clean) => PathBuf::from(clean),
        None => exe,
    })
}

/// A binary inside a Cargo `target` folder is a development build.
fn is_development_build() -> bool {
    exe_path().is_some_and(|exe| exe.components().any(|c| c.as_os_str() == "target"))
}

fn updater() -> &'static Updater {
    static UPDATER: OnceLock<Updater> = OnceLock::new();
    UPDATER.get_or_init(|| {
        let key = if is_development_build() {
            None
        } else {
            // The key slot in the aries-update crate (or the build-time
            // ARIES_UPDATE_PUBLIC_KEY). Empty until the owner runs
            // scripts/release/gen-update-key.sh.
            aries_update::embedded_public_key()
        };
        let root = dirs::data_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("aries")
            .join("updates");
        let _ = fs::create_dir_all(&root);
        Updater::new(env!("CARGO_PKG_VERSION"), root, key)
    })
}

/// The installed `resources` folder the updater may replace. `None` when
/// resources come from the source tree or an override, which must stay as is.
fn replaceable_resources() -> Option<PathBuf> {
    let dir = crate::wallpaper::resource_dir()?;
    let source_tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let overridden = std::env::var_os("ARIES_RESOURCES").is_some();
    (dir != source_tree && !overridden).then_some(dir)
}

/// Swaps in a downloaded update without starting it. The window calls this
/// when it quits normally, so the next launch is the new version.
pub fn apply_staged_update() {
    if matches!(updater().state(), State::Ready { .. }) {
        let _ = updater().apply_staged(replaceable_resources().as_deref());
    }
}

fn announce_update_change() {
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit("aries:ui-command", Value::String("updates.changed".to_owned()));
    }
}

/// Shows a desktop notification through `notify-send`. Arguments go straight
/// to the program (no shell), after `--`, so a file name cannot act as an option.
pub fn notify(title: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args(["--app-name=Aries", "--icon=org.adrient.aries", "--"])
        .arg(title)
        .arg(body)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

// Start at login: an XDG autostart entry.

fn autostart_file() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("autostart").join(format!("{DESKTOP_ID}.desktop")))
}

/// Quotes a path for a `.desktop` Exec line.
fn exec_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::from("\"");
    for c in text.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn login_item_status() -> Value {
    let supported = autostart_file().is_some() && exe_path().is_some() && !is_development_build();
    let enabled = autostart_file().is_some_and(|f| f.is_file());
    json!({ "supported": supported, "enabled": enabled, "needs_approval": false })
}

fn login_item_set(enabled: bool) -> Result<Value, String> {
    let file = autostart_file().ok_or("no config folder")?;
    if enabled {
        if is_development_build() {
            return Err("a development build cannot start at login".to_owned());
        }
        let exe = exe_path().ok_or("cannot find the Aries program")?;
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Aries\nComment=Start Aries at login\n\
             Exec={}\nIcon={DESKTOP_ID}\nTerminal=false\n\
             X-GNOME-Autostart-enabled=true\n",
            exec_quote(&exe)
        );
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&file, entry).map_err(|e| e.to_string())?;
    } else if file.is_file() {
        fs::remove_file(&file).map_err(|e| e.to_string())?;
    }
    Ok(login_item_status())
}

/// Opens the desktop's own startup-applications settings, if one is known.
fn open_login_settings() -> bool {
    let tries: [(&str, &[&str]); 3] = [
        ("gnome-control-center", &["applications"]),
        ("systemsettings", &["kcm_autostart"]),
        ("xdg-open", &[]),
    ];
    for (program, args) in tries {
        let mut command = Command::new(program);
        command.args(args);
        if program == "xdg-open" {
            match autostart_file().and_then(|f| f.parent().map(Path::to_owned)) {
                Some(dir) if dir.is_dir() => command.arg(dir),
                _ => continue,
            };
        }
        let started = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok();
        if started {
            return true;
        }
    }
    false
}

/// Opens the system's software-update tool (a package-managed install gets
/// its Aries updates there). `false` when none is installed.
fn open_software_update() -> bool {
    let tries: [(&str, &[&str]); 3] = [
        ("gnome-software", &["--mode=updates"]),
        ("plasma-discover", &["--mode", "update"]),
        ("update-manager", &[]),
    ];
    tries.iter().any(|(program, args)| {
        Command::new(program)
            .args(*args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    })
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    Some(match command {
        "update_status" => Ok(updater().state().to_json()),
        "update_check" => {
            let state = updater().check();
            announce_update_change();
            Ok(state.to_json())
        }
        "update_highlights" => Ok(match updater().highlights() {
            Some((version, items)) => json!({ "version": version, "items": items }),
            None => Value::Null,
        }),
        "update_relaunch" => {
            if !matches!(updater().state(), State::Ready { .. }) {
                return Some(Ok(Value::Bool(false)));
            }
            match updater().install_and_relaunch(replaceable_resources().as_deref()) {
                Ok(()) => {
                    announce_update_change();
                    quit_soon();
                    Ok(Value::Bool(true))
                }
                Err(error) => {
                    eprintln!("Aries update: {error}");
                    announce_update_change();
                    Ok(Value::Bool(false))
                }
            }
        }
        // Puts back the version kept from before the last update; the page
        // asks the user to restart afterwards.
        "update_rollback" => {
            if !updater().can_rollback() {
                return Some(Ok(Value::Bool(false)));
            }
            match updater().rollback(replaceable_resources().as_deref()) {
                Ok(()) => {
                    announce_update_change();
                    Ok(Value::Bool(true))
                }
                Err(error) => Err(error),
            }
        }
        "app_relaunch" => match aries_update::relaunch_self() {
            Ok(()) => {
                quit_soon();
                Ok(Value::Bool(true))
            }
            Err(error) => Err(error),
        },
        "open_software_update" => Ok(Value::Bool(open_software_update())),
        "login_item_status" => Ok(login_item_status()),
        "login_item_set" => match args.get("enabled").and_then(Value::as_bool) {
            Some(enabled) => login_item_set(enabled),
            None => Err("enabled must be true or false".to_owned()),
        },
        "login_item_open_settings" => Ok(Value::Bool(open_login_settings())),
        // Windows-only features: not applicable on Linux.
        "windows_diagnostics_settings" => Ok(Value::Bool(false)),
        "windows_reputation_managed" => Ok(Value::Null),
        _ => return None,
    })
}
