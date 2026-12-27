use crate::frame::Damage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Free,
    Lent,
}

#[derive(Debug)]
pub struct Slots {
    slots: Vec<Slot>,
    missed: Vec<Option<Damage>>,
}

impl Slots {
    pub fn new(count: u32, whole: Damage) -> Self {
        let count = count as usize;
        Self { slots: vec![Slot::Free; count], missed: vec![Some(whole); count] }
    }

    pub fn note(&mut self, damage: Damage) {
        for missed in &mut self.missed {
            *missed = Some(missed.map_or(damage, |before| before.union(damage)));
        }
    }

    pub fn lend(&mut self) -> Option<(u32, Damage)> {
        let index = (0..self.slots.len()).find(|&index| self.slots[index] == Slot::Free && self.missed[index].is_some())?;
        self.slots[index] = Slot::Lent;
        Some((index as u32, self.missed[index].take()?))
    }

    pub fn release(&mut self, index: u32) -> bool {
        match self.slots.get_mut(index as usize) {
            Some(slot @ Slot::Lent) => {
                *slot = Slot::Free;
                true
            }
            _ => false,
        }
    }

    pub fn lent(&self) -> usize {
        self.slots.iter().filter(|slot| **slot == Slot::Lent).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: Damage = Damage { x: 0, y: 0, width: 10, height: 10 };
    const CORNER: Damage = Damage { x: 9, y: 9, width: 1, height: 1 };

    #[test]
    fn a_slot_in_use_is_never_lent_again() {
        let mut slots = Slots::new(3, WHOLE);
        let lent: Vec<u32> = (0..3).map(|_| slots.lend().unwrap().0).collect();
        assert_eq!(lent, [0, 1, 2]);
        slots.note(CORNER);
        assert_eq!(slots.lend(), None);
        assert!(slots.release(1));
        assert!(!slots.release(1));
        assert!(!slots.release(77));
        assert_eq!(slots.lend(), Some((1, CORNER)));
        assert_eq!(slots.lent(), 3);
    }

    #[test]
    fn a_returned_slot_catches_up_on_all_missed_damage() {
        let mut slots = Slots::new(2, WHOLE);
        assert_eq!(slots.lend(), Some((0, WHOLE)));
        slots.note(CORNER);
        slots.note(Damage { x: 0, y: 9, width: 1, height: 1 });
        slots.release(0);
        assert_eq!(slots.lend(), Some((0, Damage { x: 0, y: 9, width: 10, height: 1 })));
    }
}
