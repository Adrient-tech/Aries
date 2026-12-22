//! Password manager in the window: the "Save password?" bar, the fill
//! dropdown under a focused field, and the passkey prompt.
//!
//! The page-side scripts (`engine/script/aries-renderer-v8/src/
//! context_bootstrap/credentials/*.js`) only report what happens in a form.
//! This file reads those reports (`TabPasswords::events`), decides what to
//! offer with the vault (`page_commands/passwords.rs`), draws the prompts as
//! window UI (page scripts cannot see or click them), and, after the user
//! chose, builds the one script that fills the page. Saved secrets reach the
//! page only in that script and only for the site the login belongs to.
//!
//! The `impl BrowserWindow` block at the end is the glue. It needs two fields
//! on `BrowserWindow` (`passwords`, `password_ui`) and three calls from
//! `browser.rs` (start the poll in `new`, report state changes from
//! `receive_state`, draw `password_view` in `render`).

use gpui::{App, ClickEvent, Context, FontWeight, SharedString, Window, div, prelude::*, px};
use serde_json::{Value, json};

use aries_passwords::generator::{self, GeneratorOptions};
use aries_passwords::store::SaveDecision;
use aries_passwords::{Address, Card};

use crate::{
    icons::Icon,
    page_commands::passwords as vault,
    palette::{Palette, text},
    ui::{chip, heading, menu_item, menu_panel, separator},
};

const FORM_AGENT_JS: &str =
    include_str!("../../../../engine/script/aries-renderer-v8/src/context_bootstrap/credentials/form_agent.js");
const CREDENTIALS_SHIM_JS: &str =
    include_str!("../../../../engine/script/aries-renderer-v8/src/context_bootstrap/credentials/credentials_shim.js");

/// A click handler, boxed so one function can take many of them.
pub type Listener = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

// ---- what the prompts are about ---------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    Login,
    SignUp,
    Change,
}

/// "Save password for example.com?"
#[derive(Clone, Debug)]
pub struct SavePrompt {
    pub page_url: String,
    pub host: String,
    pub username: String,
    pub password: String,
    pub kind: SaveKind,
    /// Set when the site and user are saved already with another password.
    pub update_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Username,
    Password,
    NewPassword,
    Address,
    Card,
}

#[derive(Clone, Debug)]
pub enum SuggestItem {
    Login { id: String, label: String },
    /// Offer a generated password (sign-up and change forms).
    Generate,
    Address { id: String, label: String, detail: String },
    Card { id: String, label: String, detail: String },
}

/// The dropdown under a focused field. `rect` is the field in page pixels.
#[derive(Clone, Debug)]
pub struct SuggestPrompt {
    pub page_url: String,
    pub form_id: i64,
    pub field: Field,
    pub items: Vec<SuggestItem>,
    pub rect: (f32, f32, f32, f32),
}

impl SuggestPrompt {
    /// `(left, top, width)` of the dropdown inside the page area, scaled by
    /// the tab's zoom. The caller adds the page area's own offset.
    pub fn anchor(&self, zoom: f32) -> (f32, f32, f32) {
        let (x, y, width, height) = self.rect;
        (x * zoom, (y + height) * zoom + 4., (width * zoom).max(260.))
    }
}

/// A page asking for a passkey (`navigator.credentials.create/get`).
#[derive(Clone, Debug)]
pub struct CredentialRequest {
    pub id: u64,
    /// "create" or "get".
    pub op: String,
    pub page_url: String,
    pub rp_id: String,
    pub rp_name: String,
    pub user_name: String,
    /// The page's request, as the shim sent it.
    pub request: Value,
    /// For "get": the Aries passkeys that fit, as (credential id, label).
    pub passkeys: Vec<(String, String)>,
    pub usb_available: bool,
}

#[derive(Clone, Debug)]
pub enum CredentialChoice {
    /// Aries' own passkey. For "get" it names the passkey to use.
    Platform { credential_id: Option<String> },
    /// A USB security key; `pin` when the key has one.
    Usb { pin: Option<String> },
    Cancel,
}

