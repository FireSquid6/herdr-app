use super::{BrowserPane, key_modifiers, pointer_modifiers};
use crate::browser::bridge::ContentDrag;
use cef::{DragOperationsMask, ImplBrowserHost, MouseButtonType};
use gpui::{
    Bounds, ClipboardItem, Context, DispatchPhase, ElementInputHandler, EntityInputHandler, Hitbox,
    Modifiers, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, UTF16Selection, Window, point, px, size,
};
use std::{ops::Range, sync::atomic::Ordering};

// CEF's C entry points require a non-null range even on Linux, where Blink
// replaces the current selection/composition instead of an explicit range.
const IMPLICIT_IME_RANGE: cef::Range = cef::Range {
    from: u32::MAX,
    to: u32::MAX,
};

const BUTTONS: [(MouseButton, MouseButtonType); 3] = [
    (MouseButton::Left, MouseButtonType::LEFT),
    (MouseButton::Middle, MouseButtonType::MIDDLE),
    (MouseButton::Right, MouseButtonType::RIGHT),
];

#[derive(Default)]
pub(super) struct Pointer {
    // Nonzero entries own the corresponding release, with the press's click count.
    pressed: [i32; BUTTONS.len()],
    last: Option<(Point<Pixels>, Modifiers)>,
    hovered: bool,
    drag: Option<ContentDrag>,
    entered: bool,
}

impl Pointer {
    fn button_index(button: MouseButton) -> Option<usize> {
        BUTTONS
            .iter()
            .position(|(candidate, _)| *candidate == button)
    }

    fn captured(&self) -> bool {
        self.pressed.iter().any(|count| *count != 0)
    }

    pub(super) fn flags(&self, modifiers: &Modifiers) -> u32 {
        BUTTONS.iter().zip(self.pressed).fold(
            key_modifiers(modifiers),
            |flags, ((button, _), count)| {
                if count == 0 {
                    flags
                } else {
                    flags | pointer_modifiers(modifiers, Some(*button))
                }
            },
        )
    }
}

impl BrowserPane {
    fn local_host(&self) -> Option<cef::BrowserHost> {
        if !self.visible || self.options.remote || self.shared.closed.load(Ordering::Acquire) {
            return None;
        }
        self.input_host()
    }

