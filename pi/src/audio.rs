//! Audio: network packets -> jitter buffer -> USB microphone.
//!
//! Repairs lost packets, keeps the delay short and constant, and corrects for
//! the PC's sound clock and the USB clock running at slightly different speeds.

use crate::proto;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const RATE: u32 = 48_000;

extern "C" {
    fn rl_audio_open(out: *mut *mut c_void, dev: *const c_char, rate: u32, period: u32, buffer: u32) -> c_int;
    fn rl_audio_wait(pcm: *mut c_void, ms: c_int) -> c_int;
    fn rl_audio_write(pcm: *mut c_void, data: *const i16, frames: std::ffi::c_ulong) -> c_long;
    fn rl_audio_close(pcm: *mut c_void);
    fn rl_audio_error(e: c_int) -> *const c_char;
    fn rl_realtime(priority: c_int) -> c_int;
}

#[derive(Default)]
pub struct Stats {
    pub packets: AtomicU64,
    pub lost: AtomicU64,
    pub repaired: AtomicU64,
    pub underruns: AtomicU64,
    pub fill: AtomicU64,
    /// Samples to keep queued: the safety margin against Wi-Fi hiccups.
    pub target: AtomicUsize,
    pub listening: AtomicBool,
}

/// Samples waiting to be played, shared by the network and USB threads.
pub type Queue = Arc<Mutex<VecDeque<f32>>>;

const MS: usize = RATE as usize / 1000;
/// Automatic mode keeps the target between these.
const LOWEST: usize = 6 * MS;
const HIGHEST: usize = 60 * MS;

/// Decides what to play: waits until the queue holds the target, plays, and on
/// running dry goes silent until it has refilled.
///
/// In automatic mode it also looks for the shortest safe delay. Every 5 s it
/// checks how close the queue came to empty: plenty left means the target can
/// drop, running dry means it was too low.
pub struct Playout {
    auto: bool,
    primed: bool,
    lowest_left: usize,
    played: usize,
    /// 5 s rounds to wait before trying a lower target again; doubles with
    /// every dropout so it settles instead of probing forever.
    hold: u32,
    backoff: u32,
    /// Silence since the last dropout, and the settings from before it.
    silent: usize,
    before: (usize, u32, u32),
}

impl Playout {
    pub fn new(auto: bool) -> Self {
        Playout { auto, primed: false, lowest_left: usize::MAX, played: 0, hold: 0, backoff: 6, silent: 0, before: (0, 0, 0) }
    }

    /// The Mac stopped listening: next time, fill up first as on a fresh start.
    /// Running dry then is expected, not a dropout.
    pub fn rest(&mut self) {
        self.primed = false;
    }

    pub fn pull(&mut self, q: &mut VecDeque<f32>, out: &mut [f32], stats: &Stats) {
        let target = stats.target.load(Relaxed);
        // After a Wi-Fi stall packets arrive in a burst; anything beyond this is
        // thrown away so the delay snaps back to normal.
        if q.len() > target + target.max(30 * MS) {
            let extra = q.len() - target;
            q.drain(..extra);
        }
        stats.fill.store(q.len() as u64, Relaxed);
        if !self.primed {
            if q.len() < target {
                out.fill(0.0);
                self.silent += out.len();
                // Quiet this long means the mic was switched off on the PC, not
                // a Wi-Fi hiccup: take back what the dropout changed.
                if self.silent >= 250 * MS && self.before.0 > 0 {
                    stats.target.store(self.before.0, Relaxed);
                    (self.hold, self.backoff) = (self.before.1, self.before.2);
                    self.before.0 = 0;
                }
                return;
            }
            self.primed = true;
            self.silent = 0;
            self.before.0 = 0;
            (self.lowest_left, self.played) = (usize::MAX, 0);
        }
        let got = q.len().min(out.len());
        for (o, s) in out.iter_mut().zip(q.drain(..got)) {
            *o = s;
        }
        if got < out.len() {
            out[got..].fill(0.0);
            self.primed = false;
            stats.underruns.fetch_add(1, Relaxed);
            if self.auto {
                self.before = (target, self.hold, self.backoff);
                stats.target.store((target + 4 * MS).min(HIGHEST), Relaxed);
                self.hold = self.backoff;
                self.backoff = (self.backoff * 2).min(120);
            }
            return;
        }
        self.lowest_left = self.lowest_left.min(q.len());
        self.played += out.len();
        if self.played >= 5 * RATE as usize {
            // Keep 3 ms in hand beyond the worst moment of the last 5 s.
            let spare = self.lowest_left.saturating_sub(3 * MS);
            if self.auto && self.hold == 0 && spare >= MS {
                stats.target.store(target.saturating_sub((spare / 2).max(MS / 2)).max(LOWEST), Relaxed);
            }
            self.hold = self.hold.saturating_sub(1);
            (self.lowest_left, self.played) = (usize::MAX, 0);
        }
    }
}

