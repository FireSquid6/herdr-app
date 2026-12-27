use browser_surface::{Damage, Layout, ToHelper, memory::Reader};
use gpui::{Bounds, DevicePixels, LivePicture, LivePixels, Size, point, size};
use std::{
    fmt,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use super::outbox::Outbox;

static NEXT: AtomicU64 = AtomicU64::new(1);

struct Buffers {
    surface: u64,
    scale: f32,
    reader: Arc<Reader>,
}

struct Frame {
    surface: u64,
    slot: u32,
    damage: Damage,
    painted: u64,
    reader: Arc<Reader>,
}

#[derive(Default)]
struct Held {
    buffers: Option<Buffers>,
    sequence: u64,
    shown: Option<Frame>,
    pending: Option<Frame>,
    uploads: u64,
    suspended: bool,
}

pub struct Frames {
    id: u64,
    outbox: Arc<Outbox>,
    held: Mutex<Held>,
}

impl fmt::Debug for Frames {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Frames").field("id", &self.id).finish_non_exhaustive()
    }
}

fn now() -> u64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

fn device_size(layout: Layout) -> Size<DevicePixels> {
    size(DevicePixels(layout.width as i32), DevicePixels(layout.height as i32))
}

impl Frames {
    pub fn new(outbox: Arc<Outbox>) -> Self {
        Self { id: NEXT.fetch_add(1, Ordering::Relaxed), outbox, held: Mutex::default() }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn release(&self, frame: &Frame) {
        self.outbox.push(ToHelper::Release { surface: frame.surface, slot: frame.slot });
    }

    pub fn use_buffers(&self, surface: u64, scale: f32, reader: Reader) -> bool {
        let mut held = self.held();
        if held.buffers.as_ref().is_some_and(|buffers| surface < buffers.surface) {
            return false;
        }
        held.buffers = Some(Buffers { surface, scale, reader: Arc::new(reader) });
        true
    }

    pub fn arrive(&self, surface: u64, sequence: u64, slot: u32, damage: Damage, painted: u64) -> Result<bool, &'static str> {
        let mut held = self.held();
        let buffers = held.buffers.as_ref().ok_or("a frame came before its memory")?;
        let layout = buffers.reader.layout();
        if surface != buffers.surface || sequence <= held.sequence || slot >= layout.slots || !layout.contains(damage) {
            return Err("a frame did not match its memory");
        }
        let lent = |frame: &Option<Frame>| frame.as_ref().is_some_and(|frame| frame.surface == surface && frame.slot == slot);
        if lent(&held.shown) || lent(&held.pending) {
            return Err("a frame reused memory that is still in use");
        }
        let mut frame = Frame { surface, slot, damage, painted, reader: buffers.reader.clone() };
        held.sequence = sequence;
        let superseded = held.pending.take();
        if let Some(before) = &superseded {
            frame.damage = if before.surface == surface { frame.damage.union(before.damage) } else { layout.whole() };
            self.release(before);
        }
        held.pending = Some(frame);
        Ok(superseded.is_none())
    }

    pub fn uploads(&self) -> u64 {
        self.held().uploads
    }

    pub fn suspend_if_unseen(&self, uploads: u64) -> bool {
        let mut held = self.held();
        if held.uploads == uploads && held.pending.is_some() && !held.suspended {
            held.suspended = true;
            self.outbox.push(ToHelper::Visible { visible: false });
        }
        held.pending.is_some() && !held.suspended
    }

    pub fn scale(&self) -> Option<f32> {
        self.held().buffers.as_ref().map(|buffers| buffers.scale)
    }

    pub fn is_empty(&self) -> bool {
        let held = self.held();
        held.shown.is_none() && held.pending.is_none()
    }
}

impl LivePicture for Frames {
    fn id(&self) -> u64 {
        self.id
    }

