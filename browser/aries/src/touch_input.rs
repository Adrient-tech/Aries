//! Touch handling of `AriesSurface` (see `touch_view.rs` for how raw touches arrive).

use aries_compositor::scroll::TouchPhase as CompositorPhase;
use aries_core::{RendererViewportWheelInput, RendererViewportWheelPhase};
use gpui::{Context, Pixels, Point, TouchEvent, Window};

use super::touch_view::{LONG_PRESS, MAX_ZOOM, MIN_ZOOM, Pinch, TAP_SLOP, Touches};
use super::{AriesSurface, SurfaceEvent};
use crate::host::{TabCommand, TouchInput};

impl AriesSurface {
    /// One raw touch event for this viewport, from the platform thread.
    pub(super) fn touch(&mut self, event: TouchEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.phase {
            gpui::TouchPhase::Started => self.touch_started(&event, window, cx),
            gpui::TouchPhase::Moved => self.touch_moved(&event, cx),
            gpui::TouchPhase::Ended => self.touch_ended(&event, false, cx),
            gpui::TouchPhase::Cancelled => self.touch_ended(&event, true, cx),
        }
    }

    fn touch_started(&mut self, event: &TouchEvent, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.touches.is_idle();
        if first {
            cx.emit(SurfaceEvent::Pressed);
            self.focus_page(window, cx);
            self.sync_activity(window);
        }
        let page_id = self.touches.begin(event.id, event.position).page_id;
        if first {
            self.compositor_touch(CompositorPhase::Began, event.position, (0.0, 0.0), (0.0, 0.0));
        } else if self.touches.fingers.len() == 2 {
            // A second contact makes the gesture a pinch: the compositor stops panning and the
            // contacts neither pan nor tap until all are up.
            self.touches.spent = true;
            if let Some(position) = self.touches.fingers.first().map(|finger| finger.last) {
                self.compositor_touch(CompositorPhase::Cancelled, position, (0.0, 0.0), (0.0, 0.0));
            }
            if let Some(distance) = self.touches.spread() {
                self.touches.pinch = Some(Pinch { distance: distance.max(1.0), zoom: self.zoom });
            }
        }
        self.send_touch("touchstart", page_id, event.position);
        cx.notify();
    }

    fn touch_moved(&mut self, event: &TouchEvent, cx: &mut Context<Self>) {
        let zoom = self.zoom;
        let Some((page_id, previous)) = self.touches.update(event.id, event.position) else {
            return;
        };
        if let Some(finger) = self.touches.find(event.id)
            && !finger.moved
        {
            let dx = f64::from(f32::from(finger.last.x - finger.start.x));
            let dy = f64::from(f32::from(finger.last.y - finger.start.y));
            finger.moved = (dx * dx + dy * dy).sqrt() > TAP_SLOP * zoom.max(1.0);
        }
        if let Some(pinch) = self.touches.pinch.as_ref() {
            if let Some(spread) = self.touches.spread() {
                let target = (pinch.zoom * spread / pinch.distance).clamp(MIN_ZOOM, MAX_ZOOM);
                if (target - self.zoom).abs() > 0.005 {
                    self.set_zoom(target, cx);
                }
            }
        } else if !self.touches.spent
            && let (Some(now), Some(before)) = (self.css_point(event.position), self.css_point(previous))
        {
            // Scroll amount: opposite to the finger, in viewport CSS px.
            self.touch_pan(event.position, now, (before.0 - now.0, before.1 - now.1));
        }
        self.send_touch("touchmove", page_id, event.position);
        cx.notify();
    }

