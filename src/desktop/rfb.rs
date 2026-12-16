//! Read-only RFB 3.8 over ADM's private socket. Only advertise encodings we parse.
use super::{Socket, dimensions};
use anyhow::{Result, ensure};
use std::io::{Read, Write};

const VERSION: &[u8] = b"RFB 003.008\n";
const DESKTOP_SIZE: i32 = -223;
const RAW: i32 = 0;

pub(super) struct Reader {
    stream: Socket,
    width: u16,
    height: u16,
    pixels: Vec<u8>,
}

fn read<const N: usize>(stream: &mut impl Read) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn number(stream: &mut impl Read) -> Result<u16> {
    Ok(u16::from_be_bytes(read(stream)?))
}

impl Reader {
    pub fn connect(mut stream: Socket) -> Result<Self> {
        ensure!(&read::<12>(&mut stream)? == VERSION, "ADM stream requires RFB 3.8");
        stream.write_all(VERSION)?;
        let count = read::<1>(&mut stream)?[0];
        let mut types = vec![0; count.into()];
        stream.read_exact(&mut types)?;
        ensure!(types.contains(&1), "Unsupported ADM stream security type");
        stream.write_all(&[1])?;
        ensure!(read::<4>(&mut stream)? == [0; 4], "ADM stream refused connection");
        stream.write_all(&[1])?; // Shared view-only connection.
        let (width, height) = (number(&mut stream)?, number(&mut stream)?);
        let _ = read::<16>(&mut stream)?; // Use our own pixel format below.
        let length = u32::from_be_bytes(read(&mut stream)?) as usize;
        ensure!(length <= 4096, "Invalid ADM stream name");
        stream.read_exact(&mut vec![0; length])?;
        // 32-bit little endian true color: Blue, Green, Red, padding (GPUI uses BGRA).
        stream.write_all(&[0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0])?;
        stream.write_all(&[2, 0, 0, 2])?;
        stream.write_all(&RAW.to_be_bytes())?;
        stream.write_all(&DESKTOP_SIZE.to_be_bytes())?;
        let mut reader = Self {
            stream,
            width: 0,
            height: 0,
            pixels: Vec::new(),
        };
        reader.resize(width, height)?;
        reader.request(false)?;
        Ok(reader)
    }

    fn resize(&mut self, width: u16, height: u16) -> Result<()> {
        dimensions(width, height, false)?;
        self.width = width;
        self.height = height;
        self.pixels = vec![0; usize::from(width) * usize::from(height) * 4];
        Ok(())
    }

    fn request(&mut self, incremental: bool) -> Result<()> {
        self.stream.write_all(&[3, u8::from(incremental), 0, 0, 0, 0])?;
        self.stream.write_all(&self.width.to_be_bytes())?;
        self.stream.write_all(&self.height.to_be_bytes())?;
        Ok(())
    }

    fn update(&mut self) -> Result<bool> {
        let _ = read::<1>(&mut self.stream)?;
        let count = number(&mut self.stream)?;
        ensure!(count <= 4096, "Too many display rectangles");
        let mut resized = false;
        for _ in 0..count {
            let x = number(&mut self.stream)?;
            let y = number(&mut self.stream)?;
            let width = number(&mut self.stream)?;
            let height = number(&mut self.stream)?;
            match i32::from_be_bytes(read(&mut self.stream)?) {
                DESKTOP_SIZE => {
                    self.resize(width, height)?;
                    resized = true;
                }
                RAW => read_rect(
                    &mut self.stream,
                    &mut self.pixels,
                    (self.width, self.height),
                    (x, y, width, height),
                )?,
                _ => anyhow::bail!("Unsupported ADM framebuffer encoding"),
            }
        }
        if !resized && count > 0 {
            return Ok(true);
        }
        self.request(!resized)?;
        Ok(false)
    }

    pub fn next_frame(&mut self) -> Result<(u16, u16, &[u8])> {
        loop {
            match read::<1>(&mut self.stream)?[0] {
                0 => {
                    if self.update()? {
                        return Ok((self.width, self.height, &self.pixels));
                    }
                }
                2 => {} // Bell. Never relay guest clipboard to the host.
                3 => {
                    let _ = read::<3>(&mut self.stream)?;
                    let len = u32::from_be_bytes(read(&mut self.stream)?) as u64;
                    ensure!(len <= 1 << 20, "Oversized guest clipboard event");
                    std::io::copy(&mut (&mut self.stream).take(len), &mut std::io::sink())?;
                }
                _ => anyhow::bail!("Unknown ADM stream message"),
            }
        }
    }

    pub fn next_update(&mut self) -> Result<()> {
        self.request(true)
    }
}

fn read_rect(input: &mut impl Read, pixels: &mut [u8], size: (u16, u16), rect: (u16, u16, u16, u16)) -> Result<()> {
    let (x, y, width, height) = rect;
    ensure!(
        x.checked_add(width).is_some_and(|right| right <= size.0)
            && y.checked_add(height).is_some_and(|bottom| bottom <= size.1),
        "Invalid ADM display rectangle"
    );
    for row in usize::from(y)..usize::from(y + height) {
        let offset = (row * usize::from(size.0) + usize::from(x)) * 4;
        let line = &mut pixels[offset..offset + usize::from(width) * 4];
        input.read_exact(line)?;
        for pixel in line.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    Ok(())
}

#[test]
fn damaged_pixels_keep_other_rectangles_and_get_opaque_alpha() {
    let mut pixels = [0; 16];
    read_rect(&mut &[7, 8, 9, 0][..], &mut pixels, (2, 2), (1, 1, 1, 1)).unwrap();
    assert_eq!(&pixels[..12], &[0; 12]);
    assert_eq!(&pixels[12..], &[7, 8, 9, 255]);
    assert!(read_rect(&mut &[][..], &mut pixels, (2, 2), (u16::MAX, 1, 2, 1)).is_err());
}
