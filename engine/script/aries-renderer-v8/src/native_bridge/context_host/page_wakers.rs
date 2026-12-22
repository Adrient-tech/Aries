//! Cross-thread wakers for one page Window/Document.
//!
//! A capture thread (camera, microphone, WebRTC) or a CSS worklet thread
//! calls [`PageWaker::wake`]. The waker holds one armed Page task: an
//! `ExternalWake` entry of the miscellaneous-platform task source, whose
//! ledger entry the page thread created beforehand. `wake` sends that
//! envelope through the source's thread-safe route, which signals the page
//! owner exactly like a timer or a network completion does. The page thread
//! then runs the work for every reason that was raised (drain capture events,
//! apply worklet invalidations) and arms the next task.
//!
//! A wake that arrives while the task is already queued only adds its reason
//! bit; the queued task handles it. After the Window's task services are
//! retired, the waker is dead and wakes do nothing.

use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

use crate::page_task_queue::{
    RendererPageMiscPlatformApiSender, RendererPageMiscPlatformApiTaskId,
    RendererPageMiscPlatformApiTaskKind,
};

use super::{PageScriptHost, WindowDocumentTaskTarget};

/// Capture events (`aries_capture::push_event`) are waiting.
pub(crate) const WAKE_CAPTURE: u8 = 1;
/// A CSS worklet finished a paint image or a registration changed results.
pub(crate) const WAKE_CSS_WORKLET: u8 = 2;

pub(crate) struct PageWaker {
    sender: RendererPageMiscPlatformApiSender,
    armed: Mutex<Option<(WindowDocumentTaskTarget, RendererPageMiscPlatformApiTaskId)>>,
    reasons: AtomicU8,
    dead: AtomicBool,
}

impl std::fmt::Debug for PageWaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageWaker")
            .field("reasons", &self.reasons.load(Ordering::Relaxed))
            .field("dead", &self.dead.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl PageWaker {
    /// Raises `reason` and queues the armed page task if it is not queued yet.
    /// Cheap and non-blocking; callable from any thread.
    pub(crate) fn wake(&self, reason: u8) {
        if self.dead.load(Ordering::Acquire) {
            return;
        }
        self.reasons.fetch_or(reason, Ordering::AcqRel);
        let armed = self
            .armed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some((target, task_id)) = armed
            && self
                .sender
                .send(
                    target,
                    task_id,
                    RendererPageMiscPlatformApiTaskKind::ExternalWake,
                )
                .is_err()
        {
            // The Window's task route closed: nothing will run this page again.
            self.dead.store(true, Ordering::Release);
        }
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.dead.load(Ordering::Acquire)
    }

    fn disarm(&self) {
        self.dead.store(true, Ordering::Release);
        self.armed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }

    fn take_reasons(&self) -> u8 {
        self.reasons.swap(0, Ordering::AcqRel)
    }
}

/// Page-thread state of the wakers of one host.
#[derive(Default)]
pub(super) struct PageWakerState {
    wakers: Vec<(WindowDocumentTaskTarget, Arc<PageWaker>)>,
    /// The page script's capture drain (`media_capture.js` `pump`) per Window.
    capture_pumps: Vec<(WindowDocumentTaskTarget, v8::Global<v8::Function>)>,
}

// ---- process-wide registries -------------------------------------------------------

static CAPTURE_WAKERS: Mutex<Vec<Weak<PageWaker>>> = Mutex::new(Vec::new());

/// Installs the capture library's wake once per process: every live page
/// that drains capture events is woken.
fn install_capture_wake() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        aries_capture::set_wake(|| {
            let wakers: Vec<Arc<PageWaker>> = CAPTURE_WAKERS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .filter_map(Weak::upgrade)
                .collect();
            for waker in wakers {
                waker.wake(WAKE_CAPTURE);
            }
        });
    });
}

fn register_capture_waker(waker: &Arc<PageWaker>) {
    let mut wakers = CAPTURE_WAKERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    wakers.retain(|entry| entry.upgrade().is_some_and(|waker| waker.is_alive()));
    if !wakers
        .iter()
        .any(|entry| std::ptr::eq(entry.as_ptr(), Arc::as_ptr(waker)))
    {
        wakers.push(Arc::downgrade(waker));
    }
}

