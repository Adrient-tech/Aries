//! Connects the AI panel (`ai_panel.rs`) to the Aries agent (`agent/aries-ai`).
//!
//! - The agent runs on one background thread ("aries-ai") with its own small
//!   tokio runtime, so chat traffic never blocks the window or the page.
//! - Page access goes through [`PageOp`]s: the window owns the tabs, so it
//!   answers them by sending `TabCommand::Evaluate` / `Navigate` to the
//!   active tab.
//! - Every page action asks first (`AiUpdate::Ask`), unless the user turned
//!   on auto mode in the panel.

use std::{
    cell::RefCell,
    collections::HashMap,
    future::Future,
    pin::Pin,
    rc::Rc,
    sync::{Arc, Mutex, OnceLock},
};

use aries_ai::{
    Ai, AiEvent, AiPaths, AiSettings, BoxFuture, CancelFlag, Conversation, PageHost, SendOptions,
    page::PageSnapshot,
};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::ai_panel::{AiBackend, AiRequest, AiUpdate, Approval, ModelInfo};

/// A request from the agent for the active tab. The window answers it.
pub enum PageOp {
    Evaluate {
        script: String,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Navigate {
        url: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// A request from the MCP server (`mcp_host.rs`) for any tab.
    Mcp(McpOp),
}

/// One tab as the MCP server sees it.
#[derive(Clone, Debug)]
pub struct McpTab {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub active: bool,
}

/// Work the MCP server asks of the window. The window answers on `reply`;
/// a dropped sender means the tab or the window is gone.
pub enum McpOp {
    Tabs { reply: oneshot::Sender<Vec<McpTab>> },
    NewTab { url: Option<String>, reply: oneshot::Sender<Option<u64>> },
    CloseTab { tab: u64, reply: oneshot::Sender<bool> },
    Activate { tab: u64, reply: oneshot::Sender<bool> },
    Navigate { tab: u64, url: String, reply: oneshot::Sender<bool> },
    Reload { tab: u64, reply: oneshot::Sender<bool> },
    History { tab: u64, delta: i64, reply: oneshot::Sender<bool> },
    Evaluate { tab: u64, script: String, reply: oneshot::Sender<Result<Value, String>> },
    /// A PNG screenshot of the tab (`TabCommand::Capture`).
    Capture { tab: u64, full_page: bool, reply: oneshot::Sender<Result<Vec<u8>, String>> },
    /// Attaches a DevTools inspector session to a tab (`TabCommand::Inspector`).
    InspectorAttach {
        tab: u64,
        session: String,
        sink: crate::host_inspector::Sink,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// Shows the question in the AI panel (Allow, Always allow, Deny).
    Ask { description: String, approval: Approval },
}

/// Sends a request to the window through the channel the AI panel uses.
pub fn send_mcp_op(op: McpOp) -> Result<(), String> {
    send_op(PageOp::Mcp(op))
}

type Job = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()>>> + Send>;
type ReplySlot = Arc<Mutex<Option<mpsc::UnboundedSender<AiUpdate>>>>;

pub struct Shared {
    pub ai: Arc<Ai>,
    jobs: std::sync::mpsc::Sender<Job>,
    /// Reply channel of the turn now running, for approval questions.
    current: ReplySlot,
}

static SHARED: OnceLock<Shared> = OnceLock::new();
/// Page work goes to the window that is in front; every window has its own receiver.
static PAGE_OPS: crate::routing::WindowRouter<PageOp> = crate::routing::WindowRouter::new();

fn send_op(op: PageOp) -> Result<(), String> {
    PAGE_OPS
        .send_active(op)
        .map_err(|_| "the browser window is closed".to_owned())
}

/// The window in front receives the page operations of the AI agent and the MCP server.
pub fn set_active_window(window: u64) {
    PAGE_OPS.set_active(window);
}

/// Releases a window's receiver when it closes.
pub fn release_window(window: u64) {
    PAGE_OPS.unregister(window);
}

fn settings_file() -> std::path::PathBuf {
    crate::settings::config_dir().join("ai.json")
}

fn load_settings() -> AiSettings {
    std::fs::read_to_string(settings_file())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|value| AiSettings::from_json(&value))
        .unwrap_or_default()
}

fn save_settings(settings: &AiSettings) {
    let path = settings_file();
    if let Ok(text) = serde_json::to_string_pretty(&settings.to_json()) {
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).is_ok() {
            let _ = std::fs::rename(temp, path);
        }
    }
}

#[allow(clippy::disallowed_methods)]
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The agent's view of the browser: page work goes to the window as
/// [`PageOp`]s, approvals go to the panel of the running turn.
struct ChannelHost {
    current: ReplySlot,
}

impl ChannelHost {
    async fn evaluate_value(&self, script: String) -> Result<Value, String> {
        let (reply, answer) = oneshot::channel();
        send_op(PageOp::Evaluate { script, reply })?;
        answer.await.map_err(|_| "no page is open".to_owned())?
    }
}

impl PageHost for ChannelHost {
    fn snapshot(&self) -> BoxFuture<'_, Result<PageSnapshot, String>> {
        Box::pin(async move {
            let value = self
                .evaluate_value(aries_ai::page::snapshot_script().to_owned())
                .await?;
            PageSnapshot::from_json(&value).ok_or_else(|| "could not read this page".to_owned())
        })
    }

