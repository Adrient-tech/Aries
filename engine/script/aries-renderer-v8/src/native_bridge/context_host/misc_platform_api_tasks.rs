use aries_webidl_callback::WebIdlCallbackFunction;

use crate::{
    context_bootstrap::{
        LegacyStorageQuotaCallbackOutcome, LegacyStorageQuotaCallbackTask,
        LegacyStorageQuotaCallbackTaskEffect,
    },
    page_task_queue::{
        PageMiscPlatformApiTargetEffect, RendererPageMiscPlatformApiTaskId,
        RendererPageMiscPlatformApiTaskKind,
    },
};

use super::window_document_tasks::ExactWindowDocumentTaskLedger;
use super::{PageScriptHost, WindowDocumentTaskTarget};

/// What one admitted miscellaneous-platform task carries on the page thread.
pub(crate) enum MiscPlatformApiPayload {
    LegacyStorageQuota(LegacyStorageQuotaCallbackTask),
    /// A cross-thread wake (`page_wakers.rs`): capture events or CSS
    /// worklet invalidations are waiting.
    Wake(std::sync::Arc<super::page_wakers::PageWaker>),
}

impl std::fmt::Debug for MiscPlatformApiPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LegacyStorageQuota(_) => f.write_str("LegacyStorageQuota"),
            Self::Wake(waker) => f.debug_tuple("Wake").field(waker).finish(),
        }
    }
}

pub(super) type MiscPlatformApiTaskState = ExactWindowDocumentTaskLedger<
    RendererPageMiscPlatformApiTaskId,
    RendererPageMiscPlatformApiTaskKind,
    MiscPlatformApiPayload,
>;

impl PageScriptHost {
    /// Publish one deprecated-quota callback to the exact calling
    /// Window/Document's miscellaneous-platform task source.
    pub(crate) fn queue_legacy_storage_quota_callback_task(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        callback: WebIdlCallbackFunction,
        outcome: LegacyStorageQuotaCallbackOutcome,
    ) -> bool {
        let Some(target) = self.current_window_document_task_target(scope) else {
            return false;
        };
        let kind = outcome.kind();
        let task = LegacyStorageQuotaCallbackTask::new(scope, self, callback, outcome);
        let task_id = self
            .misc_platform_api_tasks
            .insert(target, kind, MiscPlatformApiPayload::LegacyStorageQuota(task));

        if self
            .page_misc_platform_api_sender()
            .is_some_and(|sender| sender.send(target, task_id, kind).is_ok())
        {
            return true;
        }

        let _ = self
            .misc_platform_api_tasks
            .remove_exact(task_id, target, kind);
        tracing::debug!(
            ?target,
            ?task_id,
            ?kind,
            "retired deprecated storage quota callback after MiscPlatformApi route closure"
        );
        false
    }

    pub(crate) fn current_pending_misc_platform_api_task(
        &self,
        task_id: RendererPageMiscPlatformApiTaskId,
    ) -> Option<(
        WindowDocumentTaskTarget,
        RendererPageMiscPlatformApiTaskKind,
    )> {
        let pending = self.misc_platform_api_tasks.pending(task_id)?;
        let current_target = self.current_window_document_task_target_for_dispatch_scope(
            pending.target().dispatch_scope(),
        )?;
        Some((current_target, pending.kind()))
    }

    pub(crate) fn take_pending_misc_platform_api_task_for_exact_target(
        &mut self,
        task_id: RendererPageMiscPlatformApiTaskId,
        target: WindowDocumentTaskTarget,
        kind: RendererPageMiscPlatformApiTaskKind,
    ) -> Option<MiscPlatformApiPayload> {
        self.misc_platform_api_tasks
            .remove_exact(task_id, target, kind)
            .map(|pending| pending.into_payload())
    }

    pub(crate) fn discard_pending_misc_platform_api_task(
        &mut self,
        task_id: RendererPageMiscPlatformApiTaskId,
    ) -> bool {
        self.misc_platform_api_tasks.remove(task_id).is_some()
    }

    pub(crate) fn dispatch_authorized_misc_platform_api_task(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        host_ptr: *mut PageScriptHost,
        target: WindowDocumentTaskTarget,
        task: MiscPlatformApiPayload,
    ) -> PageMiscPlatformApiTargetEffect {
        let Some(resolved) = self.resolve_authorized_window_document_task_context(scope, target)
        else {
            return PageMiscPlatformApiTargetEffect::CurrentOwnerCallbackRetired;
        };
        let scope = &mut v8::ContextScope::new(scope, resolved.context);
        let dispatch_scope = target.dispatch_scope();
        let previous_scope = dispatch_scope.enter(scope);
        let effect = match task {
            MiscPlatformApiPayload::LegacyStorageQuota(task) => match task.invoke(scope, host_ptr) {
                LegacyStorageQuotaCallbackTaskEffect::CallbackInvoked => {
                    PageMiscPlatformApiTargetEffect::CallbackInvokedForCurrentOwner
                }
                LegacyStorageQuotaCallbackTaskEffect::CallbackNotInvoked => {
                    PageMiscPlatformApiTargetEffect::CurrentOwnerCallbackRetired
                }
            },
            MiscPlatformApiPayload::Wake(waker) => {
                // The host outlives this dispatch; `self` is that host.
                unsafe { &mut *host_ptr }.run_page_wake(scope, target, waker);
                PageMiscPlatformApiTargetEffect::CallbackInvokedForCurrentOwner
            }
        };
        dispatch_scope.restore(scope, previous_scope);
        effect
    }
}
