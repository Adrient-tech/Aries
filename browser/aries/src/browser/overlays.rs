//! Window glue for the permission bubble, the media dock and the mini player.
//!
//! The pieces live in `permission_prompt.rs`, `media_center.rs` and
//! `mini_player.rs`; this file holds what only the window can do: poll the tab
//! in front for media, redraw when a prompt arrives from another thread, and
//! carry out the clicks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{Context, Window};

use super::{
    BrowserWindow, media_center::{self, MediaAction, MediaControl}, mini_player::{self, MiniAction},
    permission_prompt,
};
use crate::{host::TabCommand, palette::Palette};

/// Set from other threads (permission prompts) to ask the window to redraw.
static REDRAW: AtomicBool = AtomicBool::new(false);

/// Called once at startup: prompts raised on a capture or device thread redraw
/// the window, and camera and microphone requests go through the prompt bubble.
pub fn install_prompt_notifier() {
    permission_prompt::set_window_notifier(|| REDRAW.store(true, Ordering::Release));
    permission_prompt::install_capture_handler();
}

/// Asks the permission bubble and waits for the answer. `None` when the
/// request cannot be asked (no window, closed channel).
fn ask(origin: &str, kinds: Vec<permission_prompt::PermissionKind>) -> Option<bool> {
    let answer = permission_prompt::request(permission_prompt::PermissionRequest {
        tab: permission_prompt::foreground_tab(),
        origin: origin.to_owned(),
        kinds,
    });
    match answer.blocking_recv() {
        Ok(permission_prompt::PermissionAnswer::Allow) => Some(true),
        Ok(permission_prompt::PermissionAnswer::Deny) => Some(false),
        Err(_) => None,
    }
}

// ---- device chooser (WebUSB, WebHID, Web Serial, Web Bluetooth) ----------------

/// One device row of the chooser.
#[derive(Clone, Debug)]
pub struct ChooserDevice {
    pub key: String,
    pub name: String,
    pub detail: String,
}

struct ChooserRequest {
    id: u64,
    origin: String,
    kind: String,
    devices: Vec<ChooserDevice>,
    selected: Option<usize>,
    reply: std::sync::mpsc::Sender<Option<String>>,
}

static CHOOSERS: std::sync::Mutex<std::collections::VecDeque<ChooserRequest>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

fn choosers() -> std::sync::MutexGuard<'static, std::collections::VecDeque<ChooserRequest>> {
    CHOOSERS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Shows the device chooser for `origin` and waits until the person picks a
/// device (its key) or cancels (`None`). At most three minutes; at most four
/// questions wait at once. Call it off the window thread (device threads,
/// renderer requests).
pub fn choose_device(origin: &str, kind: &str, devices: Vec<ChooserDevice>) -> Option<String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    if devices.is_empty() {
        return None;
    }
    let (reply, answer) = std::sync::mpsc::channel();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    {
        let mut queue = choosers();
        if queue.len() >= 4 {
            return None;
        }
        queue.push_back(ChooserRequest {
            id,
            origin: origin.to_owned(),
            kind: kind.to_owned(),
            selected: (devices.len() == 1).then_some(0),
            devices,
            reply,
        });
    }
    REDRAW.store(true, Ordering::Release);
    let picked = answer.recv_timeout(Duration::from_secs(180)).ok().flatten();
    choosers().retain(|request| request.id != id);
    REDRAW.store(true, Ordering::Release);
    picked
}

fn answer_chooser(id: u64, connect: bool) {
    let mut queue = choosers();
    let Some(index) = queue.iter().position(|request| request.id == id) else { return };
    if let Some(request) = queue.remove(index) {
        let key = connect
            .then(|| request.selected.and_then(|index| request.devices.get(index)).map(|device| device.key.clone()))
            .flatten();
        let _ = request.reply.send(key);
    }
}

fn select_chooser_row(id: u64, row: usize) {
    if let Some(request) = choosers().iter_mut().find(|request| request.id == id)
        && row < request.devices.len()
    {
        request.selected = Some(row);
    }
}

/// The name of a device kind as the chooser shows it.
pub fn device_kind_label(kind: aries_devices::DeviceKind) -> &'static str {
    use aries_devices::DeviceKind;
    match kind {
        DeviceKind::Usb => "USB device",
        DeviceKind::Hid => "HID device",
        DeviceKind::Serial => "serial port",
        DeviceKind::Bluetooth => "Bluetooth device",
        _ => "device",
    }
}

