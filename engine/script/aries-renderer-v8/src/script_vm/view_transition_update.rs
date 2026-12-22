use anyhow::Result;

use super::ScriptVm;
use crate::page_task_queue::{
    RendererPageViewTransitionUpdateOwner, RendererPageViewTransitionUpdateTaskId,
};

impl ScriptVm {
    pub(crate) fn current_view_transition_update_owner(
        &self,
        expected: RendererPageViewTransitionUpdateOwner,
        root_document: crate::runtime::RendererDocumentToken,
    ) -> Option<RendererPageViewTransitionUpdateOwner> {
        self.current_window_task_target(expected.target())
            .map(|target| RendererPageViewTransitionUpdateOwner::new(root_document, target))
    }

    pub(crate) fn apply_current_view_transition_update_body(
        &mut self,
        authorization: crate::runtime::AuthorizedCurrentPageViewTransitionUpdate,
    ) -> Result<bool> {
        let task = authorization.into_task();
        let owner = task.owner();
        let task_id = task.task_id();
        self.with_default_context_scope(|scope, host_ptr| {
            Ok(unsafe { &mut *host_ptr }
                .invoke_authorized_view_transition_update_callback(scope, task_id, owner))
        })
    }

    pub(crate) fn discard_stale_view_transition_update(
        &mut self,
        task_id: RendererPageViewTransitionUpdateTaskId,
        owner: RendererPageViewTransitionUpdateOwner,
    ) {
        self._context_host
            .borrow_mut()
            .discard_view_transition_update_callback(task_id, owner);
    }
}

impl ScriptVm {
    /// Whether a view transition animation is running and every frame must
    /// be presented even when the DOM did not change.
    pub(crate) fn view_transition_animating(&self) -> bool {
        self._context_host.borrow().view_transition_animating()
    }

    /// Records `live` as the presented frame and returns the frame to show,
    /// composed with the view transition old state while one animates.
    /// Transitions whose animations ended settle their `finished` promise.
    pub(crate) fn present_view_transition_frame(
        &mut self,
        live: std::sync::Arc<aries_layout::PaintSnapshot>,
    ) -> std::sync::Arc<aries_layout::PaintSnapshot> {
        let (presented, finished) = {
            let mut host = self._context_host.borrow_mut();
            let presented = host.compose_view_transition_frame(live.clone(), std::time::Instant::now());
            host.note_presented_view_frame(live);
            (presented, host.take_finished_view_transitions())
        };
        if !finished.is_empty() {
            let result = self.with_default_context_scope(|scope, _host| {
                for transition in &finished {
                    let transition = v8::Local::new(scope, transition);
                    crate::context_bootstrap::complete_view_transition_animation(scope, transition);
                }
                Ok(())
            });
            if let Err(error) = result {
                tracing::debug!(%error, "could not settle finished view transitions");
            }
        }
        presented
    }
}