/// What the window should do after reading page events.
#[derive(Clone, Debug)]
pub enum PromptEvent {
    Save(SavePrompt),
    Suggest(SuggestPrompt),
    HideSuggest,
    Credential(CredentialRequest),
    /// The page gave up on request `id`; close its prompt.
    CredentialCancelled(u64),
    /// Run this script in the page right away (a request that failed early).
    Script(String),
}

/// The prompt that is open. The window keeps at most one.
#[derive(Clone, Debug)]
pub enum PasswordUi {
    Save(SavePrompt),
    Suggest(SuggestPrompt),
    Credential(CredentialRequest),
}

// ---- per-tab agent ------------------------------------------------------------

/// The page agent of one tab.
#[derive(Clone)]
pub struct TabPasswords {
    nonce: String,
    injected: bool,
}

impl Default for TabPasswords {
    fn default() -> Self {
        Self::new()
    }
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

impl TabPasswords {
    pub fn new() -> Self {
        Self { nonce: aries_passwords::records::new_nonce(), injected: false }
    }

    /// Call when the tab starts a new document: the agent has to be put in again.
    pub fn reset(&mut self) {
        self.injected = false;
    }

    /// The script that installs the agent, once per document, only on web pages.
    /// Run it with `TabCommand::Evaluate` after the page finished loading.
    pub fn inject_script(&mut self, url: &str) -> Option<String> {
        if self.injected || !is_web(url) {
            return None;
        }
        self.injected = true;
        Some(format!("{FORM_AGENT_JS}\n{CREDENTIALS_SHIM_JS}").replace("__NONCE__", &self.nonce))
    }

    /// Reads the events queued by the agent. The answer is `null` when the
    /// agent is not there (the page replaced its document).
    pub fn poll_script(&self) -> String {
        format!(
            "(()=>{{const h=window[\"__ariesPw_{}\"];return h?h.poll():null}})()",
            self.nonce
        )
    }

    fn call(&self, method: &str, args: &Value) -> String {
        format!(
            "(()=>{{const h=window[\"__ariesPw_{n}\"];return h?h.{method}({args}):0}})()",
            n = self.nonce
        )
    }

    /// The script that delivers the outcome of a credential request.
    pub fn respond_script(&self, id: u64, outcome: Result<Value, String>) -> String {
        let (ok, payload) = match outcome {
            Ok(value) => (true, value),
            Err(message) => (false, Value::String(message)),
        };
        format!(
            "(()=>{{const h=window[\"__ariesPw_{n}\"];return h&&h.resolveRequest?h.resolveRequest({id},{ok},{payload}):false}})()",
            n = self.nonce
        )
    }

