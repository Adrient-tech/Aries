//! Script access to the style engine's running CSS animations and transitions (used by the
//! Web Animations runtime for getAnimations(), CSSAnimation and scroll-driven animations).

use super::PageScriptHost;
use crate::document_runtime::DomHandle;
use crate::style_engine::{CssAnimationControl, CssAnimationSnapshot};

impl PageScriptHost {
    pub(crate) fn css_animation_snapshots(&self) -> Vec<CssAnimationSnapshot> {
        self.style_engine.css_animation_snapshots(self.dom_host())
    }

    pub(crate) fn control_css_animation(
        &self,
        target: DomHandle,
        is_transition: bool,
        name: &str,
        control: CssAnimationControl,
    ) -> bool {
        let applied =
            self.style_engine
                .control_css_animation(self.dom_host(), target, is_transition, name, control);
        if applied {
            self.note_css_animation_changed(target);
        }
        applied
    }

    pub(crate) fn drive_css_animation(
        &self,
        target: DomHandle,
        name: &str,
        total_iterations: f64,
    ) -> bool {
        let changed =
            self.style_engine
                .drive_css_animation(self.dom_host(), target, name, total_iterations);
        if changed {
            self.note_css_animation_changed(target);
        }
        changed
    }

    /// Same path as a CSS animation tick: reproject the element's styles and ask for a frame.
    fn note_css_animation_changed(&self, target: DomHandle) {
        if self.realtime_layout_state.is_some() && self.dom_host().is_connected(target) {
            self.dom_host().note_tracked_inline_style_target(target);
            self.clear_layout_rect_cache();
            self.request_realtime_rendering_opportunity();
        }
    }
}
