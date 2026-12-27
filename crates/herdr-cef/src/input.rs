use crate::page::Page;
use browser_surface::{
    ToHelper,
    message::{Button, Point},
};
use cef::*;
use std::sync::MutexGuard;

struct Drag {
    data: DragData,
    allowed: DragOperationsMask,
    inside: bool,
}

const NOWHERE: Range = Range { from: u32::MAX, to: u32::MAX };

#[derive(Default)]
pub struct Pointer {
    pressed: u32,
    last: Option<Point>,
    armed: bool,
    drag: Option<Drag>,
    effect: u32,
    composing: bool,
}

unsafe impl Send for Pointer {}

fn pointer(page: &Page) -> MutexGuard<'_, Pointer> {
    page.input.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn mouse(at: &Point) -> MouseEvent {
    MouseEvent { x: at.x, y: at.y, modifiers: at.flags }
}

fn button_type(button: Button) -> MouseButtonType {
    match button {
        Button::Left => MouseButtonType::LEFT,
        Button::Middle => MouseButtonType::MIDDLE,
        Button::Right => MouseButtonType::RIGHT,
    }
}

const fn bit(button: Button) -> u32 {
    1 << button as u32
}

pub fn begin_drag(page: &Page, data: &mut DragData, allowed: DragOperationsMask) -> bool {
    let mut pointer = pointer(page);
    if !std::mem::take(&mut pointer.armed) || pointer.drag.is_some() || data.is_file() != 0 {
        return false;
    }
    let mut paths = CefStringList::new();
    if data.file_paths(Some(&mut paths)) != 0 {
        return false;
    }
    let Some(copy) = ImplDragData::clone(data) else { return false };
    copy.reset_file_contents();
    pointer.drag = Some(Drag { data: copy, allowed, inside: false });
    true
}

pub fn drag_effect(page: &Page, operation: DragOperationsMask) {
    pointer(page).effect = operation.as_ref().0;
}

fn drag_to(page: &Page, host: &BrowserHost, at: &Point, left: bool) -> bool {
    let Some(mut drag) = pointer(page).drag.take() else { return false };
    let event = mouse(at);
    match (drag.inside, !left) {
        (true, true) => host.drag_target_drag_over(Some(&event), drag.allowed),
        (false, true) => {
            pointer(page).effect = 0;
            host.drag_target_drag_enter(Some(&mut drag.data), Some(&event), drag.allowed);
            host.drag_target_drag_over(Some(&event), drag.allowed);
        }
        (true, false) => host.drag_target_drag_leave(),
        (false, false) => {}
    }
    drag.inside = !left;
    pointer(page).drag = Some(drag);
    true
}

fn end_drag(page: &Page, host: &BrowserHost, at: Option<&Point>) -> bool {
    let (drag, effect) = {
        let mut pointer = pointer(page);
        (pointer.drag.take(), std::mem::take(&mut pointer.effect))
    };
    let Some(drag) = drag else { return false };
    let effect = effect & drag.allowed.as_ref().0;
    match at.filter(|_| drag.inside && effect != 0) {
        Some(at) => {
            host.drag_target_drop(Some(&mouse(at)));
            host.drag_source_ended_at(at.x, at.y, DragOperationsMask::from(sys::cef_drag_operations_mask_t(effect)));
        }
        None if drag.inside => host.drag_target_drag_leave(),
        None => {}
    }
    host.drag_source_system_drag_ended();
    true
}

pub fn reset(page: &Page, host: &BrowserHost) {
    end_drag(page, host, None);
    let before = std::mem::take(&mut *pointer(page));
    if before.pressed != 0 {
        host.send_capture_lost_event();
    }
    if before.composing {
        host.ime_cancel_composition();
    }
    if let Some(at) = before.last {
        host.send_mouse_move_event(Some(&mouse(&Point { flags: 0, ..at })), 1);
    }
}

fn key(down: bool, code: i32, character: u16, flags: u32) -> KeyEvent {
    KeyEvent {
        type_: if down { KeyEventType::RAWKEYDOWN } else { KeyEventType::KEYUP },
        windows_key_code: code,
        native_key_code: 0,
        character,
        unmodified_character: character,
        modifiers: flags,
        is_system_key: 0,
        ..Default::default()
    }
}

pub fn handle(page: &Page, host: &BrowserHost, message: ToHelper) {
    match message {
        ToHelper::Move { at, left } => {
            let held = {
                let mut pointer = pointer(page);
                pointer.last = (!left).then_some(at);
                pointer.pressed != 0
            };
            if !drag_to(page, host, &at, left) {
                host.send_mouse_move_event(Some(&mouse(&at)), i32::from(left && !held));
            }
        }
        ToHelper::Down { at, button, clicks } => {
            {
                let mut pointer = pointer(page);
                pointer.last = Some(at);
                pointer.pressed |= bit(button);
                pointer.armed = button == Button::Left;
            }
            host.send_mouse_click_event(Some(&mouse(&at)), button_type(button), 0, clicks);
        }
        ToHelper::Up { at, button, clicks } => {
            let owned = {
                let mut pointer = pointer(page);
                let owned = pointer.pressed & bit(button) != 0;
                pointer.pressed &= !bit(button);
                pointer.armed &= button != Button::Left;
                owned
            };
            if owned && !(button == Button::Left && end_drag(page, host, Some(&at))) {
                host.send_mouse_click_event(Some(&mouse(&at)), button_type(button), 1, clicks);
            }
        }
        ToHelper::Wheel { at, dx, dy } => host.send_mouse_wheel_event(Some(&mouse(&at)), dx, dy),
        ToHelper::CaptureLost => reset(page, host),
        ToHelper::Focus { focused } => {
            if !focused {
                reset(page, host);
            }
            host.set_focus(i32::from(focused));
        }
        ToHelper::Key { down, code, character, flags } => {
            if code != 0 {
                host.send_key_event(Some(&key(down, code, character, flags)));
            }
            if down && character != 0 {
                host.send_key_event(Some(&KeyEvent { type_: KeyEventType::CHAR, windows_key_code: character.into(), ..key(true, code, character, flags) }));
            }
        }
        ToHelper::Text { text } => {
            pointer(page).composing = false;
            host.ime_commit_text(Some(&text.as_str().into()), Some(&NOWHERE), 0);
        }
        ToHelper::Compose { text, start, end } => {
            pointer(page).composing = true;
            let underline = CompositionUnderline {
                size: size_of::<sys::cef_composition_underline_t>(),
                range: Range { from: 0, to: text.encode_utf16().count() as u32 },
                color: 0xff00_0000,
                ..Default::default()
            };
            host.ime_set_composition(Some(&text.as_str().into()), Some(&[underline]), Some(&NOWHERE), Some(&Range { from: start, to: end }));
        }
        ToHelper::CancelCompose if std::mem::take(&mut pointer(page).composing) => host.ime_cancel_composition(),
        _ => {}
    }
}
