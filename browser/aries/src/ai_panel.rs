//! The AI agent panel on the right side of the window.
//!
//! This file is the UI shell only: a chat list, an input box, a model picker
//! and a chip for the current page. The agent itself plugs in through the
//! [`AiBackend`] trait below. Task T7 implements it and hands a factory to
//! [`install_backend`] once, before the first window opens; until then the
//! panel says plainly that no agent is connected.
//!
//! How a turn flows:
//! 1. The user presses Enter. The panel builds an [`AiRequest`] (prompt,
//!    chosen model, the chat so far, and the page the user is looking at when
//!    the page chip is on) and calls [`AiBackend::submit`] with a channel.
//! 2. The backend sends [`AiUpdate`]s on that channel from any thread: text
//!    deltas, status lines, then `Done` or `Failed`.
//! 3. [`AiBackend::cancel`] is called when the user presses Stop or starts a
//!    new chat during a turn.
//!
//! Layout follows the upstream UI's assistant bar (features/assist, features/work):
//! float-sheet header, soft plates, a composer plate with a lit send button.

use std::{ops::Range, rc::Rc, sync::OnceLock};

use gpui::{
    Bounds, CaretPosition, ClipboardItem, ContentMask, Context, ElementInputHandler,
    EntityInputHandler, Entity, EventEmitter, FocusHandle, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, PaintQuad, Pixels, Point, ScrollHandle, ShapedLine,
    SharedString, Subscription, TextAlign, TextRun, UTF16Selection, Window, canvas, div, point,
    prelude::*, px, rgb_to_hsla, size,
};
use tokio::sync::mpsc;
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    address::{utf8_range, utf16_range},
    icons::{Icon, glyph, sized},
    palette::{Palette, radius, text},
    ui::{self, icon_button, menu_item, menu_panel, pop_in},
};

/// A model the user can pick in the panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfo {
    /// Stable id the backend understands.
    pub id: String,
    /// Name shown in the picker.
    pub label: String,
}

/// The page the user is looking at, offered to the agent as context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageContext {
    pub url: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageState {
    Done,
    /// The backend is still sending this reply.
    Streaming,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub role: Role,
    pub text: String,
    pub state: MessageState,
}

/// One user turn handed to the backend.
#[derive(Clone, Debug)]
pub struct AiRequest {
    /// Increases with every turn of this panel; use it with [`AiBackend::cancel`].
    pub turn: u64,
    /// The text the user typed.
    pub prompt: String,
    /// Id from [`AiBackend::models`], or `None` when the backend lists none.
    pub model: Option<String>,
    /// The active tab, when the page chip is switched on.
    pub page: Option<PageContext>,
    /// Earlier finished messages of this chat, oldest first (not including `prompt`).
    pub history: Vec<ChatMessage>,
}

/// What a backend sends back while it works on a turn.
#[derive(Clone, Debug)]
pub enum AiUpdate {
    /// More text for the reply being written.
    Delta(String),
    /// Replaces the whole reply text so far.
    Replace(String),
    /// A short progress line shown under the reply ("Reading the page...").
    Status(String),
    /// The reply is complete.
    Done,
    /// The turn failed; the text is shown to the user.
    Failed(String),
    /// The agent wants to act on the page (click, type, go to a site). The
    /// panel shows the description with Allow and Deny.
    Ask(String, Approval),
}

/// The answer slot for an [`AiUpdate::Ask`]. Dropping it unanswered means Deny.
#[derive(Clone)]
pub struct Approval(std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<bool>>>>);

impl Approval {
    pub fn new() -> (Self, tokio::sync::oneshot::Receiver<bool>) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        (Self(std::sync::Arc::new(std::sync::Mutex::new(Some(sender)))), receiver)
    }

    pub fn answer(&self, allowed: bool) {
        #[allow(clippy::disallowed_methods)]
        let sender = self.0.lock().ok().and_then(|mut slot| slot.take());
        if let Some(sender) = sender {
            let _ = sender.send(allowed);
        }
    }
}

impl std::fmt::Debug for Approval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Approval")
    }
}

/// Implemented by the agent (task T7). All methods are called on the UI
/// thread, so they must return quickly and do real work elsewhere.
pub trait AiBackend {
    /// Models to offer in the picker. May be empty.
    fn models(&self) -> Vec<ModelInfo>;
    /// Starts a turn. Send [`AiUpdate`]s on `reply`; dropping it ends the turn.
    fn submit(&self, request: AiRequest, reply: mpsc::UnboundedSender<AiUpdate>);
    /// The user stopped the turn.
    fn cancel(&self, turn: u64);
    /// Usage totals and the audit log, for the Activity view.
    fn activity(&self) -> Activity {
        Activity::default()
    }
}

