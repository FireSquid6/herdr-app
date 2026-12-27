use browser_surface::ToHelper;
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex, MutexGuard},
};

const LIMIT: usize = 4096;

#[derive(Default)]
struct Queue {
    messages: VecDeque<ToHelper>,
    closed: bool,
}

#[derive(Default)]
pub struct Outbox {
    queue: Mutex<Queue>,
    changed: Condvar,
}

impl Outbox {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn push(&self, message: ToHelper) {
        let mut queue = self.queue();
        if queue.closed || queue.messages.back_mut().is_some_and(|last| last.absorb(&message)) {
            return;
        }
        if queue.messages.len() == LIMIT {
            queue.closed = true;
        } else {
            queue.messages.push_back(message);
        }
        self.changed.notify_one();
    }

    pub fn next(&self) -> Option<ToHelper> {
        let mut queue = self.queue();
        loop {
            if queue.closed {
                return None;
            }
            if let Some(message) = queue.messages.pop_front() {
                return Some(message);
            }
            queue = self.changed.wait(queue).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub fn close(&self) {
        self.queue().closed = true;
        self.changed.notify_all();
    }

    #[cfg(test)]
    pub fn drain(&self) -> Vec<ToHelper> {
        self.queue().messages.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_surface::message::{Button, Point};

    #[test]
    fn motion_merges_but_never_passes_a_click() {
        let at = |x| Point { x, y: 0, flags: 0 };
        let outbox = Outbox::default();
        outbox.push(ToHelper::Move { at: at(1), left: false });
        outbox.push(ToHelper::Move { at: at(2), left: false });
        outbox.push(ToHelper::Down { at: at(2), button: Button::Left, clicks: 1 });
        outbox.push(ToHelper::Move { at: at(3), left: false });
        assert_eq!(outbox.next(), Some(ToHelper::Move { at: at(2), left: false }));
        assert!(matches!(outbox.next(), Some(ToHelper::Down { .. })));
        assert_eq!(outbox.next(), Some(ToHelper::Move { at: at(3), left: false }));
        outbox.close();
        assert_eq!(outbox.next(), None);
    }

    #[test]
    fn a_helper_that_stops_listening_ends_the_connection() {
        let outbox = Outbox::default();
        for _ in 0..=LIMIT {
            outbox.push(ToHelper::CaptureLost);
        }
        assert_eq!(outbox.next(), None);
    }
}