    pub(super) fn pointer_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = Pointer::button_index(event.button) else {
            return;
        };
        if !self.visible || self.closed {
            return;
        }
        self.reconcile_editing_generation();
        self.user_takeover(cx);
        self.cancel_ime();
        if self.abandon_clipboard() {
            self.refresh_chrome(cx);
        }
        self.dismiss_context(cx);
        self.page_focus.focus(window, cx);
        let Some(host) = self.local_host() else {
            return;
        };
        self.shared.editing_active.store(true, Ordering::Release);
        host.set_focus(1);
        self.pointer.last = Some((event.position, event.modifiers));
        self.pointer.hovered = true;
        let count = event.click_count.max(1) as i32;
        self.pointer.pressed[index] = count;
        if event.button == MouseButton::Left {
            self.arm_files(window);
            self.shared.drag_armed.store(true, Ordering::Release);
        }
        let mouse = self.mouse(event.position, self.pointer.flags(&event.modifiers));
        host.send_mouse_click_event(Some(&mouse), BUTTONS[index].1, 0, count);
        cx.stop_propagation();
    }

    pub(super) fn paint_local_input(
        &self,
        hitbox: Hitbox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.handle_input(
            &self.page_focus,
            ElementInputHandler::new(hitbox.bounds, cx.entity()),
            cx,
        );
        // Capture in the window's dispatch phase, without making the viewport
        // artificially hovered (drag target enter/leave still needs real hit testing).
        let move_hitbox = hitbox.clone();
        let listener = cx.listener(move |this, event: &MouseMoveEvent, window, cx| {
            let inside = move_hitbox.is_hovered(window) && !cx.has_active_drag();
            if this.pointer_move(event.position, event.modifiers, inside) {
                cx.stop_propagation();
            }
        });
        window.on_mouse_event(move |event, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                listener(event, window, cx);
            }
        });
        let listener = cx.listener(move |this, event: &MouseUpEvent, window, cx| {
            let inside = hitbox.is_hovered(window) && !cx.has_active_drag();
            if this.pointer_up(event, inside) {
                cx.stop_propagation();
            }
        });
        window.on_mouse_event(move |event, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                listener(event, window, cx);
            }
        });
        let listener = cx.listener(|this, _: &MouseExitEvent, _, _| this.cancel_pointer());
        window.on_mouse_event(move |event, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                listener(event, window, cx);
            }
        });
    }

    pub(super) fn cancel_local_gesture(&mut self) -> bool {
        if self.options.remote {
            return false;
        }
        let captured = self.pointer.captured();
        self.cancel_pointer();
        self.cancel_ime() || captured
    }

    pub(super) fn pointer_modifiers_changed(&mut self, modifiers: Modifiers) {
        if self.pointer.captured()
            && let Some((position, _)) = self.pointer.last
        {
            self.pointer_move(position, modifiers, self.pointer.hovered);
        }
    }

    pub(super) fn pump_drag(&mut self) {
        if self.pointer.drag.is_none()
            && self.pointer.captured()
            && self
                .shared
                .drag_request
                .lock()
                .is_ok_and(|request| request.is_some())
            && let Some((position, modifiers)) = self.pointer.last
        {
            self.pointer_move(position, modifiers, self.pointer.hovered);
        }
    }

    pub(super) fn cancel_pointer(&mut self) {
        self.shared.drag_armed.store(false, Ordering::Release);
        self.take_drag();
        if let Some(host) = self.local_host() {
            let mouse = self
                .pointer
                .last
                .map(|(position, modifiers)| self.mouse(position, key_modifiers(&modifiers)));
            self.end_drag(&host, mouse.as_ref(), false);
            if self.pointer.captured() {
                host.send_capture_lost_event();
            }
            if self.pointer.hovered && mouse.is_some() {
                host.send_mouse_move_event(mouse.as_ref(), 1);
            }
        }
        self.pointer = Pointer::default();
    }

    fn take_drag(&mut self) {
        if self.pointer.drag.is_none() {
            self.pointer.drag = self
                .shared
                .drag_request
                .lock()
                .ok()
                .and_then(|mut drag| drag.take());
        }
    }

    fn pointer_move(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        inside: bool,
    ) -> bool {
        self.reconcile_editing_generation();
        let Some(host) = self.local_host() else {
            return false;
        };
        let captured = self.pointer.captured();
        self.pointer.last = Some((position, modifiers));
        self.take_drag();
        let mouse = self.mouse(position, self.pointer.flags(&modifiers));
        if let Some(drag) = &mut self.pointer.drag {
            match (self.pointer.entered, inside) {
                (true, true) => host.drag_target_drag_over(Some(&mouse), drag.allowed),
                (false, true) => {
                    // Don't reuse a drop effect from a previous target after reentering.
                    self.shared.drag_effect.store(0, Ordering::Release);
                    host.drag_target_drag_enter(Some(&mut drag.data), Some(&mouse), drag.allowed);
                    host.drag_target_drag_over(Some(&mouse), drag.allowed);
                }
                (true, false) => host.drag_target_drag_leave(),
                (false, false) => {}
            }
            self.pointer.entered = inside;
        } else if captured || inside || self.pointer.hovered {
            // Outside motion during a selection is still real motion; send leave only
            // once there is no capture to preserve.
            host.send_mouse_move_event(Some(&mouse), i32::from(!inside && !captured));
        }
        self.pointer.hovered = inside;
        captured
    }

    fn pointer_up(&mut self, event: &MouseUpEvent, inside: bool) -> bool {
        self.reconcile_editing_generation();
        let Some(index) = Pointer::button_index(event.button) else {
            return false;
        };
        let count = std::mem::take(&mut self.pointer.pressed[index]);
        if count == 0 {
            return false;
        }
        if event.button == MouseButton::Left {
            self.shared.drag_armed.store(false, Ordering::Release);
        }
        let Some(host) = self.local_host() else {
            return true;
        };
        self.take_drag();
        let mouse = self.mouse(event.position, self.pointer.flags(&event.modifiers));
        if event.button == MouseButton::Left && self.pointer.drag.is_some() {
            self.end_drag(&host, Some(&mouse), inside);
        } else {
            host.send_mouse_click_event(Some(&mouse), BUTTONS[index].1, 1, count);
        }
        self.pointer.last = Some((event.position, event.modifiers));
        self.pointer.hovered = inside;
        if !inside && !self.pointer.captured() {
            host.send_mouse_move_event(Some(&mouse), 1);
        }
        true
    }

    fn end_drag(
        &mut self,
        host: &cef::BrowserHost,
        mouse: Option<&cef::MouseEvent>,
        released_inside: bool,
    ) {
        let Some(drag) = self.pointer.drag.take() else {
            return;
        };
        let target = std::mem::take(&mut self.pointer.entered);
        let last_effect = self.shared.drag_effect.swap(0, Ordering::AcqRel);
        let mut effect = DragOperationsMask::default();
        if target && released_inside && mouse.is_some() {
            host.drag_target_drop(mouse);
            effect =
                cef::sys::cef_drag_operations_mask_t(last_effect & drag.allowed.as_ref().0).into();
        } else if target {
            host.drag_target_drag_leave();
        }
        if let Some(mouse) = mouse {
            host.drag_source_ended_at(mouse.x, mouse.y, effect);
        }
        host.drag_source_system_drag_ended();
    }

    pub(super) fn cancel_ime(&mut self) -> bool {
        let was_marked = self.preedit.take().is_some();
        if let Ok(mut bounds) = self.shared.ime_bounds.lock() {
            bounds.clear();
        }
        if was_marked && let Some(host) = self.local_host() {
            host.ime_cancel_composition();
        }
        was_marked
    }

    fn ime_host(&self, window: &Window) -> Option<cef::BrowserHost> {
        if !window.is_window_active()
            || !self.page_focus.is_focused(window)
            || self.editing_generation != self.shared.editing_generation.load(Ordering::Acquire)
        {
            return None;
        }
        self.local_host()
    }
}