    fn touch_ended(&mut self, event: &TouchEvent, cancelled: bool, cx: &mut Context<Self>) {
        let Some(finger) = self.touches.finish(event.id) else {
            return;
        };
        let last = self.touches.is_idle();
        let single = !self.touches.spent;
        let long_press = !cancelled && single && !finger.moved && finger.started.elapsed() >= LONG_PRESS;
        if self.touches.fingers.len() < 2 {
            self.touches.pinch = None;
        }
        if last && let Some(at) = self.css_point(event.position) {
            if single && !cancelled {
                let (vx, vy) = Touches::scroll_velocity(&finger);
                let zoom = self.zoom.max(1e-3);
                self.compositor_touch_css(CompositorPhase::Ended, at, (0.0, 0.0), (vx / zoom, vy / zoom));
            } else {
                self.compositor_touch_css(CompositorPhase::Cancelled, at, (0.0, 0.0), (0.0, 0.0));
            }
        }
        // A long press opens the context menu instead of tapping: the page sees a cancel.
        let name = if cancelled || long_press { "touchcancel" } else { "touchend" };
        self.send_touch(name, finger.page_id, event.position);
        if long_press && let Some((x, y)) = self.css_point(event.position) {
            let (reply, target) = tokio::sync::oneshot::channel();
            self.send(TabCommand::Inspect { x, y, reply });
            cx.emit(SurfaceEvent::ContextMenu {
                position: event.position,
                target: std::rc::Rc::new(std::cell::RefCell::new(Some(target))),
            });
        }
        if last {
            self.touches.spent = false;
            self.touches.pinch = None;
        }
        cx.notify();
    }

    /// Pans by `delta` (scroll amount, viewport CSS px). The compositor scrolls at once and
    /// reports whether the page must scroll too (`drain_compositor_events`); without a drawing
    /// compositor the page scrolls from a wheel input.
    fn touch_pan(&mut self, position: Point<Pixels>, at: (f64, f64), delta: (f64, f64)) {
        if delta == (0.0, 0.0) {
            return;
        }
        if self.compositor.as_ref().is_some_and(|compositor| compositor.is_drawing()) {
            self.compositor_touch_css(CompositorPhase::Moved, at, delta, (0.0, 0.0));
        } else if let Some((document, at)) = self.viewport_input_position(position) {
            self.send(TabCommand::Wheel(self.touch_wheel(document, at, delta)));
        }
    }

    /// The page scrolls by `delta` as a precise wheel input.
    pub(super) fn touch_wheel(
        &self,
        document: aries_core::RendererDocumentLifecycleIdentity,
        at: (f64, f64),
        delta: (f64, f64),
    ) -> RendererViewportWheelInput {
        RendererViewportWheelInput {
            document,
            viewport_revision: self.revision,
            position: at,
            buttons: self.buttons,
            delta,
            modifiers: 0,
            phase: RendererViewportWheelPhase::Unspecified,
            precise: true,
        }
    }

    fn compositor_touch(&mut self, phase: CompositorPhase, position: Point<Pixels>, delta: (f64, f64), velocity: (f64, f64)) {
        if let Some(at) = self.css_point(position) {
            self.compositor_touch_css(phase, at, delta, velocity);
        }
    }

    fn compositor_touch_css(&mut self, phase: CompositorPhase, at: (f64, f64), delta: (f64, f64), velocity: (f64, f64)) {
        let Some(compositor) = self.compositor.as_ref().filter(|compositor| compositor.is_drawing()) else {
            return;
        };
        compositor.input(aries_compositor::InputEvent::Touch {
            phase,
            position: aries_compositor::Point::new(at.0 as f32, at.1 as f32),
            delta: aries_compositor::Point::new(delta.0 as f32, delta.1 as f32),
            velocity: aries_compositor::Point::new(velocity.0 as f32, velocity.1 as f32),
        });
        self.last_input.set(std::time::Instant::now());
    }

    /// Sends one contact event to the page (TouchEvent and the matching PointerEvent).
    fn send_touch(&self, name: &'static str, page_id: i32, position: Point<Pixels>) {
        let Some((document, (x, y))) = self.viewport_input_position(position) else {
            return;
        };
        self.send(TabCommand::Touch(TouchInput {
            document,
            viewport_revision: self.revision,
            event: name,
            point: (page_id, x, y),
        }));
    }
}
