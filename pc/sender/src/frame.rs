//! Choosing a webcam mode, and compressing raw pictures when the webcam does
//! not deliver JPEG itself. No Windows code here, so it can be tested anywhere.

use crate::net::{random_session, Net};
use crate::state::State;
use jpeg_encoder::{Encoder, ImageBuffer, JpegColorType, SamplingFactor};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The size the Pi offers to the Mac.
pub const W: u32 = 1280;
pub const H: u32 = 720;
const FPS: f64 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pixels {
    Mjpg, // already JPEG: passed on untouched
    Nv12,
    Yuy2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mode {
    pub stream: u32,
    pub index: u32,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub pixels: Pixels,
}

/// Best 1280x720 mode: fast enough first, then nearest to 30 fps, then JPEG.
pub fn best_mode(modes: &[Mode]) -> Option<Mode> {
    let key = |m: &Mode| {
        let missing = (FPS - 0.5 - m.fps).max(0.0) * 100.0;
        (missing as i64, ((m.fps - FPS).abs() * 100.0) as i64 / 100, m.pixels)
    };
    modes.iter().copied().filter(|m| (m.width, m.height) == (W, H)).min_by_key(key)
}

/// Above this average, the webcam's own JPEGs are too big to pass on: they take
/// longer to cross Wi-Fi and USB than compressing them again here.
pub const TOO_BIG: usize = 130 * 1024;

/// Picks the JPEG quality that keeps frames near 90 KB, whatever the scene.
pub struct Quality(u8);

impl Quality {
    pub fn new() -> Self {
        Quality(75)
    }
    pub fn get(&self) -> u8 {
        self.0
    }
    pub fn learn(&mut self, bytes: usize) {
        self.0 = match bytes / 1024 {
            0..=74 => self.0 + 1,
            75..=105 => self.0,
            106..=150 => self.0 - 2,
            _ => self.0 - 6,
        }
        .clamp(40, 88);
    }
}

/// A raw picture straight from the webcam.
pub struct Raw<'a> {
    pub data: &'a [u8],
    pub pixels: Pixels,
    luma: [u8; 256],
    chroma: [u8; 256],
}

impl<'a> Raw<'a> {
    /// `full`: brightness already runs 0-255 as JPEG wants, not 16-235 as video does.
    pub fn new(data: &'a [u8], pixels: Pixels, full: bool) -> Option<Self> {
        let need = (W * H) as usize * if pixels == Pixels::Nv12 { 3 } else { 4 } / 2;
        if pixels == Pixels::Mjpg || data.len() < need {
            return None;
        }
        let scale = |from: f32, range: f32, to: f32| {
            std::array::from_fn(|i| if full { i as u8 } else { ((i as f32 - from) * 255.0 / range + to).round().clamp(0.0, 255.0) as u8 })
        };
        Some(Raw { data, pixels, luma: scale(16.0, 219.0, 0.0), chroma: scale(128.0, 224.0, 128.0) })
    }

    pub fn to_jpeg(self, out: &mut Vec<u8>, quality: u8) -> bool {
        out.clear();
        let mut e = Encoder::new(out, quality);
        e.set_sampling_factor(SamplingFactor::F_2_2);
        e.encode_image(self).is_ok()
    }
}

impl ImageBuffer for Raw<'_> {
    fn get_jpeg_color_type(&self) -> JpegColorType {
        JpegColorType::Ycbcr
    }
    fn width(&self) -> u16 {
        W as u16
    }
    fn height(&self) -> u16 {
        H as u16
    }
    fn fill_buffers(&self, y: u16, b: &mut [Vec<u8>; 4]) {
        let (w, y) = (W as usize, y as usize);
        let twice = |out: &mut Vec<u8>, src: &[u8], skip: usize, step: usize| {
            out.extend(src.iter().skip(skip).step_by(step).flat_map(|&v| [self.chroma[v as usize]; 2]))
        };
        if self.pixels == Pixels::Nv12 {
            b[0].extend(self.data[y * w..][..w].iter().map(|&v| self.luma[v as usize]));
            let uv = &self.data[w * H as usize + y / 2 * w..][..w];
            twice(&mut b[1], uv, 0, 2);
            twice(&mut b[2], uv, 1, 2);
        } else {
            let row = &self.data[y * w * 2..][..w * 2];
            b[0].extend(row.iter().step_by(2).map(|&v| self.luma[v as usize]));
            twice(&mut b[1], row, 1, 4);
            twice(&mut b[2], row, 3, 4);
        }
    }
}