    fn navigate(&self, url: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let (reply, answer) = oneshot::channel();
            send_op(PageOp::Navigate { url, reply })?;
            answer.await.map_err(|_| "no page is open".to_owned())?
        })
    }

    fn evaluate(&self, script: String) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(self.evaluate_value(script))
    }

    fn approve(&self, description: String) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let Some(panel) = lock(&self.current).clone() else {
                return false;
            };
            let (approval, answer) = Approval::new();
            if panel.send(AiUpdate::Ask(description, approval)).is_err() {
                return false;
            }
            answer.await.unwrap_or(false)
        })
    }
}

/// Starts the agent thread and registers the panel backend. Call once at
/// startup, before the first window opens.
pub fn install() {
    let current: ReplySlot = Arc::new(Mutex::new(None));
    let host = Arc::new(ChannelHost { current: current.clone() });
    let dir = crate::settings::config_dir();
    let ai = Arc::new(Ai::new(
        load_settings(),
        AiPaths {
            secrets_dir: dir.join("ai-keys"),
            notes_dir: dir.join("notes"),
            work_dir: dir.join("ai-work"),
        },
        host,
    ));
    let (jobs, job_receiver) = std::sync::mpsc::channel::<Job>();
    let started = std::thread::Builder::new()
        .name("aries-ai".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build()
            else {
                eprintln!("Aries AI: could not start its runtime");
                return;
            };
            let local = tokio::task::LocalSet::new();
            local.block_on(&runtime, async move {
                // Jobs arrive on a std channel; poll it without blocking the runtime.
                let (bridge, mut incoming) = mpsc::unbounded_channel::<Job>();
                std::thread::Builder::new()
                    .name("aries-ai-jobs".into())
                    .spawn(move || {
                        while let Ok(job) = job_receiver.recv() {
                            if bridge.send(job).is_err() {
                                break;
                            }
                        }
                    })
                    .ok();
                while let Some(job) = incoming.recv().await {
                    tokio::task::spawn_local(job());
                }
            });
        });
    if started.is_err() {
        eprintln!("Aries AI: could not start the agent thread");
        return;
    }
    let _ = SHARED.set(Shared { ai, jobs, current });
    crate::ai_panel::install_backend(|| Rc::new(Backend::default()));
}

/// The page requests for this window (AI panel and MCP work the window in
/// front answers). Each window registers once.
pub fn page_ops_for(window: u64) -> mpsc::UnboundedReceiver<PageOp> {
    PAGE_OPS.register(window)
}

#[derive(Default)]
struct Backend {
    conversation: Arc<tokio::sync::Mutex<Conversation>>,
    cancels: RefCell<HashMap<u64, CancelFlag>>,
}