impl PageScriptHost {
    /// The waker of the Window running `scope`, created and armed on first use.
    /// `None` before the page installed its task capabilities.
    pub(crate) fn page_waker(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
    ) -> Option<Arc<PageWaker>> {
        let target = self.current_window_document_task_target(scope)?;
        if let Some((_, waker)) = self
            .page_wakers
            .wakers
            .iter()
            .find(|(owner, waker)| *owner == target && waker.is_alive())
        {
            return Some(waker.clone());
        }
        let sender = self.page_misc_platform_api_sender()?;
        let waker = Arc::new(PageWaker {
            sender,
            armed: Mutex::new(None),
            reasons: AtomicU8::new(0),
            dead: AtomicBool::new(false),
        });
        self.page_wakers
            .wakers
            .retain(|(_, waker)| waker.is_alive());
        self.page_wakers.wakers.push((target, waker.clone()));
        self.arm_page_waker(target, &waker);
        Some(waker)
    }

    /// Creates the next `ExternalWake` ledger entry and hands its id to the
    /// waker. A reason raised meanwhile queues it at once.
    fn arm_page_waker(&mut self, target: WindowDocumentTaskTarget, waker: &Arc<PageWaker>) {
        if !waker.is_alive() {
            return;
        }
        let task_id = self.misc_platform_api_tasks.insert(
            target,
            RendererPageMiscPlatformApiTaskKind::ExternalWake,
            super::misc_platform_api_tasks::MiscPlatformApiPayload::Wake(waker.clone()),
        );
        *waker
            .armed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((target, task_id));
        if waker.reasons.load(Ordering::Acquire) != 0 {
            waker.wake(0);
        }
    }

    /// The page script's capture drain: capture events wake this Window and
    /// call `pump`. Returns false when the page has no task route yet (the
    /// script keeps its timer).
    pub(crate) fn set_capture_wake_handler(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        pump: v8::Local<'_, v8::Function>,
    ) -> bool {
        let Some(target) = self.current_window_document_task_target(scope) else {
            return false;
        };
        let Some(waker) = self.page_waker(scope) else {
            return false;
        };
        let pump = v8::Global::new(scope, pump);
        self.page_wakers
            .capture_pumps
            .retain(|(owner, _)| *owner != target);
        self.page_wakers.capture_pumps.push((target, pump));
        install_capture_wake();
        register_capture_waker(&waker);
        // Events that arrived before the handler existed.
        if aries_capture::has_pending_events() {
            waker.wake(WAKE_CAPTURE);
        }
        true
    }

    /// Runs one `ExternalWake` task for `target` inside its Window context.
    pub(super) fn run_page_wake(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        target: WindowDocumentTaskTarget,
        waker: Arc<PageWaker>,
    ) {
        let reasons = waker.take_reasons();
        if reasons & WAKE_CAPTURE != 0
            && let Some(pump) = self
                .page_wakers
                .capture_pumps
                .iter()
                .find(|(owner, _)| *owner == target)
                .map(|(_, pump)| pump.clone())
        {
            let pump = v8::Local::new(scope, &pump);
            let receiver = v8::undefined(scope);
            // A throwing pump is the page's own error; the next wake runs it again.
            v8::tc_scope!(let try_catch, scope);
            let _ = crate::script_execution::call_function(try_catch, pump, receiver.into(), &[]);
        }
        if reasons & WAKE_CSS_WORKLET != 0
            && let Some(document) = self.css_worklet_document.get()
            && crate::context_bootstrap::css_worklets::take_invalidation(document)
        {
            self.note_realtime_layout_input_change();
        }
        self.arm_page_waker(target, &waker);
    }

    /// The Window's task services are retired: wakes do nothing any more.
    pub(super) fn retire_page_wakers(&mut self) {
        for (_, waker) in self.page_wakers.wakers.drain(..) {
            waker.disarm();
        }
        self.page_wakers.capture_pumps.clear();
    }
}
