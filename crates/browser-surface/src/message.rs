use crate::frame::{Damage, Layout};
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const MAX_MESSAGE: usize = 64 * 1024;
pub const MAX_TEXT: usize = 16 * 1024;
pub const MAX_TREE: usize = 4 * 1024 * 1024;

pub mod flags {
    pub const SHIFT: u32 = 1 << 1;
    pub const CONTROL: u32 = 1 << 2;
    pub const ALT: u32 = 1 << 3;
    pub const LEFT_BUTTON: u32 = 1 << 4;
    pub const MIDDLE_BUTTON: u32 = 1 << 5;
    pub const RIGHT_BUTTON: u32 = 1 << 6;
    pub const PLATFORM: u32 = 1 << 7;
    pub const REPEAT: u32 = 1 << 13;
    pub const ALL: u32 = SHIFT | CONTROL | ALT | LEFT_BUTTON | MIDDLE_BUTTON | RIGHT_BUTTON | PLATFORM | REPEAT;
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

impl Geometry {
    pub fn valid(&self) -> bool {
        let sides = 1..=crate::frame::MAX_SIDE;
        self.scale.is_finite() && (0.25..=8.0).contains(&self.scale) && sides.contains(&self.width) && sides.contains(&self.height)
    }

    pub fn pixels(&self) -> Option<(u32, u32)> {
        let side = |logical: u32| (f64::from(logical) * f64::from(self.scale)).round() as u32;
        let (width, height) = (side(self.width), side(self.height));
        Layout::new(width, height).map(|_| (width, height))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
    pub flags: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rectangle {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeAction {
    Focus,
    Press,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToHelper {
    Hello { version: u32, handle: String, pane: String, generation: u64, surface: u64, geometry: Geometry },
    Size { surface: u64, geometry: Geometry },
    Visible { visible: bool },
    Focus { focused: bool },
    Release { surface: u64, slot: u32 },
    Move { at: Point, left: bool },
    Down { at: Point, button: Button, clicks: i32 },
    Up { at: Point, button: Button, clicks: i32 },
    Wheel { at: Point, dx: i32, dy: i32 },
    CaptureLost,
    Key { down: bool, code: i32, character: u16, flags: u32 },
    Text { text: String },
    Compose { text: String, start: u32, end: u32 },
    CancelCompose,
    Accessibility { enabled: bool },
    Act { frame: String, node: i32, action: NodeAction },
}

pub fn pieces(text: &str, most: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut end = rest.len().min(most);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, after) = rest.split_at(end);
        rest = after;
        Some(piece)
    })
}

impl ToHelper {
    pub fn valid(&self) -> bool {
        let point = |at: &Point| at.flags & !flags::ALL == 0;
        match self {
            Self::Hello { geometry, pane, .. } => geometry.valid() && pane.len() <= 64,
            Self::Size { geometry, .. } => geometry.valid(),
            Self::Move { at, .. } | Self::Wheel { at, .. } => point(at),
            Self::Down { at, clicks, .. } | Self::Up { at, clicks, .. } => point(at) && (1..=3).contains(clicks),
            Self::Key { flags, .. } => flags & !flags::ALL == 0,
            Self::Text { text } => text.len() <= MAX_TEXT,
            Self::Compose { text, start, end } => {
                text.len() <= MAX_TEXT && start <= end && *end as usize <= text.encode_utf16().count()
            }
            Self::Act { frame, .. } => frame.len() <= 128,
            _ => true,
        }
    }

    pub fn absorb(&mut self, next: &Self) -> bool {
        match (self, next) {
            (Self::Move { at, left }, Self::Move { at: later, left: leaves }) if at.flags == later.flags => {
                *at = *later;
                *left = *leaves;
                true
            }
            (Self::Wheel { at, dx, dy }, Self::Wheel { at: later, dx: x, dy: y }) if at.flags == later.flags => {
                *at = *later;
                *dx = dx.saturating_add(*x);
                *dy = dy.saturating_add(*y);
                true
            }
            (Self::Size { surface, geometry }, Self::Size { surface: newer, geometry: latest }) => {
                *surface = *newer;
                *geometry = *latest;
                true
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToRenderer {
    Welcome { version: u32 },
    Buffers { surface: u64, layout: Layout, scale: f32 },
    Frame { surface: u64, sequence: u64, slot: u32, damage: Damage, painted: u64 },
    Cursor { cursor: String },
    Caret { rects: Vec<Rectangle> },
    Selection { start: u32, end: u32 },
    Tree { part: u32, parts: u32, text: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32, flags: u32) -> Point {
        Point { x, y: 0, flags }
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let text = "aé漢".repeat(40);
        let cut: Vec<&str> = pieces(&text, 8).collect();
        assert!(cut.iter().all(|piece| !piece.is_empty() && piece.len() <= 8));
        assert_eq!(cut.concat(), text);
        assert_eq!(pieces("", 8).count(), 0);
    }

    #[test]
    fn only_neighbouring_compatible_motion_merges() {
        let mut move_event = ToHelper::Move { at: at(1, 0), left: false };
        assert!(move_event.absorb(&ToHelper::Move { at: at(5, 0), left: false }));
        assert_eq!(move_event, ToHelper::Move { at: at(5, 0), left: false });
        assert!(!move_event.absorb(&ToHelper::Move { at: at(6, flags::LEFT_BUTTON), left: false }));
        assert!(!move_event.absorb(&ToHelper::Wheel { at: at(6, 0), dx: 0, dy: 1 }));
        let mut wheel = ToHelper::Wheel { at: at(1, 0), dx: 0, dy: i32::MAX };
        assert!(wheel.absorb(&ToHelper::Wheel { at: at(1, 0), dx: 2, dy: 3 }));
        assert_eq!(wheel, ToHelper::Wheel { at: at(1, 0), dx: 2, dy: i32::MAX });
        let mut key = ToHelper::Text { text: "a".into() };
        assert!(!key.absorb(&ToHelper::Text { text: "b".into() }));
    }

    #[test]
    fn malformed_messages_are_refused() {
        let geometry = Geometry { width: 800, height: 600, scale: 1.25 };
        assert_eq!(geometry.pixels(), Some((1000, 750)));
        for bad in [f32::NAN, f32::INFINITY, 0.0, -1.0, 100.0] {
            assert!(!ToHelper::Size { surface: 1, geometry: Geometry { scale: bad, ..geometry } }.valid());
        }
        assert!(!ToHelper::Size { surface: 1, geometry: Geometry { width: 0, ..geometry } }.valid());
        assert!(!ToHelper::Move { at: at(0, 1 << 31), left: false }.valid());
        assert!(!ToHelper::Down { at: at(0, 0), button: Button::Left, clicks: 0 }.valid());
        assert!(!ToHelper::Text { text: "x".repeat(MAX_TEXT + 1) }.valid());
        assert!(ToHelper::Compose { text: "é😀".into(), start: 0, end: 3 }.valid());
        assert!(!ToHelper::Compose { text: "é😀".into(), start: 0, end: 4 }.valid());
        assert!(!ToHelper::Compose { text: "ab".into(), start: 2, end: 1 }.valid());
    }
}