    /// Turns the agent's events into prompts. `page_url` is the tab's real
    /// address (never the page's own claim).
    pub fn events(&mut self, page_url: &str, polled: &Value) -> Vec<PromptEvent> {
        let Some(list) = polled.as_array() else {
            if polled.is_null() {
                self.injected = false;
            }
            return Vec::new();
        };
        let mut out = Vec::new();
        for event in list {
            match event.get("type").and_then(Value::as_str) {
                Some("submit") => out.extend(save_prompt(page_url, event).map(PromptEvent::Save)),
                Some("focus") => match suggest_prompt(page_url, event) {
                    Some(prompt) => out.push(PromptEvent::Suggest(prompt)),
                    None => out.push(PromptEvent::HideSuggest),
                },
                Some("blur") => out.push(PromptEvent::HideSuggest),
                Some("credential-request") => out.push(self.credential_event(page_url, event)),
                Some("credential-cancel") => {
                    if let Some(id) = event.get("id").and_then(Value::as_u64) {
                        out.push(PromptEvent::CredentialCancelled(id));
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn credential_event(&self, page_url: &str, event: &Value) -> PromptEvent {
        let id = event.get("id").and_then(Value::as_u64).unwrap_or(0);
        let op = event.get("op").and_then(Value::as_str).unwrap_or("").to_owned();
        // Rejects early when the page may not use this relying party.
        let candidates = vault::passkey_candidates(page_url, event);
        let candidates = match candidates {
            Ok(value) => value,
            Err(error) => return PromptEvent::Script(self.respond_script(id, Err(error))),
        };
        let rp_id = candidates.get("rpId").and_then(Value::as_str).unwrap_or("").to_owned();
        let passkeys = candidates
            .get("passkeys")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|p| {
                        let id = p.get("id")?.as_str()?.to_owned();
                        let user = p.get("user_name").and_then(Value::as_str).unwrap_or("");
                        let display = p.get("display_name").and_then(Value::as_str).unwrap_or("");
                        let label = if !user.is_empty() { user } else { display };
                        Some((id, label.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let usb_available = candidates.get("usbAvailable").and_then(Value::as_bool).unwrap_or(false);
        PromptEvent::Credential(CredentialRequest {
            id,
            op,
            page_url: page_url.to_owned(),
            rp_id,
            rp_name: event.get("rpName").and_then(Value::as_str).unwrap_or("").to_owned(),
            user_name: event.get("userName").and_then(Value::as_str).unwrap_or("").to_owned(),
            request: event.clone(),
            passkeys,
            usb_available,
        })
    }

    // ---- after the user chose ------------------------------------------------------

    /// The fill script for a chosen dropdown row.
    pub fn pick(&self, prompt: &SuggestPrompt, index: usize) -> Result<String, String> {
        let item = prompt.items.get(index).ok_or("no such suggestion")?;
        let store = vault::store()?;
        match item {
            SuggestItem::Login { id, .. } => {
                let (username, password) = store
                    .login_for_fill(id, &prompt.page_url)
                    .map_err(|e| e.to_string())?;
                // Only the field the user focused is a password field when the
                // page asks for the password alone (second step of a login).
                Ok(self.call(
                    "fill",
                    &json!({ "formId": prompt.form_id, "username": username, "password": password }),
                ))
            }
            SuggestItem::Generate => {
                let password = generator::generate(&GeneratorOptions::default()).map_err(|e| e.to_string())?;
                Ok(self.call("fillNew", &json!({ "formId": prompt.form_id, "password": password })))
            }
            SuggestItem::Address { id, .. } => {
                let address = store.address_for_fill(id).map_err(|e| e.to_string())?;
                Ok(self.call(
                    "fillForm",
                    &json!({ "formId": prompt.form_id, "kind": "address", "values": address_values(&address) }),
                ))
            }
            SuggestItem::Card { id, .. } => {
                let card = store.card_for_fill(id).map_err(|e| e.to_string())?;
                Ok(self.call(
                    "fillForm",
                    &json!({ "formId": prompt.form_id, "kind": "card", "values": card_values(&card) }),
                ))
            }
        }
    }

    /// Runs the passkey request the user agreed to and returns the script that
    /// answers the page. **Blocking** (a USB key waits for a touch): call it
    /// from a background task, then evaluate the script on the UI side.
    pub fn complete_credential(&self, request: &CredentialRequest, choice: CredentialChoice) -> String {
        let mut body = request.request.clone();
        let outcome = match choice {
            CredentialChoice::Cancel => Err("NotAllowedError: The user cancelled the request.".to_owned()),
            CredentialChoice::Platform { credential_id } => {
                body["authenticator"] = json!("platform");
                if let Some(id) = credential_id {
                    body["credentialId"] = json!(id);
                }
                run_credential(request, &body)
            }
            CredentialChoice::Usb { pin } => {
                body["authenticator"] = json!("usb");
                if let Some(pin) = pin {
                    body["pin"] = json!(pin);
                }
                run_credential(request, &body)
            }
        };
        // The "get" answer tells the shim which kind of authenticator signed.
        let outcome = outcome.map(|mut value| {
            if request.op == "get" {
                value["usb"] = json!(body.get("authenticator").and_then(Value::as_str) == Some("usb"));
            }
            value
        });
        self.respond_script(request.id, outcome)
    }
}

fn run_credential(request: &CredentialRequest, body: &Value) -> Result<Value, String> {
    if request.op == "create" {
        vault::passkey_create(&request.page_url, body)
    } else {
        vault::passkey_get(&request.page_url, body)
    }
}

// ---- save prompt ------------------------------------------------------------------

fn save_prompt(page_url: &str, event: &Value) -> Option<SavePrompt> {
    let text = |name: &str| event.get(name).and_then(Value::as_str).unwrap_or("").to_owned();
    let (username, password) = (text("username"), text("password"));
    let store = vault::store().ok()?;
    let update_id = match store.decide_save(page_url, &username, &password) {
        SaveDecision::Skip => return None,
        SaveDecision::New => None,
        SaveDecision::Update(id) => Some(id),
    };
    let kind = match event.get("kind").and_then(Value::as_str) {
        Some("signup") => SaveKind::SignUp,
        Some("change") => SaveKind::Change,
        _ => SaveKind::Login,
    };
    Some(SavePrompt {
        page_url: page_url.to_owned(),
        host: aries_passwords::origin::host_of(page_url).unwrap_or_default(),
        username,
        password,
        kind,
        update_id,
    })
}

/// "Save" / "Update" was pressed.
pub fn accept_save(prompt: &SavePrompt) -> Result<(), String> {
    let store = vault::store()?;
    match &prompt.update_id {
        Some(id) => store
            .update_login(id, None, Some(&prompt.password), None)
            .map_err(|e| e.to_string()),
        None => store
            .save_login(&prompt.page_url, &prompt.username, &prompt.password, "")
            .map(|_| ())
            .map_err(|e| e.to_string()),
    }
}

/// "Never for this site" was pressed.
pub fn never_save(prompt: &SavePrompt) -> Result<(), String> {
    vault::store()?
        .never_save(&prompt.page_url, true)
        .map_err(|e| e.to_string())
}

// ---- dropdown contents --------------------------------------------------------------

fn suggest_prompt(page_url: &str, event: &Value) -> Option<SuggestPrompt> {
    let field_name = event.get("field").and_then(Value::as_str)?;
    let field = match field_name {
        "username" => Field::Username,
        "password" => Field::Password,
        "newPassword" => Field::NewPassword,
        name if name.starts_with("address:") => Field::Address,
        name if name.starts_with("card:") => Field::Card,
        _ => return None,
    };
    let store = vault::store().ok()?;
    let settings = store.settings();
    let mut items = Vec::new();
    match field {
        Field::Username | Field::Password if settings.offer_fill => {
            for login in store.logins_for_page(page_url).into_iter().take(6) {
                let label = if login.username.is_empty() { "(no user name)".to_owned() } else { login.username };
                items.push(SuggestItem::Login { id: login.id, label });
            }
        }
        Field::NewPassword if settings.offer_save => items.push(SuggestItem::Generate),
        Field::Address if settings.autofill_addresses => {
            for address in store.list_addresses().into_iter().take(6) {
                let label = if address.label.is_empty() { address.name.clone() } else { address.label.clone() };
                items.push(SuggestItem::Address { id: address.id, label, detail: address.street });
            }
        }
        Field::Card if settings.autofill_cards => {
            for card in store.list_cards().into_iter().take(6) {
                let label = if card.nickname.is_empty() { card.brand.clone() } else { card.nickname.clone() };
                items.push(SuggestItem::Card { id: card.id, label, detail: format!("•••• {}", card.last4) });
            }
        }
        _ => {}
    }
    if items.is_empty() {
        return None;
    }
    let rect = event.get("rect")?;
    let n = |name: &str| rect.get(name).and_then(Value::as_f64).unwrap_or(0.) as f32;
    Some(SuggestPrompt {
        page_url: page_url.to_owned(),
        form_id: event.get("formId").and_then(Value::as_i64).unwrap_or(-1),
        field,
        items,
        rect: (n("x"), n("y"), n("width"), n("height")),
    })
}

/// Autocomplete token -> value for an address.
fn address_values(address: &Address) -> Value {
    let (given, family) = match address.name.trim().split_once(' ') {
        Some((first, rest)) => (first.to_owned(), rest.trim().to_owned()),
        None => (address.name.trim().to_owned(), String::new()),
    };
    json!({
        "name": address.name,
        "given-name": given,
        "family-name": family,
        "organization": address.organization,
        "street-address": address.street,
        "address-line1": address.street,
        "address-level2": address.city,
        "address-level1": address.state,
        "postal-code": address.postal_code,
        "country": address.country,
        "tel": address.phone,
        "email": address.email,
    })
}

/// Autocomplete token -> value for a card. The security code is never stored.
fn card_values(card: &Card) -> Value {
    json!({
        "cc-number": card.number,
        "cc-name": card.name_on_card,
        "cc-exp-month": format!("{:02}", card.exp_month),
        "cc-exp-year": card.exp_year.to_string(),
    })
}

// ---- drawing --------------------------------------------------------------------------

/// The bar under the toolbar: "Save password for example.com?". The caller
/// positions it (top/right) like the other floating sheets.
pub fn save_bar(
    prompt: &SavePrompt,
    colors: Palette,
    on_save: Listener,
    on_never: Listener,
    on_dismiss: Listener,
) -> gpui::AnyElement {
    let title = match (prompt.kind, prompt.update_id.is_some()) {
        (_, true) | (SaveKind::Change, _) => format!("Update password for {}?", prompt.host),
        _ => format!("Save password for {}?", prompt.host),
    };
    let user = if prompt.username.is_empty() { "(no user name)".to_owned() } else { prompt.username.clone() };
    menu_panel("password-save", colors)
        .top(px(84.))
        .right(px(8.))
        .w(px(340.))
        .p(px(14.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(div().text_size(px(text::LABEL)).text_color(colors.label).child(user))
        .child(div().text_size(px(text::LABEL)).text_color(colors.faint).child("••••••••••"))
        .child(
            div()
                .flex()
                .gap(px(6.))
                .child(chip("password-save-yes", if prompt.update_id.is_some() { "Update" } else { "Save" }, true, colors).on_click(on_save))
                .child(chip("password-save-never", "Never for this site", false, colors).on_click(on_never))
                .child(chip("password-save-no", "Not now", false, colors).on_click(on_dismiss)),
        )
        .into_any_element()
}

/// The dropdown under a focused field. `left`/`top`/`width` are window pixels
/// (page area offset + [`SuggestPrompt::anchor`]). `pick(i)` makes the click
/// handler for row `i`.
pub fn suggestion_list(
    prompt: &SuggestPrompt,
    left: f32,
    top: f32,
    width: f32,
    colors: Palette,
    pick: impl Fn(usize) -> Listener,
) -> gpui::AnyElement {
    let mut panel = menu_panel("password-suggest", colors).left(px(left)).top(px(top)).w(px(width));
    for (index, item) in prompt.items.iter().enumerate() {
        let (icon, label) = match item {
            SuggestItem::Login { label, .. } => (Icon::Lock, label.clone()),
            SuggestItem::Generate => (Icon::Sparkles, "Suggest strong password".to_owned()),
            SuggestItem::Address { label, detail, .. } => (Icon::Home, join_label(label, detail)),
            SuggestItem::Card { label, detail, .. } => (Icon::Shield, join_label(label, detail)),
        };
        panel = panel.child(
            menu_item(("password-suggest-row", index), Some(icon), SharedString::from(label), None, colors)
                .on_click(pick(index)),
        );
    }
    panel.into_any_element()
}

fn join_label(label: &str, detail: &str) -> String {
    if detail.is_empty() { label.to_owned() } else { format!("{label}  ·  {detail}") }
}

/// The passkey prompt. For "create" it asks to make a passkey; for "get" it
/// lists the Aries passkeys. `platform(i)` is the handler for passkey `i`
/// (for "create", `platform(0)` makes the passkey). `usb` and `cancel` are the
/// other buttons; `usb` is shown only when a security key is plugged in.
pub fn credential_bar(
    request: &CredentialRequest,
    colors: Palette,
    platform: impl Fn(usize) -> Listener,
    usb: Listener,
    cancel: Listener,
) -> gpui::AnyElement {
    let site = if request.rp_name.is_empty() || request.rp_name == request.rp_id {
        request.rp_id.clone()
    } else {
        format!("{} ({})", request.rp_name, request.rp_id)
    };
    let mut panel = menu_panel("passkey-prompt", colors)
        .top(px(84.))
        .right(px(8.))
        .w(px(360.))
        .p(px(14.))
        .flex()
        .flex_col()
        .gap(px(8.));
    if request.op == "create" {
        let who = if request.user_name.is_empty() { String::new() } else { format!(" for {}", request.user_name) };
        panel = panel
            .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("Create a passkey{who}?")))
            .child(div().text_size(px(text::LABEL)).text_color(colors.label).child(site))
            .child(
                chip("passkey-create", "Create in Aries", true, colors).on_click(platform(0)),
            );
    } else {
        panel = panel
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Sign in with a passkey"))
            .child(div().text_size(px(text::LABEL)).text_color(colors.label).child(site));
        if request.passkeys.is_empty() {
            panel = panel.child(
                div().text_size(px(text::LABEL)).text_color(colors.faint).child("No Aries passkey for this site."),
            );
        }
        for (index, (_, label)) in request.passkeys.iter().enumerate() {
            let label = if label.is_empty() { "Passkey".to_owned() } else { label.clone() };
            panel = panel.child(menu_item(("passkey-row", index), Some(Icon::Lock), SharedString::from(label), None, colors).on_click(platform(index)));
        }
    }
    if request.usb_available {
        panel = panel.child(separator(colors)).child(heading("Security key", colors)).child(
            chip("passkey-usb", "Use security key", false, colors).on_click(usb),
        );
    }
    panel
        .child(chip("passkey-cancel", "Cancel", false, colors).on_click(cancel))
        .into_any_element()
}

// ---- window glue ------------------------------------------------------------------------
//
// Needs in `BrowserWindow` (browser.rs):
//   passwords: std::collections::HashMap<TabId, password_prompt::TabPasswords>,
//   password_ui: Option<password_prompt::PasswordUi>,

use super::{BrowserWindow, TabId};
use crate::host::TabCommand;

/// How often the active tab's agent is asked for events.
const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(350);
/// Top of the page area in window pixels (tab strip + toolbar), the same
/// offset the toolbar popups use.
const PAGE_TOP: f32 = 84.;

type Reply = tokio::sync::oneshot::Receiver<Result<Value, String>>;

impl BrowserWindow {
    fn password_tab_url(&self, id: TabId) -> Option<String> {
        let tab = self.tabs.iter().find(|tab| tab.id == id)?;
        tab.state.navigation.as_ref().map(|nav| nav.url.as_str().to_owned())
    }

    /// Runs `script` in tab `id`; the answer arrives on the returned channel.
    fn password_eval(&self, id: TabId, script: String) -> Option<Reply> {
        let tab = self.tabs.iter().find(|tab| tab.id == id)?;
        let connection = tab.connection.as_ref()?;
        let (reply, answer) = tokio::sync::oneshot::channel();
        connection.commands.send(TabCommand::Evaluate { script, reply }).ok()?;
        Some(answer)
    }

    /// Puts the agent into tab `id` when its page is a loaded web page.
    fn password_inject(&mut self, id: TabId) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else { return };
        if tab.state.loading || tab.connection.is_none() {
            return;
        }
        let Some(url) = self.password_tab_url(id) else { return };
        let script = self.passwords.entry(id).or_default().inject_script(&url);
        if let Some(script) = script {
            // The answer of the install script is not needed.
            let _ = self.password_eval(id, script);
        }
    }

    /// Hook: call from `receive_state` after `tab.state = state`.
    pub(super) fn password_state_changed(&mut self, id: TabId, document_changed: bool, cx: &mut Context<Self>) {
        if document_changed {
            self.passwords.entry(id).or_default().reset();
            if id == self.active && matches!(self.password_ui, Some(PasswordUi::Suggest(_))) {
                self.password_ui = None;
                cx.notify();
            }
        }
        self.password_inject(id);
    }

    /// Hook: call once from `BrowserWindow::new` (next to the other poll loops).
    pub(super) fn start_password_poll(window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(POLL_EVERY).await;
                let asked = cx.update(|_, cx| view.update(cx, |browser, _| browser.password_poll()));
                let request = match asked {
                    Ok(Ok(request)) => request,
                    _ => break,
                };
                let Some((id, url, answer)) = request else { continue };
                let Ok(Ok(value)) = answer.await else { continue };
                let done = cx.update(|window, cx| {
                    view.update(cx, |browser, cx| browser.password_events(id, &url, &value, window, cx))
                });
                if done.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn password_poll(&mut self) -> Option<(TabId, String, Reply)> {
        let id = self.active;
        let url = self.password_tab_url(id)?;
        if !is_web(&url) {
            return None;
        }
        let script = self.passwords.entry(id).or_default().poll_script();
        let answer = self.password_eval(id, script)?;
        Some((id, url, answer))
    }

    fn password_events(&mut self, id: TabId, url: &str, value: &Value, window: &mut Window, cx: &mut Context<Self>) {
        // Ignore answers from a page the tab has left since the poll.
        if self.password_tab_url(id).as_deref() != Some(url) {
            return;
        }
        let events = self.passwords.entry(id).or_default().events(url, value);
        if value.is_null() {
            self.password_inject(id);
        }
        for event in events {
            match event {
                PromptEvent::Save(prompt) => self.password_ui = Some(PasswordUi::Save(prompt)),
                PromptEvent::Suggest(prompt) if id == self.active => {
                    if !matches!(self.password_ui, Some(PasswordUi::Save(_) | PasswordUi::Credential(_))) {
                        self.password_ui = Some(PasswordUi::Suggest(prompt));
                    }
                }
                PromptEvent::Suggest(_) => {}
                PromptEvent::HideSuggest => {
                    if matches!(self.password_ui, Some(PasswordUi::Suggest(_))) {
                        // Let a click on a dropdown row land before it closes.
                        let view = cx.entity().downgrade();
                        cx.spawn_in(window, async move |_, cx| {
                            cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                            let _ = cx.update(|_, cx| {
                                view.update(cx, |browser, cx| {
                                    if matches!(browser.password_ui, Some(PasswordUi::Suggest(_))) {
                                        browser.password_ui = None;
                                        cx.notify();
                                    }
                                })
                            });
                        })
                        .detach();
                    }
                }
                PromptEvent::Credential(request) => self.password_ui = Some(PasswordUi::Credential(request)),
                PromptEvent::CredentialCancelled(request_id) => {
                    if matches!(&self.password_ui, Some(PasswordUi::Credential(r)) if r.id == request_id) {
                        self.password_ui = None;
                    }
                }
                PromptEvent::Script(script) => {
                    let _ = self.password_eval(id, script);
                }
            }
        }
        cx.notify();
    }

    fn password_close(&mut self, cx: &mut Context<Self>) {
        self.password_ui = None;
        cx.notify();
    }

    /// Fills the page with dropdown row `index`, if the tab is still on the
    /// site the dropdown was made for.
    fn password_pick(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(PasswordUi::Suggest(prompt)) = self.password_ui.take() else { return };
        let id = self.active;
        let same_site = self
            .password_tab_url(id)
            .and_then(|url| aries_passwords::origin::origin_of(&url))
            == aries_passwords::origin::origin_of(&prompt.page_url);
        if same_site
            && let Some(agent) = self.passwords.get(&id)
        {
            match agent.pick(&prompt, index) {
                Ok(script) => {
                    let _ = self.password_eval(id, script);
                }
                Err(error) => eprintln!("Aries passwords: {error}"),
            }
        }
        cx.notify();
    }

    /// Finishes the open passkey request with `choice` on a worker thread (a
    /// USB key waits for a touch), then answers the page.
    fn password_credential(&mut self, choice: CredentialChoice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(PasswordUi::Credential(request)) = self.password_ui.take() else { return };
        cx.notify();
        let id = self.active;
        let Some(agent) = self.passwords.get(&id).cloned() else { return };
        let task = cx.background_spawn(async move {
            let script = agent.complete_credential(&request, choice);
            (request.page_url, script)
        });
        cx.spawn_in(window, async move |view, cx| {
            let (page_url, script) = task.await;
            let _ = cx.update(|_, cx| {
                view.update(cx, |browser, _| {
                    // Only answer the document that asked.
                    if browser.password_tab_url(id).as_deref() == Some(page_url.as_str()) {
                        let _ = browser.password_eval(id, script);
                    }
                })
            });
        })
        .detach();
    }

    /// Hook: `.children(self.password_view(colors, window, cx))` in `render`,
    /// after `self.popup(colors, cx)`.
    pub(super) fn password_view(&self, colors: Palette, _window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let listener = |f: fn(&mut Self, &mut Window, &mut Context<Self>)| -> Listener {
            Box::new(cx.listener(move |view: &mut Self, _: &ClickEvent, window, cx| f(view, window, cx)))
        };
        match self.password_ui.as_ref()? {
            PasswordUi::Save(prompt) => Some(save_bar(
                prompt,
                colors,
                listener(|view, _, cx| {
                    if let Some(PasswordUi::Save(prompt)) = view.password_ui.take()
                        && let Err(error) = accept_save(&prompt)
                    {
                        eprintln!("Aries passwords: {error}");
                    }
                    cx.notify();
                }),
                listener(|view, _, cx| {
                    if let Some(PasswordUi::Save(prompt)) = view.password_ui.take()
                        && let Err(error) = never_save(&prompt)
                    {
                        eprintln!("Aries passwords: {error}");
                    }
                    cx.notify();
                }),
                listener(|view, _, cx| view.password_close(cx)),
            )),
            PasswordUi::Suggest(prompt) => {
                let zoom = self.current().map_or(1., |tab| tab.zoom as f32);
                let (left, top, width) = prompt.anchor(zoom);
                Some(suggestion_list(prompt, left, PAGE_TOP + top, width, colors, |index| {
                    Box::new(cx.listener(move |view: &mut Self, _: &ClickEvent, _, cx| view.password_pick(index, cx)))
                }))
            }
            PasswordUi::Credential(request) => {
                let ids: Vec<String> = request.passkeys.iter().map(|(id, _)| id.clone()).collect();
                let create = request.op == "create";
                Some(credential_bar(
                    request,
                    colors,
                    |index| {
                        let credential_id = if create { None } else { ids.get(index).cloned() };
                        Box::new(cx.listener(move |view: &mut Self, _: &ClickEvent, window, cx| {
                            let choice = CredentialChoice::Platform { credential_id: credential_id.clone() };
                            view.password_credential(choice, window, cx)
                        }))
                    },
                    Box::new(cx.listener(|view: &mut Self, _: &ClickEvent, window, cx| {
                        view.password_credential(CredentialChoice::Usb { pin: None }, window, cx)
                    })),
                    Box::new(cx.listener(|view: &mut Self, _: &ClickEvent, window, cx| {
                        view.password_credential(CredentialChoice::Cancel, window, cx)
                    })),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inject_once_and_only_on_web() {
        let mut tab = TabPasswords::new();
        assert!(tab.inject_script("aries://settings/").is_none());
        let script = tab.inject_script("https://example.com/").unwrap();
        assert!(!script.contains("__NONCE__"));
        assert!(tab.inject_script("https://example.com/").is_none());
        tab.reset();
        assert!(tab.inject_script("https://example.com/").is_some());
    }

    #[test]
    fn missing_agent_means_reinject() {
        let mut tab = TabPasswords::new();
        tab.inject_script("https://example.com/");
        assert!(tab.events("https://example.com/", &Value::Null).is_empty());
        assert!(tab.inject_script("https://example.com/").is_some());
    }

    #[test]
    fn values_split_names() {
        let address = Address { name: "Ann Lee Smith".into(), ..Default::default() };
        let values = address_values(&address);
        assert_eq!(values["given-name"], "Ann");
        assert_eq!(values["family-name"], "Lee Smith");
    }
}
