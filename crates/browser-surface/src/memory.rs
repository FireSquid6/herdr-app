use crate::frame::{Damage, Layout};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr::NonNull,
};

const REQUIRED_SEALS: libc::c_int = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;

struct Mapping {
    start: NonNull<u8>,
    length: usize,
}

unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    fn new(fd: &OwnedFd, length: usize, protection: libc::c_int) -> io::Result<Self> {
        let start = unsafe { libc::mmap(std::ptr::null_mut(), length, protection, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if start == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { start: NonNull::new(start.cast()).ok_or_else(|| io::Error::other("mapped at zero"))?, length })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.start.as_ptr().cast(), self.length) };
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub struct Writer {
    mapping: Mapping,
    layout: Layout,
    slot_len: usize,
}

impl Writer {
    pub fn create(layout: Layout) -> io::Result<(Self, OwnedFd)> {
        let (slot_len, total) = layout.slot_len().zip(layout.total_len()).ok_or_else(|| invalid("invalid surface size"))?;
        let raw = unsafe { libc::memfd_create(c"herdr-browser".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        if unsafe { libc::ftruncate(raw, total as libc::off_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mapping = Mapping::new(&fd, total, libc::PROT_READ | libc::PROT_WRITE)?;
        if unsafe { libc::fcntl(raw, libc::F_ADD_SEALS, REQUIRED_SEALS | libc::F_SEAL_FUTURE_WRITE) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((Self { mapping, layout, slot_len }, fd))
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    pub fn copy(&mut self, slot: u32, damage: Damage, pixels: &[u8]) -> bool {
        if slot >= self.layout.slots || !self.layout.contains(damage) || pixels.len() != self.slot_len {
            return false;
        }
        let stride = self.layout.stride as usize;
        let row = damage.width as usize * 4;
        for y in damage.y as usize..(damage.y + damage.height) as usize {
            let offset = y * stride + damage.x as usize * 4;
            unsafe {
                let to = self.mapping.start.as_ptr().add(slot as usize * self.slot_len + offset);
                std::ptr::copy_nonoverlapping(pixels[offset..offset + row].as_ptr(), to, row);
            }
        }
        true
    }

    pub fn overlay(&mut self, slot: u32, area: Damage, pixels: &[u8], width: u32) -> bool {
        let stride = self.layout.stride as usize;
        let from = width as usize * 4;
        let row = area.width as usize * 4;
        if slot >= self.layout.slots || !self.layout.contains(area) || row > from || pixels.len() < from * area.height as usize {
            return false;
        }
        for y in 0..area.height as usize {
            let offset = slot as usize * self.slot_len + (area.y as usize + y) * stride + area.x as usize * 4;
            unsafe {
                std::ptr::copy_nonoverlapping(pixels[y * from..y * from + row].as_ptr(), self.mapping.start.as_ptr().add(offset), row);
            }
        }
        true
    }
}

pub struct Reader {
    mapping: Mapping,
    layout: Layout,
    slot_len: usize,
}

impl Reader {
    pub fn open(fd: &OwnedFd, layout: Layout) -> io::Result<Self> {
        let (slot_len, total) = layout.slot_len().zip(layout.total_len()).ok_or_else(|| invalid("invalid surface size"))?;
        let seals = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) };
        if seals < 0 || seals & REQUIRED_SEALS != REQUIRED_SEALS {
            return Err(invalid("surface memory is not sealed"));
        }
        let mut status = unsafe { std::mem::zeroed::<libc::stat>() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut status) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if usize::try_from(status.st_size).ok() != Some(total) {
            return Err(invalid("surface memory has the wrong size"));
        }
        Ok(Self { mapping: Mapping::new(fd, total, libc::PROT_READ)?, layout, slot_len })
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    pub fn slot(&self, slot: u32) -> Option<&[u8]> {
        (slot < self.layout.slots).then(|| unsafe {
            std::slice::from_raw_parts(self.mapping.start.as_ptr().add(slot as usize * self.slot_len), self.slot_len)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_rows_reach_only_their_slot() {
        let layout = Layout::new(4, 3).unwrap();
        let (mut writer, fd) = Writer::create(layout).unwrap();
        let reader = Reader::open(&fd, layout).unwrap();
        let pixels = vec![7; layout.slot_len().unwrap()];
        assert!(writer.copy(1, Damage { x: 1, y: 1, width: 2, height: 1 }, &pixels));
        assert!(reader.slot(0).unwrap().iter().all(|byte| *byte == 0));
        let slot = reader.slot(1).unwrap();
        assert_eq!(slot.iter().filter(|byte| **byte == 7).count(), 8);
        assert!(slot[20..28].iter().all(|byte| *byte == 7));
        assert!(reader.slot(3).is_none());
        assert!(!writer.copy(3, layout.whole(), &pixels));
        assert!(!writer.copy(0, layout.whole(), &pixels[1..]));
        assert!(!writer.copy(0, Damage { x: 3, y: 0, width: 2, height: 1 }, &pixels));
        assert!(writer.overlay(2, Damage { x: 2, y: 2, width: 2, height: 1 }, &[9; 12], 3));
        assert_eq!(&reader.slot(2).unwrap()[36..], [0, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9]);
        assert!(!writer.overlay(2, Damage { x: 2, y: 2, width: 2, height: 1 }, &[9; 4], 1));
    }

    #[test]
    fn mismatched_or_unsealed_memory_is_refused() {
        let layout = Layout::new(4, 3).unwrap();
        let (_writer, fd) = Writer::create(layout).unwrap();
        assert!(Reader::open(&fd, Layout::new(4, 4).unwrap()).is_err());
        assert!(Reader::open(&fd, Layout { slots: 0, ..layout }).is_err());
        let raw = unsafe { libc::memfd_create(c"plain".as_ptr(), libc::MFD_CLOEXEC) };
        let plain = unsafe { OwnedFd::from_raw_fd(raw) };
        assert_eq!(unsafe { libc::ftruncate(raw, layout.total_len().unwrap() as libc::off_t) }, 0);
        assert!(Reader::open(&plain, layout).is_err());
    }

    #[test]
    fn the_receiver_cannot_map_the_memory_for_writing() {
        let layout = Layout::new(4, 3).unwrap();
        let (_writer, fd) = Writer::create(layout).unwrap();
        assert!(Mapping::new(&fd, layout.total_len().unwrap(), libc::PROT_READ | libc::PROT_WRITE).is_err());
    }
}