type BackendFactory = fn() -> Rc<dyn AiBackend>;

static FACTORY: OnceLock<BackendFactory> = OnceLock::new();

/// Registers the agent. Call once at startup, before any window opens. The
/// factory runs on the UI thread for every new browser window.
pub fn install_backend(factory: BackendFactory) {
    let _ = FACTORY.set(factory);
}

/// Sent by the panel to the window that hosts it.
pub enum AiPanelEvent {
    /// The user pressed the close button.
    Close,
}

pub struct AiPanel {
    backend: Option<Rc<dyn AiBackend>>,
    models: Vec<ModelInfo>,
    model: Option<String>,
    messages: Vec<ChatMessage>,
    status: Option<String>,
    page: Option<PageContext>,
    use_page: bool,
    picker_open: bool,
    turn: u64,
    busy: bool,
    /// A page action waiting for Allow or Deny.
    asking: Option<(String, Approval)>,
    input: Entity<Composer>,
    /// The Activity view (usage and audit log) is open instead of the chat.
    show_activity: bool,
    activity: Activity,
    scroll: ScrollHandle,
    _input_events: Subscription,
}

impl EventEmitter<AiPanelEvent> for AiPanel {}

impl AiPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Composer::new("Ask Aries (Shift+Enter for a new line)", cx));
        let events = cx.subscribe_in(&input, window, |panel, _, event, window, cx| {
            let ComposerEvent::Submit(text) = event;
            panel.submit(text.clone(), window, cx);
        });
        let backend = FACTORY.get().map(|factory| factory());
        let models = backend.as_ref().map(|b| b.models()).unwrap_or_default();
        Self {
            model: models.first().map(|model| model.id.clone()),
            backend,
            models,
            messages: Vec::new(),
            status: None,
            page: None,
            use_page: true,
            picker_open: false,
            turn: 0,
            busy: false,
            asking: None,
            input,
            show_activity: false,
            activity: Activity::default(),
            scroll: ScrollHandle::new(),
            _input_events: events,
        }
    }

    /// Tells the panel which page is active. The window calls this when the
    /// tab or its address changes.
    pub fn set_page(&mut self, page: Option<PageContext>, cx: &mut Context<Self>) {
        if self.page != page {
            self.page = page;
            cx.notify();
        }
    }

    /// Moves keyboard focus to the input box.
    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input.clone();
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn submit(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = text.trim().to_owned();
        let Some(backend) = self.backend.clone() else {
            return;
        };
        if prompt.is_empty() || self.busy {
            return;
        }
        self.input.update(cx, |input, cx| input.clear(cx));
        self.turn += 1;
        let turn = self.turn;
        let request = AiRequest {
            turn,
            prompt: prompt.clone(),
            model: self.model.clone(),
            page: if self.use_page { self.page.clone() } else { None },
            history: self.messages.clone(),
        };
        self.messages.push(ChatMessage {
            role: Role::User,
            text: prompt,
            state: MessageState::Done,
        });
        self.messages.push(ChatMessage {
            role: Role::Assistant,
            text: String::new(),
            state: MessageState::Streaming,
        });
        self.busy = true;
        self.show_activity = false;
        self.status = None;
        self.picker_open = false;
        self.scroll_to_end();
        let (reply, mut updates) = mpsc::unbounded_channel();
        backend.submit(request, reply);
        cx.spawn_in(window, async move |view, cx| {
            while let Some(update) = updates.recv().await {
                if cx
                    .update(|_, cx| view.update(cx, |panel, cx| panel.apply(turn, update, cx)))
                    .is_err()
                {
                    return;
                }
            }
            // The backend dropped its sender: close the turn if it is still open.
            let _ = cx.update(|_, cx| {
                view.update(cx, |panel, cx| panel.apply(turn, AiUpdate::Done, cx))
            });
        })
        .detach();
        cx.notify();
    }

    fn apply(&mut self, turn: u64, update: AiUpdate, cx: &mut Context<Self>) {
        if turn != self.turn || !self.busy {
            return;
        }
        let Some(reply) = self.messages.last_mut() else {
            return;
        };
        match update {
            AiUpdate::Delta(more) => reply.text.push_str(&more),
            AiUpdate::Replace(all) => reply.text = all,
            AiUpdate::Status(line) => self.status = Some(line),
            AiUpdate::Ask(description, approval) => {
                if crate::settings::get().ai_auto_approve {
                    // Auto mode: allow at once, but still show what it did.
                    approval.answer(true);
                    self.status = Some(description);
                } else if let Some((_, old)) = self.asking.replace((description, approval)) {
                    old.answer(false);
                }
            }
            AiUpdate::Done => {
                reply.state = MessageState::Done;
                self.busy = false;
                self.status = None;
                self.deny_pending();
            }
            AiUpdate::Failed(error) => {
                reply.state = MessageState::Failed(error);
                self.busy = false;
                self.status = None;
                self.deny_pending();
            }
        }
        self.scroll_to_end();
        cx.notify();
    }

    /// A question from the MCP server (`mcp_host.rs`), shown with the same
    /// Allow, Always allow and Deny buttons as a question from a chat turn.
    /// An older unanswered question is denied.
    pub fn external_ask(&mut self, description: String, approval: Approval, cx: &mut Context<Self>) {
        if let Some((_, old)) = self.asking.replace((format!("MCP client: {description}"), approval)) {
            old.answer(false);
        }
        self.scroll_to_end();
        cx.notify();
    }

    fn deny_pending(&mut self) {
        if let Some((_, approval)) = self.asking.take() {
            approval.answer(false);
        }
    }

    /// Turns auto mode on or off. On allows the waiting action too.
    fn set_auto_approve(&mut self, on: bool, cx: &mut Context<Self>) {
        crate::settings::update(|s| s.ai_auto_approve = on);
        if on {
            self.answer_pending(true, cx);
        }
        cx.notify();
    }

    fn answer_pending(&mut self, allowed: bool, cx: &mut Context<Self>) {
        if let Some((_, approval)) = self.asking.take() {
            approval.answer(allowed);
            cx.notify();
        }
    }

    /// Allow / Deny row for a page action the agent wants to take.
    fn ask_view(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let (description, _) = self.asking.as_ref()?;
        let choice = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .px(px(12.))
                .py(px(6.))
                .rounded(px(radius::CONTROL_COMPACT))
                .cursor_pointer()
                .text_size(px(text::LABEL))
                .font_weight(FontWeight::MEDIUM)
                .bg(if primary { colors.accent } else { colors.hover })
                .text_color(if primary { colors.on_accent } else { colors.text })
                .child(label)
        };
        Some(
            div()
                .mt(px(6.))
                .p(px(10.))
                .rounded(px(radius::ROW))
                .border_1()
                .border_color(colors.border)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(text::LABEL))
                        .text_color(colors.muted)
                        .child("The agent wants to:"),
                )
                .child(div().text_size(px(text::BODY)).child(description.clone()))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            choice("ai-allow", "Allow", true)
                                .on_click(cx.listener(|panel, _, _, cx| panel.answer_pending(true, cx))),
                        )
                        .child(
                            choice("ai-always", "Always allow", false)
                                .on_click(cx.listener(|panel, _, _, cx| panel.set_auto_approve(true, cx))),
                        )
                        .child(
                            choice("ai-deny", "Deny", false)
                                .on_click(cx.listener(|panel, _, _, cx| panel.answer_pending(false, cx))),
                        ),
                ),
        )
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.deny_pending();
        if self.busy {
            if let Some(backend) = self.backend.as_ref() {
                backend.cancel(self.turn);
            }
            self.busy = false;
            self.status = None;
            if let Some(reply) = self.messages.last_mut() {
                reply.state = MessageState::Done;
            }
            cx.notify();
        }
    }

    fn toggle_activity(&mut self, cx: &mut Context<Self>) {
        self.show_activity = !self.show_activity;
        if self.show_activity {
            if let Some(backend) = self.backend.as_ref() {
                self.activity = backend.activity();
            }
        }
        cx.notify();
    }

    /// Usage per model and the newest audit entries.
    fn activity_view(&self, colors: Palette) -> gpui::AnyElement {
        let section = |title: &'static str, lines: &[String], empty: &'static str| {
            let mut list = div().flex().flex_col().gap(px(4.)).child(
                div()
                    .text_size(px(text::LABEL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            );
            if lines.is_empty() {
                list = list.child(div().text_size(px(text::LABEL)).text_color(colors.muted).child(empty));
            }
            for line in lines {
                list = list.child(
                    div().text_size(px(text::LABEL)).text_color(colors.label).child(line.clone()),
                );
            }
            list
        };
        div()
            .id("ai-activity-view")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(14.))
            .px(px(14.))
            .py(px(8.))
            .child(section("Usage (estimated tokens and cost)", &self.activity.usage, "No requests yet."))
            .child(section("Recent actions", &self.activity.audit, "The agent has not used any tools yet."))
            .into_any_element()
    }

    fn new_chat(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        self.messages.clear();
        self.turn += 1;
        cx.notify();
    }

    fn scroll_to_end(&self) {
        if !self.messages.is_empty() {
            self.scroll.scroll_to_item(self.messages.len() - 1);
        }
    }

    fn model_label(&self) -> SharedString {
        self.model
            .as_ref()
            .and_then(|id| self.models.iter().find(|model| &model.id == id))
            .map_or_else(|| "Model".into(), |model| model.label.clone().into())
    }

    fn header(&self, colors: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(44.))
            .flex()
            .items_center()
            .gap_1()
            .px(px(10.))
            .flex_shrink_0()
            .child(glyph(Icon::Sparkles, colors.accent))
            .child(
                div()
                    .ml(px(4.))
                    .flex_1()
                    .text_size(px(text::BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Aries AI"),
            )
            .when(crate::settings::get().ai_auto_approve, |header| {
                header.child(
                    div()
                        .id("ai-auto-mode")
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(radius::CONTROL_COMPACT))
                        .cursor_pointer()
                        .bg(colors.accent)
                        .text_color(colors.on_accent)
                        .text_size(px(text::LABEL))
                        .font_weight(FontWeight::MEDIUM)
                        .tooltip(|_, cx| cx.new(|_| crate::ui::Tooltip("Auto mode: actions run without asking. Click to turn off.")).into())
                        .child("Auto")
                        .on_click(cx.listener(|panel, _, _, cx| panel.set_auto_approve(false, cx))),
                )
            })
            .child(
                div()
                    .id("ai-activity")
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(radius::CONTROL_COMPACT))
                    .cursor_pointer()
                    .bg(if self.show_activity { colors.row_active } else { colors.off })
                    .text_size(px(text::LABEL))
                    .text_color(colors.label)
                    .child("Activity")
                    .on_click(cx.listener(|panel, _, _, cx| panel.toggle_activity(cx))),
            )
            .child(
                icon_button("ai-new-chat", Icon::Add, "New chat", true, colors)
                    .on_click(cx.listener(|panel, _, _, cx| panel.new_chat(cx))),
            )
            .child(
                icon_button("ai-close", Icon::Close, "Close panel", true, colors).on_click(
                    cx.listener(|_, _, _, cx| cx.emit(AiPanelEvent::Close)),
                ),
            )
    }

    fn empty_state(&self, colors: Palette) -> gpui::Div {
        let (title, body) = if self.backend.is_some() {
            (
                "Ask about this page",
                "Summarize it, ask a question, or let the agent browse for you.",
            )
        } else {
            (
                "No agent connected",
                "The Aries agent is not available in this build yet.",
            )
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .px(px(28.))
            .text_center()
            .child(sized(Icon::Sparkles, colors.faint, 28.))
            .child(
                div()
                    .text_size(px(text::BODY))
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(text::LABEL))
                    .text_color(colors.muted)
                    .child(body),
            )
    }

    fn message_view(&self, index: usize, message: &ChatMessage, colors: Palette) -> gpui::Stateful<gpui::Div> {
        let row = div().id(("ai-message", index)).w_full().flex().flex_col();
        match message.role {
            Role::User => row.items_end().child(
                div()
                    .max_w(px(300.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(radius::ROW))
                    .bg(colors.hover)
                    .text_size(px(text::BODY))
                    .child(message.text.clone()),
            ),
            Role::Assistant => {
                let mut body = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .text_size(px(text::BODY))
                    .line_height(px(20.));
                if !message.text.is_empty() {
                    body = body.child(markdown_view(&message.text, colors));
                }
                if message.state == MessageState::Streaming {
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(text::LABEL))
                            .text_color(colors.muted)
                            .child(glyph(Icon::Loading, colors.accent))
                            .child(
                                self.status
                                    .clone()
                                    .unwrap_or_else(|| "Working...".to_owned()),
                            ),
                    );
                }
                if let MessageState::Failed(error) = &message.state {
                    body = body.child(
                        div()
                            .text_size(px(text::LABEL))
                            .text_color(colors.danger)
                            .child(error.clone()),
                    );
                }
                row.child(body)
            }
        }
    }

    fn page_chip(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        let page = self.page.as_ref()?;
        let label = if page.title.is_empty() {
            page.url.clone()
        } else {
            page.title.clone()
        };
        let on = self.use_page;
        Some(
            div()
                .id("ai-page-chip")
                .max_w_full()
                .h(px(26.))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .rounded(px(radius::CONTROL_COMPACT))
                .bg(if on { colors.row_active } else { colors.off })
                .border_1()
                .border_color(if on { colors.border_strong } else { colors.border })
                .text_size(px(text::LABEL))
                .text_color(if on { colors.text } else { colors.faint })
                .cursor_pointer()
                .hover_style(move |style| style.bg(colors.hover))
                .tooltip(move |_, cx| {
                    cx.new(|_| ui::Tooltip(if on { "Page is shared with the agent" } else { "Page is not shared" }))
                        .into()
                })
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.use_page = !panel.use_page;
                    cx.notify();
                }))
                .child(glyph(Icon::Globe, if on { colors.label } else { colors.faint }))
                .child(div().min_w_0().truncate().child(label)),
        )
    }

    fn composer(&self, colors: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.backend.is_some();
        let busy = self.busy;
        let model = self.model_label();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .flex_shrink_0()
            .children(self.page_chip(colors, cx))
            .child(
                div()
                    .rounded(px(radius::CARD))
                    .bg(colors.field)
                    .border_1()
                    .border_color(colors.border)
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .when(!ready, |plate| plate.opacity(0.55))
                    .child(
                        div()
                            .min_h(px(24.))
                            .px(px(4.))
                            .flex()
                            .items_center()
                            .child(self.input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                // Model picker: opens a sheet above the composer.
                                div()
                                    .id("ai-model")
                                    .h(px(26.))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .px(px(8.))
                                    .rounded(px(radius::CONTROL_COMPACT))
                                    .bg(colors.off)
                                    .text_size(px(text::LABEL))
                                    .text_color(colors.label)
                                    .cursor_pointer()
                                    .hover_style(move |style| style.bg(colors.hover))
                                    .on_click(cx.listener(|panel, _, _, cx| {
                                        panel.picker_open = !panel.picker_open;
                                        cx.notify();
                                    }))
                                    .child(model)
                                    .child(glyph(Icon::ChevronDown, colors.faint)),
                            )
                            .child(
                                // Send, or stop while a turn runs: the lit button.
                                div()
                                    .id("ai-send")
                                    .size(px(28.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(14.))
                                    .bg(colors.accent)
                                    .when(!ready, |button| button.opacity(0.4))
                                    .when(ready, |button| button.cursor_pointer())
                                    .child(glyph(
                                        if busy { Icon::Stop } else { Icon::Send },
                                        colors.on_accent,
                                    ))
                                    .on_click(cx.listener(move |panel, _, window, cx| {
                                        if panel.busy {
                                            panel.stop(cx);
                                        } else {
                                            let text = panel.input.read(cx).value().to_owned();
                                            panel.submit(text, window, cx);
                                        }
                                    })),
                            ),
                    ),
            )
    }

    // Closed by choosing a model or pressing the picker button again.
    fn model_sheet(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.picker_open {
            return None;
        }
        let mut sheet = menu_panel("ai-model-sheet", colors)
            .left(px(18.))
            .bottom(px(112.))
            .w(px(240.));
        if self.models.is_empty() {
            sheet = sheet.child(
                div()
                    .px(px(8.))
                    .py(px(8.))
                    .text_size(px(text::LABEL))
                    .text_color(colors.muted)
                    .child("No models available yet"),
            );
        }
        for (index, model) in self.models.iter().enumerate() {
            let id = model.id.clone();
            let chosen = self.model.as_deref() == Some(model.id.as_str());
            sheet = sheet.child(
                menu_item(
                    ("ai-model-option", index),
                    chosen.then_some(Icon::Tick),
                    model.label.clone(),
                    None,
                    colors,
                )
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.model = Some(id.clone());
                    panel.picker_open = false;
                    cx.notify();
                })),
            );
        }
        Some(pop_in(sheet, "ai-model-sheet-in").into_any_element())
    }
}

