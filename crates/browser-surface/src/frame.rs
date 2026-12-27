use serde::{Deserialize, Serialize};

pub const MAX_SIDE: u32 = 8192;
pub const SLOTS: u32 = 3;
pub const BYTES_PER_PIXEL: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Damage {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Damage {
    pub fn union(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Self { x, y, width: right - x, height: bottom - y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub slots: u32,
}

impl Layout {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let layout = Self { width, height, stride: width.checked_mul(BYTES_PER_PIXEL)?, slots: SLOTS };
        layout.slot_len().map(|_| layout)
    }

    pub fn slot_len(&self) -> Option<usize> {
        let sides = 1..=MAX_SIDE;
        if !sides.contains(&self.width) || !sides.contains(&self.height) || self.stride < self.width.checked_mul(BYTES_PER_PIXEL)? {
            return None;
        }
        if self.stride > MAX_SIDE * BYTES_PER_PIXEL || !(1..=SLOTS).contains(&self.slots) {
            return None;
        }
        usize::try_from(self.stride).ok()?.checked_mul(usize::try_from(self.height).ok()?)
    }

    pub fn total_len(&self) -> Option<usize> {
        self.slot_len()?.checked_mul(usize::try_from(self.slots).ok()?)
    }

    pub fn whole(&self) -> Damage {
        Damage { x: 0, y: 0, width: self.width, height: self.height }
    }

    pub fn contains(&self, damage: Damage) -> bool {
        damage.width > 0
            && damage.height > 0
            && damage.x.checked_add(damage.width).is_some_and(|right| right <= self.width)
            && damage.y.checked_add(damage.height).is_some_and(|bottom| bottom <= self.height)
    }

    pub fn clamp(&self, x: i32, y: i32, width: i32, height: i32) -> Option<Damage> {
        let left = i64::from(x).clamp(0, self.width.into());
        let top = i64::from(y).clamp(0, self.height.into());
        let right = (i64::from(x) + i64::from(width)).clamp(left, self.width.into());
        let bottom = (i64::from(y) + i64::from(height)).clamp(top, self.height.into());
        (right > left && bottom > top)
            .then(|| Damage { x: left as u32, y: top as u32, width: (right - left) as u32, height: (bottom - top) as u32 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_reject_overflow_and_undersized_strides() {
        assert_eq!(Layout::new(2, 3).unwrap().total_len(), Some(2 * 4 * 3 * 3));
        assert!(Layout::new(0, 1).is_none());
        assert!(Layout::new(MAX_SIDE + 1, 1).is_none());
        assert!(Layout::new(u32::MAX, u32::MAX).is_none());
        let good = Layout::new(10, 10).unwrap();
        for bad in [Layout { stride: 39, ..good }, Layout { stride: u32::MAX, ..good }, Layout { slots: 0, ..good }, Layout { slots: 99, ..good }] {
            assert_eq!(bad.total_len(), None, "{bad:?}");
        }
    }

    #[test]
    fn damage_stays_inside_the_frame() {
        let layout = Layout::new(100, 50).unwrap();
        assert!(layout.contains(layout.whole()));
        assert!(!layout.contains(Damage { x: 1, ..layout.whole() }));
        assert!(!layout.contains(Damage { x: u32::MAX, y: 0, width: 2, height: 1 }));
        assert!(!layout.contains(Damage { x: 0, y: 0, width: 0, height: 1 }));
        assert_eq!(layout.clamp(-10, 40, 20, 100), Some(Damage { x: 0, y: 40, width: 10, height: 10 }));
        assert_eq!(layout.clamp(200, 0, 10, 10), None);
        assert_eq!(layout.clamp(i32::MAX, 0, i32::MAX, 10), None);
    }

    #[test]
    fn joined_damage_covers_both() {
        let first = Damage { x: 5, y: 5, width: 5, height: 5 };
        let second = Damage { x: 0, y: 8, width: 2, height: 10 };
        assert_eq!(first.union(second), Damage { x: 0, y: 5, width: 10, height: 13 });
    }
}