/// Decides device requests (USB, HID, serial, Bluetooth, MIDI, XR, gamepad).
/// Kinds with candidates show the device chooser; the others ask through
/// the bubble.
struct DevicePrompts;

impl aries_devices::DevicePermissionProvider for DevicePrompts {
    fn decide(&self, request: &aries_devices::DeviceRequest) -> aries_devices::DeviceDecision {
        use aries_devices::{DeviceDecision, DeviceKind};
        if !request.candidates.is_empty() {
            let devices = request
                .candidates
                .iter()
                .map(|candidate| ChooserDevice {
                    key: candidate.key.clone(),
                    name: candidate.name.clone(),
                    detail: candidate.detail.clone(),
                })
                .collect();
            return match choose_device(&request.origin, device_kind_label(request.kind), devices) {
                Some(key) => DeviceDecision::Grant(vec![key]),
                None => DeviceDecision::Deny,
            };
        }
        let kind = match request.kind {
            DeviceKind::Midi => permission_prompt::PermissionKind::Midi,
            DeviceKind::Gamepad | DeviceKind::Xr => permission_prompt::PermissionKind::Sensors,
            _ => permission_prompt::PermissionKind::Devices,
        };
        match ask(&request.origin, vec![kind]) {
            Some(true) => DeviceDecision::Grant(Vec::new()),
            _ => DeviceDecision::Deny,
        }
    }
}

/// Connects the desktop bridge (notifications, geolocation, clipboard) and
/// the device broker to the permission bubble. Call once at startup.
pub fn install_platform_prompts() {
    use permission_prompt::PermissionKind;
    aries_desktop_bridge::permissions::set_prompter(|origin, name| {
        let kind = match name {
            "notifications" => PermissionKind::Notifications,
            "geolocation" => PermissionKind::Geolocation,
            "clipboard-read" => PermissionKind::ClipboardRead,
            "microphone" => PermissionKind::Microphone,
            _ => return None,
        };
        ask(origin, vec![kind])
    });
    aries_devices::set_grant_store(crate::settings::config_dir().join("device_grants.json"));
    aries_devices::set_permission_provider(std::sync::Arc::new(DevicePrompts));
}

/// How often the tab in front is asked what media it plays.
const PROBE_EVERY_TICKS: u32 = 10;