impl Render for AiPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_window(window.appearance());
        let list = if self.show_activity {
            self.activity_view(colors)
        } else if self.messages.is_empty() {
            self.empty_state(colors).into_any_element()
        } else {
            div()
                .id("ai-chat")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .flex()
                .flex_col()
                .gap(px(14.))
                .px(px(14.))
                .py(px(8.))
                .children(
                    self.messages
                        .iter()
                        .enumerate()
                        .map(|(index, message)| self.message_view(index, message, colors)),
                )
                .children(self.ask_view(colors, cx))
                .into_any_element()
        };
        div()
            .id("ai-panel")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.toolbar)
            .text_color(colors.text)
            .child(self.header(colors, cx))
            .child(list)
            .child(self.composer(colors, cx))
            .children(self.model_sheet(colors, cx))
    }
}

// ---------------------------------------------------------------- composer

const COMPOSER_LINE: Pixels = px(19.);
/// Lines shown before the box scrolls.
const COMPOSER_MAX_LINES: usize = 6;

/// Sent by the [`Composer`] when Enter is pressed (Shift+Enter adds a line).
pub enum ComposerEvent {
    Submit(String),
}

/// A small multi-line text box for the panel: Enter sends, Shift+Enter
/// starts a new line, paste keeps line breaks. Long lines are clipped, not
/// wrapped; the caret line scrolls sideways.
pub struct Composer {
    focus: FocusHandle,
    placeholder: &'static str,
    value: String,
    anchor: usize,
    head: usize,
    marked: Option<Range<usize>>,
    /// Start byte, origin and shaped text of each line, from the last paint.
    geometry: Vec<(usize, Point<Pixels>, ShapedLine)>,
}