/// Linear-interpolating resampler with an adjustable ratio.
pub struct Resampler {
    pos: f64, // read position relative to the current input chunk; -1 = `last`
    last: f32,
}

impl Resampler {
    pub fn new() -> Self {
        Resampler { pos: -1.0, last: 0.0 }
    }

    /// `step` = input samples consumed per output sample.
    pub fn process(&mut self, input: &[f32], step: f64, out: &mut Vec<f32>) {
        let n = input.len();
        if n == 0 {
            return;
        }
        while self.pos < (n - 1) as f64 {
            let i = self.pos.floor();
            let frac = (self.pos - i) as f32;
            let i = i as isize;
            let a = if i < 0 { self.last } else { input[i as usize] };
            let b = input[(i + 1) as usize];
            out.push(a + (b - a) * frac);
            self.pos += step;
        }
        self.pos -= n as f64;
        self.last = input[n - 1];
    }
}

pub struct Jitter {
    session: Option<u32>,
    next_seq: u32,
    pcm: Vec<f32>,
    resampled: Vec<f32>,
    rs: Resampler,
    avg_fill: f64,
    drift: f64,
}

impl Jitter {
    pub fn new() -> Self {
        Jitter {
            session: None,
            next_seq: 0,
            pcm: Vec::new(),
            resampled: Vec::new(),
            rs: Resampler::new(),
            avg_fill: 0.0,
            drift: 0.0,
        }
    }

    /// Handles one packet; returns 48 kHz samples ready for the queue.
    pub fn handle(&mut self, pkt: &proto::AudioPacket, fill: usize, stats: &Stats) -> &[f32] {
        let target = stats.target.load(Relaxed);
        self.pcm.clear();
        self.resampled.clear();
        if self.session != Some(pkt.session) {
            // New sender (or sender restarted): start fresh.
            self.session = Some(pkt.session);
            self.rs = Resampler::new();
            self.avg_fill = target as f64;
            self.drift = 0.0;
        } else {
            let gap = pkt.seq.wrapping_sub(self.next_seq) as i32;
            if gap < 0 {
                return &[]; // duplicate or very late
            }
            if gap > 0 {
                stats.lost.fetch_add(gap as u64, Relaxed);
                if gap == 1 && !pkt.previous.is_empty() {
                    // Exactly one packet went missing and this one carries a copy.
                    proto::pcm_bytes_to_f32(pkt.previous, &mut self.pcm);
                    stats.repaired.fetch_add(1, Relaxed);
                }
            }
        }
        self.next_seq = pkt.seq.wrapping_add(1);
        proto::pcm_bytes_to_f32(pkt.current, &mut self.pcm);

        // Clock-drift control: P reacts to swings, I learns the steady difference
        // between the PC's sound clock and the Mac's USB clock.
        self.avg_fill += 0.02 * (fill as f64 - self.avg_fill);
        let err = (self.avg_fill - target as f64) / target.max(1) as f64;
        self.drift = (self.drift + err * 2e-5).clamp(-0.002, 0.002);
        let adj = (err * 0.002 + self.drift).clamp(-0.004, 0.004);
        let step = pkt.sample_rate as f64 / RATE as f64 * (1.0 + adj);
        self.rs.process(&self.pcm, step, &mut self.resampled);
        &self.resampled
    }
}

fn error_text(e: c_int) -> String {
    unsafe { CStr::from_ptr(rl_audio_error(e)) }.to_string_lossy().into()
}

