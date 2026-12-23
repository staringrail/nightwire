//! Video: network packets -> whole JPEG frames -> USB webcam.
//! The JPEGs from the PC's webcam are passed on untouched.

use crate::proto;
use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The only size the Pi advertises to the Mac (see nightwire-gadget).
pub const SIZE: (u16, u16) = (1280, 720);
/// Without new frames for this long, show the idle picture instead of a frozen one.
const STALE: Duration = Duration::from_secs(2);

extern "C" {
    fn rl_camera_run(function: *const c_char) -> c_int;
}

#[derive(Default)]
struct Slot {
    jpeg: Vec<u8>,
    id: u64,
    at: Option<Instant>,
}

pub struct Camera {
    slot: Mutex<Slot>,
    ready: Condvar,
    idle: Vec<u8>,
    shown: AtomicU64,
    pub frames: AtomicU64,
    pub dropped: AtomicU64,
    pub repaired: AtomicU64,
    /// Frames handed to the USB driver.
    pub shown_new: AtomicU64,
    pub in_use: AtomicBool,
    /// When the USB side last took a frame.
    taken: Mutex<Option<Instant>>,
}

static CAMERA: OnceLock<Camera> = OnceLock::new();

pub fn init(idle: Vec<u8>) -> &'static Camera {
    CAMERA.get_or_init(|| Camera {
        slot: Mutex::default(),
        ready: Condvar::new(),
        idle,
        shown: AtomicU64::new(0),
        frames: AtomicU64::new(0),
        dropped: AtomicU64::new(0),
        repaired: AtomicU64::new(0),
        shown_new: AtomicU64::new(0),
        in_use: AtomicBool::new(false),
        taken: Mutex::default(),
    })
}

impl Camera {
    /// An app on the computer has the webcam open. Also checks that frames are
    /// really being taken, since a sleeping computer never says it stopped.
    pub fn watched(&self) -> bool {
        self.in_use.load(Relaxed) && self.taken.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_secs(2))
    }

    pub fn put(&self, jpeg: Vec<u8>) {
        let mut s = self.slot.lock().unwrap();
        s.jpeg = jpeg;
        s.id += 1;
        s.at = Some(Instant::now());
        self.ready.notify_one();
    }

    /// Copies the newest frame, waiting up to `wait` for one not shown yet.
    fn next(&self, dst: &mut [u8], wait: Duration) -> usize {
        *self.taken.lock().unwrap() = Some(Instant::now());
        let last = self.shown.load(Relaxed);
        let s = self.slot.lock().unwrap();
        let (s, _) = self.ready.wait_timeout_while(s, wait, |s| s.id == last).unwrap();
        if s.id != last {
            self.shown_new.fetch_add(1, Relaxed);
        }
        self.shown.store(s.id, Relaxed);
        let fresh = s.at.is_some_and(|t| t.elapsed() < STALE);
        let pic = if fresh && s.jpeg.len() <= dst.len() { &s.jpeg } else { &self.idle };
        let n = pic.len().min(dst.len());
        dst[..n].copy_from_slice(&pic[..n]);
        n
    }
}

/// Called by c/camera.c for every USB video buffer.
#[no_mangle]
pub extern "C" fn rl_next_frame(dst: *mut c_void, cap: c_uint, wait_ms: c_uint) -> c_uint {
    let Some(cam) = CAMERA.get() else { return 0 };
    if dst.is_null() {
        return 0;
    }
    let dst = unsafe { std::slice::from_raw_parts_mut(dst as *mut u8, cap as usize) };
    cam.next(dst, Duration::from_millis(wait_ms as u64)) as c_uint
}

#[no_mangle]
pub extern "C" fn rl_camera_active(on: c_int) {
    if let Some(cam) = CAMERA.get() {
        *cam.taken.lock().unwrap() = Some(Instant::now());
        cam.in_use.store(on != 0, Relaxed);
    }
}

/// Blocks while the webcam works; returns only if it breaks.
pub fn run_usb(function: &str) -> i32 {
    let f = CString::new(function).expect("function name");
    unsafe { rl_camera_run(f.as_ptr()) }
}