impl EventEmitter<ComposerEvent> for Composer {}

fn previous_boundary(text: &str, cursor: usize) -> usize {
    text[..cursor].grapheme_indices(true).next_back().map_or(0, |(index, _)| index)
}

fn next_boundary(text: &str, cursor: usize) -> usize {
    text[cursor..].graphemes(true).next().map_or(cursor, |g| cursor + g.len())
}

impl Composer {
    pub fn new(placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            placeholder,
            value: String::new(),
            anchor: 0,
            head: 0,
            marked: None,
            geometry: Vec::new(),
        }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.value.clear();
        self.anchor = 0;
        self.head = 0;
        self.marked = None;
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    fn replacement(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| utf8_range(&self.value, range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection())
    }

    fn replace(&mut self, range: Range<usize>, text: &str) {
        self.head = range.start + text.len();
        self.anchor = self.head;
        self.value.replace_range(range, text);
        self.marked = None;
    }

    /// Start and end byte of the line holding `index`.
    fn line_bounds(&self, index: usize) -> (usize, usize) {
        let start = self.value[..index].rfind('\n').map_or(0, |at| at + 1);
        let end = self.value[index..].find('\n').map_or(self.value.len(), |at| index + at);
        (start, end)
    }

    /// Byte index on the line above or below `index` at the same character column.
    fn vertical(&self, index: usize, down: bool) -> usize {
        let (start, end) = self.line_bounds(index);
        let column = self.value[start..index].chars().count();
        let target = if down {
            if end >= self.value.len() {
                return self.value.len();
            }
            end + 1
        } else {
            if start == 0 {
                return 0;
            }
            self.line_bounds(start - 1).0
        };
        let (line_start, line_end) = self.line_bounds(target);
        self.value[line_start..line_end]
            .char_indices()
            .nth(column)
            .map_or(line_end, |(at, _)| line_start + at)
    }