impl BrowserWindow {
    /// The device chooser of the first waiting request (WebUSB, WebHID,
    /// Web Serial, Web Bluetooth): a list of devices, Connect and Cancel.
    pub(super) fn device_chooser_view(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use crate::palette::{radius, text};
        use gpui::{FontWeight, div, prelude::*, px};
        let (id, origin, kind, devices, selected) = {
            let queue = choosers();
            let request = queue.front()?;
            (request.id, request.origin.clone(), request.kind.clone(), request.devices.clone(), request.selected)
        };
        let mut list = div().flex().flex_col().gap(px(2.)).max_h(px(260.)).overflow_hidden();
        for (row, device) in devices.iter().enumerate() {
            let chosen = selected == Some(row);
            list = list.child(
                div()
                    .id(("device-row", row))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(radius::CONTROL))
                    .cursor_pointer()
                    .bg(if chosen { colors.row_active } else { colors.off })
                    .hover_style(move |style| style.bg(colors.hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        select_chooser_row(id, row);
                        cx.notify();
                    }))
                    .child(div().text_size(px(text::BODY)).child(device.name.clone()))
                    .child(div().text_size(px(text::CAPTION)).text_color(colors.faint).child(device.detail.clone())),
            );
        }
        let panel = crate::ui::menu_panel("device-chooser", colors)
            .top(px(84.))
            .left(px(98.))
            .w(px(360.))
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(text::BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{origin} wants to connect to a {kind}")),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(
                        crate::ui::chip("device-connect", "Connect", selected.is_some(), colors).on_click(cx.listener(
                            move |_, _, _, cx| {
                                answer_chooser(id, true);
                                cx.notify();
                            },
                        )),
                    )
                    .child(crate::ui::chip("device-cancel", "Cancel", false, colors).on_click(cx.listener(
                        move |_, _, _, cx| {
                            answer_chooser(id, false);
                            cx.notify();
                        },
                    ))),
            );
        Some(panel.into_any_element())
    }

    /// The bubble that asks whether a site may use a feature.
    pub(super) fn permission_bubble(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let prompt = permission_prompt::current_prompt()?;
        Some(permission_prompt::bubble(prompt, colors, cx, |_, prompt, decision, _, cx| {
            permission_prompt::respond(&prompt.item_id, &prompt.request_id, decision);
            cx.notify();
        }))
    }

    /// The tab in front and its command channel, when it is time to probe.
    fn media_probe_target(&self) -> Option<(u64, tokio::sync::mpsc::UnboundedSender<TabCommand>)> {
        let tab = self.current()?;
        let connection = tab.connection.as_ref()?;
        Some((tab.id, connection.commands.clone()))
    }

    /// Redraws on request of another thread and probes the front tab for media
    /// about every two seconds. Call once from `BrowserWindow::new`.
    pub(super) fn start_media_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |view, cx| {
            let mut ticks = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                ticks = ticks.wrapping_add(1);
                let asked = cx.update(|_, cx| {
                    view.update(cx, |browser, cx| {
                        if REDRAW.swap(false, Ordering::AcqRel) {
                            cx.notify();
                        }
                        if ticks % PROBE_EVERY_TICKS == 0 { browser.media_probe_target() } else { None }
                    })
                });
                let target = match asked {
                    Ok(Ok(target)) => target,
                    _ => break,
                };
                let Some((id, commands)) = target else { continue };
                let info = media_center::probe(&commands).await;
                let done = cx.update(|_, cx| {
                    view.update(cx, |browser, cx| {
                        let floating = info.as_ref().is_some_and(|info| info.floating);
                        let mini_changed = browser.mini.note_probe(id, floating);
                        if browser.media.update(id, info) || mini_changed {
                            cx.notify();
                        }
                    })
                });
                if done.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn media_control(&self, tab: u64, control: MediaControl, cx: &mut Context<Self>) {
        let Some(commands) = self
            .tabs
            .iter()
            .find(|candidate| candidate.id == tab)
            .and_then(|candidate| candidate.connection.as_ref())
            .map(|connection| connection.commands.clone())
        else {
            return;
        };
        cx.spawn(async move |_, _| {
            let _ = media_center::evaluate(&commands, media_center::control_script(control)).await;
        })
        .detach();
    }

    /// The dock listing the tabs that play media.
    pub(super) fn media_dock_view(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.media_dock_open || self.media.is_empty() {
            return None;
        }
        Some(media_center::panel(
            &self.media,
            colors,
            cx,
            |view, _, cx| {
                view.media_dock_open = false;
                cx.notify();
            },
            |view, action, window, cx| match action {
                MediaAction::Toggle(tab) => view.media_control(tab, MediaControl::Toggle, cx),
                MediaAction::ToggleMute(tab) => view.media_control(tab, MediaControl::ToggleMute, cx),
                MediaAction::Show(tab) => view.select_tab(tab, window, cx),
            },
        ))
    }

    /// The strip with the floating video while another tab is in front.
    pub(super) fn mini_player_view(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.mini.shows_bar(self.active) {
            return None;
        }
        let tab = self.mini.tab()?;
        let title = self
            .tabs
            .iter()
            .find(|candidate| candidate.id == tab)
            .map_or_else(|| "Video".to_owned(), |candidate| candidate.title());
        let playing = self.media.entries().iter().any(|(id, info)| *id == tab && info.playing);
        Some(mini_player::bar(&title, playing, colors, cx, move |view, action, window, cx| {
            match action {
                MiniAction::Toggle => view.media_control(tab, MediaControl::Toggle, cx),
                MiniAction::ShowTab => view.select_tab(tab, window, cx),
                MiniAction::Close => {
                    let commands = view
                        .tabs
                        .iter()
                        .find(|candidate| candidate.id == tab)
                        .and_then(|candidate| candidate.connection.as_ref())
                        .map(|connection| connection.commands.clone());
                    if let Some(commands) = commands {
                        cx.spawn(async move |_, _| {
                            let _ = media_center::evaluate(&commands, mini_player::EXIT_SCRIPT.to_owned()).await;
                        })
                        .detach();
                    }
                    view.mini.forget(tab);
                    cx.notify();
                }
            }
        }))
    }
}