impl AiBackend for Backend {
    fn models(&self) -> Vec<ModelInfo> {
        let Some(shared) = SHARED.get() else {
            return Vec::new();
        };
        let settings = shared.ai.settings();
        let mut out = Vec::new();
        for provider in &settings.providers {
            // Only providers that can be used now: a key is saved, or none is needed.
            if shared.ai.key_required(&provider.id) {
                continue;
            }
            let mut ids = vec![provider.default_model.clone()];
            for model in aries_ai::catalog::suggested_models(provider) {
                if !ids.contains(&model.id) {
                    ids.push(model.id);
                }
            }
            for id in ids.into_iter().filter(|id| !id.is_empty()) {
                out.push(ModelInfo {
                    label: format!("{} · {id}", provider.label),
                    id: format!("{}/{id}", provider.id),
                });
            }
        }
        // The model in use goes first so the picker opens on it.
        let active = format!("{}/{}", settings.active_provider, settings.active_model);
        if let Some(index) = out.iter().position(|model| model.id == active) {
            let model = out.remove(index);
            out.insert(0, model);
        }
        out
    }

    fn submit(&self, request: AiRequest, reply: mpsc::UnboundedSender<AiUpdate>) {
        let Some(shared) = SHARED.get() else {
            let _ = reply.send(AiUpdate::Failed("The Aries agent did not start.".into()));
            return;
        };
        // Model picked in the panel: "<provider>/<model>".
        if let Some(id) = request.model.as_deref() {
            choose_model(&shared.ai, id);
        }
        let cancel = CancelFlag::new();
        self.cancels.borrow_mut().insert(request.turn, cancel.clone());
        start_turn(
            shared,
            self.conversation.clone(),
            request.prompt,
            request.page.is_some(),
            request.history.is_empty(),
            reply,
            cancel,
        );
    }