    fn nearest_index(&self, position: Point<Pixels>) -> usize {
        let mut best = self.head;
        for (start, origin, line) in &self.geometry {
            if position.y >= origin.y && position.y < origin.y + COMPOSER_LINE {
                best = *start
                    + line
                        .platform_layout
                        .caret_from_pixel_point(point(position.x - origin.x, COMPOSER_LINE / 2.), COMPOSER_LINE)
                        .unwrap_or_else(|caret| caret)
                        .index;
                break;
            }
            if position.y >= origin.y {
                best = *start + line.len();
            }
        }
        best.min(self.value.len())
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.head = self.nearest_index(event.position);
        if !event.modifiers.shift {
            self.anchor = self.head;
        }
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button == Some(MouseButton::Left) {
            self.head = self.nearest_index(event.position);
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let selection = self.selection();
        let shortcut = if cfg!(target_os = "macos") { modifiers.platform } else { modifiers.control };
        if self.marked.is_some() && matches!(key, "enter" | "escape") {
            return;
        }
        match key {
            "enter" if modifiers.shift => {
                self.replace(self.replacement(None), "\n");
            }
            "enter" => {
                cx.emit(ComposerEvent::Submit(self.value.clone()));
            }
            "a" if shortcut => {
                self.anchor = 0;
                self.head = self.value.len();
            }
            "c" | "x" if shortcut && !selection.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(self.value[selection.clone()].to_owned()));
                if key == "x" {
                    self.replace(selection, "");
                }
            }
            "v" if shortcut => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.replace(self.replacement(None), &text.replace('\r', ""));
                }
            }
            "left" | "right" | "home" | "end" | "up" | "down" => {
                self.head = match key {
                    "home" => self.line_bounds(self.head).0,
                    "end" => self.line_bounds(self.head).1,
                    "up" => self.vertical(self.head, false),
                    "down" => self.vertical(self.head, true),
                    "left" if !modifiers.shift && !selection.is_empty() => selection.start,
                    "right" if !modifiers.shift && !selection.is_empty() => selection.end,
                    "left" => previous_boundary(&self.value, self.head),
                    _ => next_boundary(&self.value, self.head),
                };
                if !modifiers.shift {
                    self.anchor = self.head;
                }
            }
            "backspace" | "delete" => {
                let range = if !selection.is_empty() {
                    selection
                } else if key == "backspace" {
                    previous_boundary(&self.value, self.head)..self.head
                } else {
                    self.head..next_boundary(&self.value, self.head)
                };
                self.replace(range, "");
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window.appearance());
        let focused = self.focus.is_focused(window);
        let focus = self.focus.clone();
        let empty = self.value.is_empty();
        let shown: String = if empty { self.placeholder.to_owned() } else { self.value.clone() };
        let lines = shown.split('\n').count().clamp(1, COMPOSER_MAX_LINES);
        let font = window.text_style().font();
        let color = rgb_to_hsla(if empty { palette.muted } else { palette.text });
        let (caret, selection) = (self.head, self.selection());
        let composer = cx.entity();
        div()
            .id("ai-composer")
            .w_full()
            .h(COMPOSER_LINE * lines as f32 + px(2.))
            .cursor_text()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .child(
                canvas(
                    move |bounds, window, _| {
                        let mut start = 0;
                        let mut shaped = Vec::new();
                        for line in shown.split('\n') {
                            let runs: Vec<TextRun> = if line.is_empty() {
                                Vec::new()
                            } else {
                                vec![TextRun {
                                    len: line.len(),
                                    font: font.clone(),
                                    color,
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                    letter_spacing: None,
                                }]
                            };
                            let text: SharedString = line.to_owned().into();
                            shaped.push((start, window.text_system().shape_line(text, px(14.), &runs)));
                            start += line.len() + 1;
                        }
                        // The caret line decides the sideways scroll; keep it in view vertically.
                        let caret_line = shaped
                            .iter()
                            .rposition(|(line_start, _)| *line_start <= caret)
                            .unwrap_or(0);
                        let caret_x = shaped
                            .get(caret_line)
                            .and_then(|(line_start, line)| {
                                line.platform_layout
                                    .caret_bounds(
                                        CaretPosition::attached_to_next_cluster(caret - line_start),
                                        COMPOSER_LINE,
                                    )
                                    .map(|rect| rect.origin.x)
                            })
                            .unwrap_or(Pixels::ZERO);
                        let scroll_x = (caret_x - bounds.size.width + px(3.)).max(Pixels::ZERO);
                        let first = (caret_line + 1).saturating_sub(COMPOSER_MAX_LINES);
                        (shaped, bounds, caret_line, caret_x, scroll_x, first)
                    },
                    move |_, (shaped, bounds, caret_line, caret_x, scroll_x, first), window, app| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, composer.clone()), app);
                        let mut geometry = Vec::new();
                        window.with_content_mask(Some(ContentMask { bounds, ..Default::default() }), |window| {
                            for (index, (start, line)) in shaped.into_iter().enumerate() {
                                if index < first {
                                    continue;
                                }
                                let origin = point(
                                    bounds.left() - scroll_x,
                                    bounds.top() + COMPOSER_LINE * (index - first) as f32 + px(1.),
                                );
                                if focused && selection.start < selection.end {
                                    let from = selection.start.max(start);
                                    let to = selection.end.min(start + line.len());
                                    if from < to {
                                        for rect in line
                                            .platform_layout
                                            .selection_bounds(from - start..to - start, COMPOSER_LINE)
                                        {
                                            window.paint_quad(
                                                PaintQuad::new(Bounds::new(origin + rect.origin, rect.size))
                                                    .background(palette.selection),
                                            );
                                        }
                                    }
                                }
                                let _ = line.paint(origin, COMPOSER_LINE, TextAlign::Left, None, window, app);
                                if focused && selection.is_empty() && index == caret_line {
                                    window.paint_quad(
                                        PaintQuad::new(Bounds::new(
                                            point(origin.x + caret_x, origin.y + px(1.)),
                                            size(px(1.), COMPOSER_LINE - px(2.)),
                                        ))
                                        .background(palette.accent),
                                    );
                                }
                                geometry.push((start, origin, line));
                            }
                        });
                        composer.update(app, |view, _| view.geometry = geometry);
                    },
                )
                .size_full(),
            )
    }
}