/// Width and height from a JPEG's header.
pub fn jpeg_size(j: &[u8]) -> Option<(u16, u16)> {
    if j.len() < 4 || j[..2] != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 9 <= j.len() {
        if j[i] != 0xFF {
            return None;
        }
        let m = j[i + 1];
        if m == 0xFF {
            i += 1; // padding
            continue;
        }
        // SOF0..SOF15, except the three codes in that range with other meanings.
        if (0xC0..=0xCF).contains(&m) && ![0xC4, 0xC8, 0xCC].contains(&m) {
            let be = |k: usize| u16::from_be_bytes([j[k], j[k + 1]]);
            return Some((be(i + 7), be(i + 5)));
        }
        i += 2 + u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
    }
    None
}

/// Time to wait for the rest of a frame before asking for it (again).
const ASK_AFTER: Duration = Duration::from_millis(5);

pub fn network_loop(sock: UdpSocket, cam: &'static Camera) {
    let (mut buf, mut ask) = (vec![0u8; 65_536], Vec::new());
    let mut asm = proto::FrameAssembler::default();
    let mut warned = None;
    let mut pc = None;
    let mut asked = false; // whether the current frame needed help
    let mut last_ask = Instant::now();
    let _ = sock.set_read_timeout(Some(ASK_AFTER));
    loop {
        let mut done = None;
        let mut check = true; // nothing new for a while: look for lost pieces
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            let Some(chunk) = proto::decode_video(&buf[..n]) else { continue };
            pc = Some(from);
            if chunk.index == 0 {
                asked = false;
            }
            check = chunk.index + 1 == chunk.count || last_ask.elapsed() > ASK_AFTER && asked;
            done = asm.push(&chunk);
            cam.dropped.store(asm.dropped, Relaxed);
        }
        let Some(jpeg) = done else {
            if let (true, Some(to), Some((session, id, lost))) = (check, pc, asm.missing()) {
                if !asked || last_ask.elapsed() >= ASK_AFTER {
                    proto::encode_resend(&mut ask, session, id, &lost);
                    let _ = sock.send_to(&ask, to);
                    (asked, last_ask) = (true, Instant::now());
                }
            }
            continue;
        };
        if asked {
            cam.repaired.fetch_add(1, Relaxed);
            asked = false;
        }
        let size = jpeg_size(&jpeg);
        if size != Some(SIZE) {
            if warned != Some(size) {
                warned = Some(size);
                match size {
                    Some((w, h)) => eprintln!(
                        "video: the PC is sending {w}x{h}, but the USB webcam is {}x{}. \
                         Nothing will be shown.",
                        SIZE.0, SIZE.1
                    ),
                    None => eprintln!("video: ignoring a damaged frame"),
                }
            }
            continue;
        }
        warned = None;
        cam.frames.fetch_add(1, Relaxed);
        cam.put(jpeg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_jpeg_size() {
        let j = [0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2, 0xFF, 0xC0, 0, 17, 8, 0x02, 0xD0, 0x05, 0x00, 3, 0, 0];
        assert_eq!(jpeg_size(&j), Some((1280, 720)));
        assert_eq!(jpeg_size(&j[..10]), None);
        assert_eq!(jpeg_size(b"nonsense"), None);
    }

    #[test]
    fn newest_frame_then_idle() {
        let cam = Camera {
            slot: Mutex::default(), ready: Condvar::new(), idle: vec![9; 3],
            shown: AtomicU64::new(0), frames: AtomicU64::new(0),
            dropped: AtomicU64::new(0), repaired: AtomicU64::new(0), shown_new: AtomicU64::new(0), in_use: AtomicBool::new(false), taken: Mutex::default(),
        };
        let mut b = [0u8; 8];
        let ms = Duration::from_millis;
        assert_eq!((cam.next(&mut b, ms(0)), b[0]), (3, 9)); // nothing yet: idle picture
        cam.put(vec![1; 5]);
        cam.put(vec![2; 4]);
        assert_eq!((cam.next(&mut b, ms(50)), b[0]), (4, 2)); // skips the older one
        assert_eq!((cam.next(&mut b, ms(5)), b[0]), (4, 2)); // short gap: repeat
        cam.slot.lock().unwrap().at = Some(Instant::now() - ms(2100));
        assert_eq!((cam.next(&mut b, ms(5)), b[0]), (3, 9)); // long gap: idle picture
    }
}
