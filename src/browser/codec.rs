//! One length-delimited access unit per paint. Keep libav and its GPU contexts
//! outside the UI process, including when the peer sends an invalid bitstream.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
};

const MAX_PACKET: usize = 3 * 1024 * 1024;
struct Codec {
    child: Child,
    pixels: usize,
}

impl Codec {
    fn new(mode: &str, width: u32, height: u32) -> Result<Self> {
        ensure!(
            (2..=1920).contains(&width)
                && (2..=1080).contains(&height)
                && (width | height) & 1 == 0,
            "invalid browser frame dimensions"
        );
        let child = Command::new(env!("HERDR_CODEC_BIN"))
            .args([mode, &width.to_string(), &height.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            child,
            pixels: (width * height * 4) as usize,
        })
    }

    fn exchange(&mut self, input: &[u8], max: usize) -> Result<Vec<u8>> {
        let writer = self.child.stdin.as_mut().unwrap();
        writer.write_all(&(input.len() as u32).to_be_bytes())?;
        writer.write_all(input)?;
        let reader = self.child.stdout.as_mut().unwrap();
        let mut header = [0; 4];
        reader.read_exact(&mut header)?;
        let len = u32::from_be_bytes(header) as usize;
        ensure!((1..=max).contains(&len), "invalid video packet length");
        let mut data = vec![0; len];
        reader.read_exact(&mut data)?;
        Ok(data)
    }
}

impl Drop for Codec {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) struct Encoder(Codec);
impl Encoder {
    pub(crate) fn new(width: u32, height: u32) -> Result<Self> {
        Codec::new("encode", width, height).map(Self)
    }
    pub(crate) fn encode(&mut self, bgra: &[u8]) -> Result<String> {
        ensure!(bgra.len() == self.0.pixels, "wrong paint size");
        Ok(STANDARD.encode(self.0.exchange(bgra, MAX_PACKET)?))
    }
}

pub(crate) struct Decoder(Codec);
impl Decoder {
    pub(crate) fn new(width: u32, height: u32) -> Result<Self> {
        Codec::new("decode", width, height).map(Self)
    }
    pub(crate) fn decode(&mut self, h264: &str) -> Result<Vec<u8>> {
        ensure!(
            !h264.is_empty() && h264.len() <= MAX_PACKET * 4 / 3,
            "invalid video packet size"
        );
        let pixels = self.0.exchange(&STANDARD.decode(h264)?, self.0.pixels)?;
        ensure!(pixels.len() == self.0.pixels, "wrong decoded frame size");
        Ok(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_video_round_trip() -> Result<()> {
        assert!(Encoder::new(1919, 1080).is_err());
        assert!(Decoder::new(1920, 1082).is_err());
        let mut encoder = Encoder::new(320, 180)?;
        let mut decoder = Decoder::new(320, 180)?;
        assert!(encoder.encode(&[0]).is_err());
        assert!(decoder.decode("!").is_err());
        for color in [[20u8, 60, 190, 255], [190, 60, 20, 255]] {
            let frame = color.repeat(320 * 180);
            let packet = encoder.encode(&frame)?;
            let pixels = decoder.decode(&packet)?;
            assert!(frame.iter().zip(pixels).all(|(a, b)| a.abs_diff(b) < 9));
        }
        Ok(())
    }
}