impl EntityInputHandler for Composer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = utf8_range(&self.value, range);
        *adjusted = Some(utf16_range(&self.value, range.clone()));
        Some(self.value[range].to_owned())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: utf16_range(&self.value, self.selection()),
            reversed: self.head < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|range| utf16_range(&self.value, range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(self.replacement(range), &text.replace('\r', ""));
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.replacement(range);
        let start = range.start;
        let text = text.replace('\r', "");
        self.replace(range, &text);
        self.marked = (!text.is_empty()).then_some(start..start + text.len());
        if let Some(selection) = selection {
            let selection = utf8_range(&text, selection);
            self.anchor = start + selection.start;
            self.head = start + selection.end;
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = utf8_range(&self.value, range);
        let (start, origin, line) = self.geometry.iter().rev().find(|(start, _, _)| *start <= range.start)?;
        let local = (range.start - start).min(line.len());
        let rect = line
            .platform_layout
            .caret_bounds(CaretPosition::attached_to_next_cluster(local), COMPOSER_LINE)?;
        Some(Bounds::new(*origin + rect.origin, size(rect.size.width.max(px(1.)), rect.size.height)))
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        if self.geometry.is_empty() {
            return None;
        }
        Some(self.value[..self.nearest_index(point)].encode_utf16().count())
    }
}