/// `--test-video`: a moving grey ramp at 30 fps, for tests.
pub fn start_test_pattern(st: Arc<State>, net: Arc<Net>) {
    std::thread::spawn(move || {
        let (session, mut id) = (random_session(), 0u32);
        let (mut raw, mut jpeg, mut scratch) = (vec![128u8; (W * H * 3 / 2) as usize], Vec::new(), Vec::new());
        let mut next = Instant::now();
        loop {
            next += Duration::from_nanos(33_333_333);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            if !st.want_cam() {
                continue;
            }
            id = id.wrapping_add(1);
            for (i, p) in raw[..(W * H) as usize].iter_mut().enumerate() {
                *p = 16 + ((i as u32 % W + id * 8) / 6 % 200) as u8;
            }
            if Raw::new(&raw, Pixels::Nv12, false).is_some_and(|r| r.to_jpeg(&mut jpeg, 80)) {
                net.send_frame(session, id, &jpeg, &mut scratch);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use Pixels::*;

    fn m(index: u32, w: u32, h: u32, fps: f64, pixels: Pixels) -> Mode {
        Mode { stream: 0, index, width: w, height: h, fps, pixels }
    }

    #[test]
    fn picks_fast_720p_and_prefers_jpeg() {
        let c920 = [
            m(0, 640, 480, 30.0, Mjpg), m(1, 1280, 720, 10.0, Yuy2), m(2, 1280, 720, 15.0, Mjpg),
            m(3, 1280, 720, 30.0, Nv12), m(4, 1280, 720, 30.0, Mjpg), m(5, 1920, 1080, 30.0, Mjpg),
        ];
        assert_eq!(best_mode(&c920).unwrap().index, 4);
        // No JPEG at full speed: speed wins over format.
        assert_eq!(best_mode(&c920[..4]).unwrap().index, 3);
        assert_eq!(best_mode(&[m(0, 1280, 720, 60.0, Mjpg), m(1, 1280, 720, 29.97, Nv12)]).unwrap().index, 1);
        assert_eq!(best_mode(&c920[..1]), None);
    }

    #[test]
    fn noisy_pictures_stay_small_and_fast() {
        // Strong sensor noise, like a webcam in a dark room.
        let (mut raw, mut r) = (vec![128u8; (W * H * 3 / 2) as usize], 1u32);
        let (mut q, mut out, mut slowest) = (Quality::new(), Vec::new(), 0f64);
        for _ in 0..60 {
            for (i, p) in raw.iter_mut().enumerate() {
                r = r.wrapping_mul(1664525).wrapping_add(1013904223);
                *p = (100 + (i as u32 % W) / 16 + (r >> 24) % 28) as u8;
            }
            let t = Instant::now();
            assert!(Raw::new(&raw, Pixels::Nv12, false).unwrap().to_jpeg(&mut out, q.get()));
            slowest = slowest.max(t.elapsed().as_secs_f64() * 1e3);
            q.learn(out.len());
        }
        println!("noisy: {} KB at quality {}, slowest {slowest:.1} ms", out.len() / 1024, q.get());
        assert!(out.len() < 130 * 1024);
    }

    #[test]
    fn compresses_nv12_and_yuy2() {
        let n = (W * H) as usize;
        let mut out = Vec::new();
        for (raw, p) in [(vec![126u8; n * 3 / 2], Nv12), (vec![126u8; n * 2], Yuy2)] {
            let t = Instant::now();
            assert!(Raw::new(&raw, p, false).unwrap().to_jpeg(&mut out, 80));
            println!("{p:?}: {} bytes in {:.1} ms", out.len(), t.elapsed().as_secs_f64() * 1e3);
            assert_eq!(out[..2], [0xFF, 0xD8]);
            assert!(Raw::new(&raw[..100], p, false).is_none());
        }
    }
}
