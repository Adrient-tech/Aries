//! Commands from the built-in Svelte pages (the upstream UI UI), split by feature.
//!
//! `internal_pages::dispatch` answers the core commands itself and hands
//! every other one here. Each feature file owns its commands and returns
//! `None` for names it does not know, so files never conflict. Commands and
//! their arguments are listed in `.agents/design/page-commands.md`.
//!
//! Every handler runs on a page-server connection thread: it must not touch
//! GPUI. Work for the window goes through `internal_pages::PageRequest` (see
//! `crate::internal_pages::global()`), events to pages through
//! `InternalPages::emit`.

use serde_json::Value;

pub mod account; // W19: account_*, sync settings
pub mod ai; // W17: page_assist_*, page_style*, work_* models/keys/connections/skills/memory
pub mod extensions; // T10: web_extension_*, extension_action_invoke
pub mod library; // W11: tabs_*, spaces_*, essentials_*, tab_* , history/bookmark/top-site queries
pub mod passwords; // W12: browser_credential_*, browser_passkey_*, passwords and autofill
pub mod shell; // W13: keymap_*, launcher_*, profiles_*, profile_*, default_browser_*, diagnostics_*, focus_control
pub mod site; // W15: site_permission*, page_permission_*, download_*, zoom_call, blocker_*, favicon_probe, browsing_data_call
pub mod storage; // W10: import_*, export_browser_data
pub mod sync_sources; // bookmarks, history and settings for aries-sync
pub mod system; // W18: update_*, app_relaunch, open_software_update, login_item_*, windows_*
pub mod work; // W16: note_call, resource_call, time_call, media_*, voice_*, work_* board

pub type Answer = Option<Result<Value, String>>;

/// Answers `command`, or `None` when no feature owns it.
pub fn dispatch(command: &str, args: &Value) -> Answer {
    account::handle(command, args)
        .or_else(|| ai::handle(command, args))
        .or_else(|| extensions::handle(command, args))
        .or_else(|| library::handle(command, args))
        .or_else(|| passwords::handle(command, args))
        .or_else(|| shell::handle(command, args))
        .or_else(|| site::handle(command, args))
        .or_else(|| storage::handle(command, args))
        .or_else(|| system::handle(command, args))
        .or_else(|| work::handle(command, args))
}