// ---------------------------------------------------------------- markdown

#[derive(Clone, Copy, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    code: bool,
    link: bool,
}

/// Splits one line of Markdown into styled pieces. Unclosed marks (a reply
/// still streaming) simply stay on until the end of the line.
fn inline_spans(source: &str) -> Vec<(String, InlineStyle)> {
    let chars: Vec<char> = source.chars().collect();
    let mut out: Vec<(String, InlineStyle)> = Vec::new();
    let mut buffer = String::new();
    let mut style = InlineStyle::default();
    let mut flush = |buffer: &mut String, style: InlineStyle, out: &mut Vec<(String, InlineStyle)>| {
        if !buffer.is_empty() {
            out.push((std::mem::take(buffer), style));
        }
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if style.code && c != '`' {
            buffer.push(c);
            i += 1;
            continue;
        }
        match c {
            '`' => {
                flush(&mut buffer, style, &mut out);
                style.code = !style.code;
                i += 1;
            }
            '*' if chars.get(i + 1) == Some(&'*') => {
                flush(&mut buffer, style, &mut out);
                style.bold = !style.bold;
                i += 2;
            }
            '*' => {
                flush(&mut buffer, style, &mut out);
                style.italic = !style.italic;
                i += 1;
            }
            '[' => {
                // [label](address): show the label as a link.
                let rest: String = chars[i + 1..].iter().collect();
                if let Some(close) = rest.find("](") {
                    if let Some(end) = rest[close..].find(')') {
                        flush(&mut buffer, style, &mut out);
                        let label = rest[..close].to_owned();
                        out.push((label.clone(), InlineStyle { link: true, ..style }));
                        i += 1 + label.chars().count() + end + 1;
                        continue;
                    }
                }
                buffer.push(c);
                i += 1;
            }
            _ => {
                buffer.push(c);
                i += 1;
            }
        }
    }
    flush(&mut buffer, style, &mut out);
    out
}