/// Feeds the USB microphone forever, reopening it whenever it goes away.
pub fn usb_loop(device: String, queue: Queue, auto: bool, usb_ms: f64, stats: Arc<Stats>) {
    if unsafe { rl_realtime(50) } != 0 {
        eprintln!("audio: running without real-time priority (not started as root?)");
    }
    let dev = CString::new(device).expect("device name");
    // The driver wants at least four periods per buffer.
    let period = ((usb_ms / 1000.0 * RATE as f64 / 4.0) as usize).max(48);
    let mut mono = vec![0f32; period];
    let mut out = vec![0i16; period];
    let mut last_error = String::new();
    loop {
        let mut pcm = std::ptr::null_mut();
        let e = unsafe { rl_audio_open(&mut pcm, dev.as_ptr(), RATE, period as u32, period as u32 * 4) };
        if e < 0 {
            let text = error_text(e);
            if text != last_error {
                eprintln!("audio: USB mic not available yet ({text}); retrying");
                last_error = text;
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        last_error.clear();
        let mut playout = Playout::new(auto);
        let (mut blocks, mut packets) = (0u32, 0u64);
        loop {
            let target = stats.target.load(Relaxed);
            match unsafe { rl_audio_wait(pcm, 100) } {
                e if e < 0 => {
                    eprintln!("audio: {}; reopening", error_text(e));
                    break;
                }
                0 => {
                    // No app on the Mac has the mic open (or we just recovered from
                    // a hiccup). Keep only fresh sound for when it returns.
                    playout.rest();
                    blocks = 0;
                    let seen = stats.packets.load(Relaxed);
                    let mut q = queue.lock().unwrap();
                    if seen == packets {
                        q.clear(); // the PC stopped sending; this is from last time
                    } else if q.len() > target {
                        let extra = q.len() - target;
                        q.drain(..extra);
                    }
                    packets = seen;
                    stats.fill.store(target as u64, Relaxed);
                    stats.listening.store(false, Relaxed);
                    continue;
                }
                _ => {}
            }
            playout.pull(&mut queue.lock().unwrap(), &mut mono, &stats);
            for (o, s) in out.iter_mut().zip(&mono) {
                *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            }
            let n = unsafe { rl_audio_write(pcm, out.as_ptr(), period as _) };
            if n < 0 {
                eprintln!("audio: {}; reopening", error_text(n as c_int));
                break;
            }
            // The first four only fill the driver's buffer; after that, someone is taking them.
            blocks = blocks.saturating_add(1);
            if blocks > 4 {
                stats.listening.store(true, Relaxed);
            }
        }
        stats.listening.store(false, Relaxed);
        unsafe { rl_audio_close(pcm) };
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_loss_is_repaired() {
        let (stats, mut j, mut b, mut total) = (Stats::default(), Jitter::new(), Vec::new(), 0);
        stats.target.store(960, Relaxed);
        for seq in [0u32, 1, 3] {
            proto::encode_audio(&mut b, 9, seq, RATE, &[seq as i16; 240], &[seq as i16 - 1; 240]);
            total += j.handle(&proto::decode_audio(&b).unwrap(), 960, &stats).len();
        }
        assert_eq!((stats.lost.load(Relaxed), stats.repaired.load(Relaxed)), (1, 1));
        assert_eq!(total, 4 * 240);
    }

    /// `secs` of a sender whose clock is `ppm` fast and whose driver hands over
    /// 10 ms at a time (as Windows does), with random network delay and stalls
    /// of 80 ms at the given times. Returns (dropouts, average queue in the last
    /// 20 s in ms, final target in ms).
    fn simulate(auto: bool, secs: f64, ppm: f64, jitter_us: u64, stalls: &[f64]) -> (u64, f64, f64) {
        let (stats, block) = (Stats::default(), [1000i16; 240]);
        stats.target.store(20 * MS, Relaxed);
        let (mut q, mut j, mut play) = (VecDeque::new(), Jitter::new(), Playout::new(auto));
        let mut out = vec![0f32; 96];
        let mut rng = 0x1234_5678u64;
        let (period, cb) = (5_000.0 / (1.0 + ppm * 1e-6), 96.0 / 48_000.0 * 1e6);
        let end = secs * 1e6;
        let (mut seq, mut next_cb, mut last) = (0u32, 0.0f64, 0.0f64);
        let (mut buf, mut sum, mut n) = (Vec::new(), 0.0, 0u64);
        loop {
            let sent = (seq / 2 * 2 + 2) as f64 * period;
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let mut arrive = sent + (rng % (jitter_us + 1)) as f64;
            for s in stalls {
                if sent >= s * 1e6 && sent < s * 1e6 + 80_000.0 {
                    arrive = s * 1e6 + 80_000.0;
                }
            }
            last = arrive.max(last);
            while next_cb <= last && next_cb < end {
                play.pull(&mut q, &mut out, &stats);
                if next_cb > end - 20e6 {
                    sum += stats.fill.load(Relaxed) as f64 / 48.0;
                    n += 1;
                }
                next_cb += cb;
            }
            if last >= end {
                return (stats.underruns.load(Relaxed), sum / n as f64, stats.target.load(Relaxed) as f64 / 48.0);
            }
            proto::encode_audio(&mut buf, 1, seq, RATE, &block, &block);
            let fill = stats.fill.load(Relaxed) as usize;
            q.extend(j.handle(&proto::decode_audio(&buf).unwrap(), fill, &stats));
            seq += 1;
        }
    }

    #[test]
    fn fixed_delay_stays_constant_despite_clock_drift() {
        for ppm in [-300.0, 0.0, 300.0] {
            let (under, avg, _) = simulate(false, 300.0, ppm, 5_000, &[]);
            println!("fixed, ppm {ppm}: dropouts {under}, queue {avg:.1} ms");
            assert!(under <= 1 && (avg - 20.0).abs() < 4.0);
        }
    }

    #[test]
    fn auto_mode_finds_a_short_delay_and_rarely_drops() {
        for (jitter, most) in [(1_000, 12.0), (3_000, 14.0), (8_000, 19.0), (20_000, 34.0)] {
            for ppm in [-200.0, 200.0] {
                let (under, avg, target) = simulate(true, 1800.0, ppm, jitter, &[]);
                println!("auto, Wi-Fi jitter {} ms, ppm {ppm}: dropouts {under} in 30 min, queue {avg:.1} ms, target {target:.1} ms", jitter / 1000);
                assert!(under <= 6 && avg < most);
            }
        }
    }

    #[test]
    fn a_new_call_starts_without_a_dropout() {
        let (stats, mut q, mut p, mut out) = (Stats::default(), VecDeque::new(), Playout::new(true), [0f32; 96]);
        stats.target.store(8 * MS, Relaxed);
        q.extend([0.1; 20 * MS]);
        p.pull(&mut q, &mut out, &stats);
        // The Mac closes the mic, the PC stops, and later the Mac opens it again.
        p.rest();
        q.clear();
        for _ in 0..50 {
            p.pull(&mut q, &mut out, &stats);
            assert_eq!(out, [0.0; 96]);
        }
        q.extend([0.1; 8 * MS]);
        p.pull(&mut q, &mut out, &stats);
        assert_eq!((out[0], stats.underruns.load(Relaxed), stats.target.load(Relaxed)), (0.1, 0, 8 * MS));
    }

    #[test]
    fn switching_the_mic_off_is_not_a_dropout() {
        let (stats, mut q, mut p, mut out) = (Stats::default(), VecDeque::new(), Playout::new(true), [0f32; 96]);
        stats.target.store(8 * MS, Relaxed);
        q.extend([0.1; 20 * MS]);
        for _ in 0..20 {
            p.pull(&mut q, &mut out, &stats);
        }
        assert_eq!(stats.target.load(Relaxed), 12 * MS); // looks like a dropout at first
        for _ in 0..200 {
            p.pull(&mut q, &mut out, &stats);
        }
        assert_eq!((stats.target.load(Relaxed), p.backoff), (8 * MS, 6));
    }

    #[test]
    fn recovers_after_wifi_stalls() {
        let (under, avg, target) = simulate(true, 300.0, 100.0, 3_000, &[20.0, 60.0]);
        println!("stalls: dropouts {under}, queue {avg:.1} ms, target {target:.1} ms");
        assert!(under < 12 && avg < 32.0);
    }
}