    fn upload(&self, kept: Option<Size<DevicePixels>>, write: &mut dyn FnMut(LivePixels<'_>)) {
        let mut held = self.held();
        if held.suspended {
            held.suspended = false;
            self.outbox.push(ToHelper::Visible { visible: true });
        }
        let fresh = held.pending.take();
        let arrived = fresh.is_some();
        if let Some(fresh) = fresh {
            if let Some(before) = held.shown.replace(fresh) {
                self.release(&before);
            }
            held.uploads += 1;
        }
        let Some(frame) = &held.shown else { return };
        let layout = frame.reader.layout();
        let size = device_size(layout);
        if !arrived && kept == Some(size) {
            return;
        }
        let Some(bytes) = frame.reader.slot(frame.slot) else { return };
        let started = now();
        write(LivePixels {
            size,
            bytes_per_row: layout.stride,
            damage: Bounds {
                origin: point(DevicePixels(frame.damage.x as i32), DevicePixels(frame.damage.y as i32)),
                size: gpui::size(DevicePixels(frame.damage.width as i32), DevicePixels(frame.damage.height as i32)),
            },
            bytes,
        });
        if arrived {
            let done = now();
            tracing::trace!(
                target: "browser_frames",
                surface = self.id,
                at = done,
                age = done.saturating_sub(frame.painted),
                upload = done - started,
                area = u64::from(frame.damage.width) * u64::from(frame.damage.height),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_surface::memory::Writer;

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Damage {
        Damage { x, y, width, height }
    }

    fn buffers(frames: &Frames, surface: u64, side: u32, fill: u8) -> Writer {
        let layout = Layout::new(side, side).unwrap();
        let (mut writer, memory) = Writer::create(layout).unwrap();
        for slot in 0..layout.slots {
            let pixels = vec![fill + slot as u8; layout.stride as usize * side as usize];
            assert!(writer.copy(slot, layout.whole(), &pixels));
        }
        assert!(frames.use_buffers(surface, 1.0, Reader::open(&memory, layout).unwrap()));
        writer
    }

    fn upload(frames: &Frames, kept: Option<i32>) -> Vec<(i32, Bounds<DevicePixels>, u8)> {
        let mut seen = Vec::new();
        frames.upload(kept.map(|side| size(DevicePixels(side), DevicePixels(side))), &mut |pixels| {
            seen.push((pixels.size.width.0, pixels.damage, pixels.bytes[0]));
        });
        seen
    }

    fn new() -> (Arc<Outbox>, Frames) {
        let outbox = Arc::new(Outbox::default());
        (outbox.clone(), Frames::new(outbox))
    }

    #[test]
    fn only_the_latest_frame_is_uploaded_with_everything_that_changed() {
        let (outbox, frames) = new();
        let _memory = buffers(&frames, 1, 16, 10);
        assert_eq!(frames.arrive(1, 1, 0, rect(0, 0, 16, 16), 0), Ok(true));
        assert_eq!(upload(&frames, None).len(), 1);
        assert_eq!(frames.arrive(1, 2, 1, rect(1, 1, 2, 2), 0), Ok(true));
        assert_eq!(frames.arrive(1, 3, 2, rect(8, 8, 2, 2), 0), Ok(false));
        let seen = upload(&frames, Some(16));
        assert_eq!(seen.len(), 1);
        let (_, damage, first) = seen[0];
        assert_eq!((damage.origin.x.0, damage.origin.y.0, damage.size.width.0, damage.size.height.0), (1, 1, 9, 9));
        assert_eq!(first, 12);
        assert_eq!(outbox.drain(), [ToHelper::Release { surface: 1, slot: 1 }, ToHelper::Release { surface: 1, slot: 0 }]);
        assert!(upload(&frames, Some(16)).is_empty());
    }

    #[test]
    fn a_lost_texture_is_filled_from_the_frame_still_held() {
        let (outbox, frames) = new();
        let _memory = buffers(&frames, 1, 16, 10);
        frames.arrive(1, 1, 1, rect(0, 0, 16, 16), 0).unwrap();
        upload(&frames, None);
        assert_eq!(upload(&frames, None)[0].2, 11);
        assert!(outbox.drain().is_empty());
    }

    #[test]
    fn frames_that_do_not_match_their_memory_are_refused() {
        let (_, frames) = new();
        assert!(frames.arrive(1, 1, 0, rect(0, 0, 1, 1), 0).is_err());
        let _memory = buffers(&frames, 2, 16, 10);
        assert!(frames.arrive(1, 1, 0, rect(0, 0, 1, 1), 0).is_err());
        assert!(frames.arrive(2, 1, 9, rect(0, 0, 1, 1), 0).is_err());
        assert!(frames.arrive(2, 1, 0, rect(15, 0, 2, 1), 0).is_err());
        frames.arrive(2, 5, 0, rect(0, 0, 16, 16), 0).unwrap();
        assert!(frames.arrive(2, 5, 1, rect(0, 0, 1, 1), 0).is_err());
        assert!(frames.arrive(2, 6, 0, rect(0, 0, 1, 1), 0).is_err());
    }

    #[test]
    fn a_resize_keeps_the_old_picture_until_the_new_one_is_ready() {
        let (outbox, frames) = new();
        let _small = buffers(&frames, 1, 16, 10);
        frames.arrive(1, 1, 0, rect(0, 0, 16, 16), 0).unwrap();
        upload(&frames, None);
        let _large = buffers(&frames, 2, 32, 40);
        assert_eq!(upload(&frames, None)[0].0, 16);
        frames.arrive(2, 2, 0, rect(0, 0, 32, 32), 0).unwrap();
        assert_eq!(upload(&frames, Some(16))[0].0, 32);
        assert_eq!(outbox.drain(), [ToHelper::Release { surface: 1, slot: 0 }]);
    }

    #[test]
    fn a_picture_nobody_draws_is_suspended_until_it_is_drawn_again() {
        let (outbox, frames) = new();
        let _memory = buffers(&frames, 1, 16, 10);
        frames.arrive(1, 1, 0, rect(0, 0, 16, 16), 0).unwrap();
        assert!(frames.suspend_if_unseen(1));
        assert!(outbox.drain().is_empty());
        assert!(!frames.suspend_if_unseen(0));
        assert!(!frames.suspend_if_unseen(0));
        assert_eq!(outbox.drain(), [ToHelper::Visible { visible: false }]);
        upload(&frames, None);
        assert_eq!(outbox.drain(), [ToHelper::Visible { visible: true }]);
        assert!(!frames.suspend_if_unseen(1));
        assert!(outbox.drain().is_empty());
    }
}