fn inline_view(source: &str, colors: Palette) -> gpui::Div {
    let mut row = div().flex().flex_row().flex_wrap().gap_x(px(4.));
    for (piece, style) in inline_spans(source) {
        for word in piece.split_whitespace() {
            let mut item = div().child(word.to_owned());
            if style.bold {
                item = item.font_weight(FontWeight::BOLD);
            }
            if style.italic {
                item = item.italic();
            }
            if style.code {
                item = item.bg(colors.hover).rounded(px(3.)).px(px(3.));
            }
            if style.link {
                item = item.text_color(colors.accent);
            }
            row = row.child(item);
        }
    }
    row
}

/// Draws Markdown: headings, bullet and numbered lists, fenced code,
/// paragraphs, and bold / italic / code / link marks inside text. Called on
/// every update while a reply streams, so it is kept simple.
fn markdown_view(source: &str, colors: Palette) -> gpui::Div {
    let mut view = div().flex().flex_col().gap(px(6.));
    let mut code: Option<Vec<String>> = None;
    for line in source.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(lines) => view = view.child(code_block(&lines, colors)),
                None => code = Some(Vec::new()),
            }
            continue;
        }
        if let Some(lines) = code.as_mut() {
            lines.push(line.to_owned());
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let heading = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&heading) && trimmed[heading..].starts_with(' ') {
            view = view.child(
                inline_view(trimmed[heading..].trim(), colors).font_weight(FontWeight::SEMIBOLD),
            );
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            view = view.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(div().child("•"))
                    .child(inline_view(item, colors).flex_1().min_w_0()),
            );
        } else if let Some((number, item)) = trimmed.split_once(". ").filter(|(n, _)| {
            !n.is_empty() && n.len() <= 3 && n.chars().all(|c| c.is_ascii_digit())
        }) {
            view = view.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(div().child(format!("{number}.")))
                    .child(inline_view(item, colors).flex_1().min_w_0()),
            );
        } else {
            view = view.child(inline_view(trimmed, colors));
        }
    }
    // A code block still being streamed is shown as it is.
    if let Some(lines) = code {
        view = view.child(code_block(&lines, colors));
    }
    view
}

fn code_block(lines: &[String], colors: Palette) -> gpui::Div {
    let mut block = div()
        .flex()
        .flex_col()
        .px(px(8.))
        .py(px(6.))
        .rounded(px(radius::CONTROL_COMPACT))
        .bg(colors.hover)
        .text_size(px(text::LABEL))
        .overflow_hidden();
    for line in lines {
        block = block.child(if line.is_empty() { " ".to_owned() } else { line.clone() });
    }
    block
}

/// Usage and audit lines for the Activity view.
#[derive(Clone, Debug, Default)]
pub struct Activity {
    /// Token and cost lines, one per provider and model.
    pub usage: Vec<String>,
    /// Recent tool calls, newest first.
    pub audit: Vec<String>,
}