    fn activity(&self) -> crate::ai_panel::Activity {
        let Some(shared) = SHARED.get() else {
            return crate::ai_panel::Activity::default();
        };
        let usage = shared.ai.usage().snapshot();
        let number = |item: &Value, key: &str| item.get(key).and_then(Value::as_u64).unwrap_or(0);
        let mut lines: Vec<String> = usage
            .get("rows")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .map(|row| {
                        format!(
                            "{}/{}: {} requests, ~{} in / ~{} out tokens, ~${:.4}",
                            row.get("provider").and_then(Value::as_str).unwrap_or(""),
                            row.get("model").and_then(Value::as_str).unwrap_or(""),
                            number(row, "requests"),
                            number(row, "input_tokens"),
                            number(row, "output_tokens"),
                            row.get("usd").and_then(Value::as_f64).unwrap_or(0.0),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(total) = usage.get("total").filter(|_| !lines.is_empty()) {
            lines.push(format!(
                "Total: {} requests, ~{} tokens, ~${:.4}",
                number(total, "requests"),
                number(total, "input_tokens") + number(total, "output_tokens"),
                total.get("usd").and_then(Value::as_f64).unwrap_or(0.0),
            ));
        }
        let audit = shared
            .ai
            .audit()
            .recent(100)
            .iter()
            .map(|entry| {
                let seconds = entry.get("at_ms").and_then(Value::as_u64).unwrap_or(0) / 1000 % 86_400;
                format!(
                    "{:02}:{:02} UTC  {}: {} [{}]",
                    seconds / 3600,
                    seconds / 60 % 60,
                    entry.get("tool").and_then(Value::as_str).unwrap_or(""),
                    entry.get("detail").and_then(Value::as_str).unwrap_or(""),
                    entry.get("outcome").and_then(Value::as_str).unwrap_or(""),
                )
            })
            .collect();
        crate::ai_panel::Activity { usage: lines, audit }
    }

    fn cancel(&self, turn: u64) {
        if let Some(cancel) = self.cancels.borrow_mut().remove(&turn) {
            cancel.cancel();
        }
    }
}

/// The agent service, for the page commands (Settings > AI).
pub fn ai() -> Option<Arc<Ai>> {
    SHARED.get().map(|shared| shared.ai.clone())
}

/// Saves the settings file after the person changed them.
pub fn persist_settings() {
    if let Some(shared) = SHARED.get() {
        save_settings(&shared.ai.settings());
    }
}

/// Makes `"<provider>/<model>"` the model in use.
pub fn choose_model(ai: &Ai, id: &str) {
    let Some((provider, model)) = id.split_once('/') else {
        return;
    };
    let mut settings = ai.settings();
    if settings.providers.iter().any(|p| p.id == provider)
        && (settings.active_provider != provider || settings.active_model != model)
    {
        settings.active_provider = provider.to_owned();
        settings.active_model = model.to_owned();
        if ai.update_settings(settings.clone()).is_ok() {
            save_settings(&settings);
        }
    }
}

type Future2<T> = Pin<Box<dyn Future<Output = T>>>;

/// Runs an async job on the agent thread and waits for its answer. For page
/// command threads, which have no async runtime of their own. `None` when
/// the agent is not running or the job took longer than `timeout`.
pub fn block_on_agent<T: Send + 'static>(
    timeout: std::time::Duration,
    job: impl FnOnce(Arc<Ai>) -> Future2<T> + Send + 'static,
) -> Option<T> {
    let shared = SHARED.get()?;
    let (answer, receiver) = std::sync::mpsc::channel();
    let ai = shared.ai.clone();
    let wrapped: Job = Box::new(move || {
        Box::pin(async move {
            let _ = answer.send(job(ai).await);
        })
    });
    shared.jobs.send(wrapped).ok()?;
    receiver.recv_timeout(timeout).ok()
}

/// Starts one chat turn on the agent thread, sending [`AiUpdate`]s on `reply`.
/// Used by the panel and by page assist.
pub fn start_turn(
    shared_or_none: &Shared,
    conversation: Arc<tokio::sync::Mutex<Conversation>>,
    prompt: String,
    include_page: bool,
    new_chat: bool,
    reply: mpsc::UnboundedSender<AiUpdate>,
    cancel: CancelFlag,
) {
    let shared = shared_or_none;
    if shared.ai.key_required(&shared.ai.settings().active_provider) {
        let _ = reply.send(AiUpdate::Failed(
            "No API key for this provider. Add one in Settings > AI (or set ARIES_AI_KEY_OPENAI / ARIES_AI_KEY_ANTHROPIC), or pick a local model."
                .into(),
        ));
        return;
    }
    *lock(&shared.current) = Some(reply.clone());
    let ai = shared.ai.clone();
    let options = SendOptions {
        include_page,
        allow_actions: include_page && ai.settings().page_actions_enabled,
    };
    let job: Job = Box::new(move || {
        Box::pin(async move {
            let mut conversation = conversation.lock().await;
            if new_chat {
                conversation.clear();
            }
            let (events, mut incoming) = mpsc::unbounded_channel();
            let forward_reply = reply.clone();
            let forward = tokio::task::spawn_local(async move {
                while let Some(event) = incoming.recv().await {
                    let update = match event {
                        AiEvent::Text(text) => AiUpdate::Delta(text),
                        AiEvent::ToolStarted(what) => AiUpdate::Status(what),
                        AiEvent::ToolFinished { summary, .. } => AiUpdate::Status(summary),
                        AiEvent::Done => AiUpdate::Done,
                    };
                    let _ = forward_reply.send(update);
                }
            });
            let result = ai.send(&mut conversation, &prompt, options, &events, &cancel).await;
            drop(events);
            let _ = forward.await;
            if let Err(error) = result {
                if !cancel.is_cancelled() {
                    let _ = reply.send(AiUpdate::Failed(error.to_string()));
                }
            }
        })
    });
    if shared.jobs.send(job).is_err() {
        eprintln!("Aries AI: the agent thread stopped");
    }
}

/// Shared handle for [`start_turn`].
pub fn shared_handle() -> Option<&'static Shared> {
    SHARED.get()
}

/// Runs a script in the active tab and returns its JSON result. For page
/// command threads; fails after `timeout` or when no window answers.
pub fn evaluate_active(script: &str, timeout: std::time::Duration) -> Result<Value, String> {
    let (reply, answer) = oneshot::channel();
    send_op(PageOp::Evaluate { script: script.to_owned(), reply })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("no page is open".to_owned()),
            Err(_) => Err("the page did not answer".to_owned()),
        }
    })
}