impl EntityInputHandler for BrowserPane {
    fn accepts_text_input(&self, window: &mut Window, _: &mut Context<Self>) -> bool {
        self.ime_host(window).is_some()
    }

    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        // The browser does not offer a safe surrounding-text snapshot (e.g. passwords).
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.ime_host(window)?;
        let range = self
            .preedit
            .as_ref()
            .map(|(_, selection)| selection.clone())
            .or_else(|| self.shared.ime_selection.lock().ok()?.clone())?;
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.ime_host(window)?;
        Some(0..self.preedit.as_ref()?.0)
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.cancel_ime();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.ime_host(window) else {
            return;
        };
        if text.is_empty() {
            if range.is_some() {
                self.cancel_ime();
            }
            return;
        }
        self.user_takeover(cx);
        if self.abandon_clipboard() {
            self.refresh_chrome(cx);
        }
        self.preedit = None;
        if let Ok(mut bounds) = self.shared.ime_bounds.lock() {
            bounds.clear();
        }
        host.ime_commit_text(Some(&text.into()), Some(&IMPLICIT_IME_RANGE), 0);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.ime_host(window) else {
            return;
        };
        if text.is_empty() {
            self.cancel_ime();
            return;
        }
        self.user_takeover(cx);
        if self.abandon_clipboard() {
            self.refresh_chrome(cx);
        }
        let length = text.encode_utf16().count();
        let selection = selection.unwrap_or(length..length);
        let start = selection.start.min(length);
        let end = selection.end.clamp(start, length);
        self.preedit = Some((length, start..end));
        let selected = cef::Range {
            from: start as u32,
            to: end as u32,
        };
        let underlines = [cef::CompositionUnderline {
            size: std::mem::size_of::<cef::sys::cef_composition_underline_t>(),
            range: cef::Range {
                from: 0,
                to: length as u32,
            },
            color: 0xff000000,
            ..Default::default()
        }];
        host.ime_set_composition(
            Some(&text.into()),
            Some(&underlines),
            Some(&IMPLICIT_IME_RANGE),
            Some(&selected),
        );
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.ime_host(window)?;
        self.preedit.as_ref()?;
        let rects = self.shared.ime_bounds.lock().ok()?;
        let caret = rects.get(range.start).or_else(|| rects.last())?;
        Some(Bounds::new(
            bounds.origin + point(px(caret.x as f32), px(caret.y as f32)),
            size(px(caret.width.max(1) as f32), px(caret.height as f32)),
        ))
    }

    fn paste(&mut self, _: ClipboardItem, _: &mut Window, _: &mut Context<Self>) {
        // Page paste must use the explicit clipboard shuttle, not this text adapter.
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_input_tracks_each_pressed_button_and_modifiers() {
        use cef::sys::cef_event_flags_t as Flags;
        let mut pointer = Pointer::default();
        let left = Pointer::button_index(MouseButton::Left).unwrap();
        let right = Pointer::button_index(MouseButton::Right).unwrap();
        pointer.pressed[left] = 2;
        pointer.pressed[right] = 1;
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            pointer.flags(&shift),
            Flags::EVENTFLAG_SHIFT_DOWN.0
                | Flags::EVENTFLAG_LEFT_MOUSE_BUTTON.0
                | Flags::EVENTFLAG_RIGHT_MOUSE_BUTTON.0
        );
        assert_eq!(std::mem::take(&mut pointer.pressed[left]), 2);
        assert!(pointer.captured());
        assert_eq!(
            pointer.flags(&Modifiers::default()),
            Flags::EVENTFLAG_RIGHT_MOUSE_BUTTON.0
        );
        pointer.pressed[right] = 0;
        assert!(!pointer.captured());
    }
}
