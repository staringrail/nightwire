//! Finding the Pi and sending to it. The sockets stay open for the whole run.

use crate::state::{log, State};
use anyhow::{Context, Result};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::collections::VecDeque;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// No sign of the Pi for this long = it was unplugged.
const GONE: Duration = Duration::from_secs(8);

pub struct Net {
    audio: UdpSocket,
    video: UdpSocket,
    peer: Mutex<Option<(IpAddr, Instant)>>,
    fixed: Option<IpAddr>,
    /// The last few frames (session, id, JPEG), in case the Pi lost a piece.
    recent: Mutex<VecDeque<(u32, u32, Vec<u8>)>>,
    st: Arc<State>,
}

/// `tos` marks packets as voice or video so Wi-Fi routers send them first.
fn socket(port: u16, tos: u32, buffer: usize) -> Result<UdpSocket> {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)?;
    let _ = s.set_tos_v4(tos);
    let _ = s.set_send_buffer_size(buffer);
    s.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())
        .with_context(|| format!("UDP port {port} is already in use"))?;
    Ok(s.into())
}

impl Net {
    pub fn start(st: Arc<State>, fixed: Option<String>) -> Result<Arc<Self>> {
        let fixed = fixed
            .map(|s| s.parse().with_context(|| format!("{s:?} is not an IP address")))
            .transpose()?;
        let net = Arc::new(Net {
            audio: socket(proto::AUDIO_PORT, 0xB8, 1 << 18)?,
            video: socket(proto::VIDEO_PORT, 0x88, 4 << 20)?,
            peer: Mutex::new(None),
            fixed,
            recent: Mutex::default(),
            st: st.clone(),
        });
        net.audio.set_nonblocking(true)?; // never stall the audio thread
        st.connected.store(fixed.is_some(), Relaxed);

        // The Pi asks for the stream once a second, on the audio port.
        let n = net.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            loop {
                match n.audio.recv_from(&mut buf) {
                    Ok((len, from)) => {
                        if let Some(name) = proto::decode_subscribe(&buf[..len]) {
                            n.seen(from.ip(), &name);
                        } else if let Some((camera, mic)) = proto::decode_in_use(&buf[..len]) {
                            n.st.set_usage(camera, mic);
                        }
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        // The Pi asks again for pieces of a picture that Wi-Fi lost.
        let n = net.clone();
        std::thread::spawn(move || {
            let (mut buf, mut out) = ([0u8; 2048], Vec::new());
            loop {
                let Ok((len, from)) = n.video.recv_from(&mut buf) else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let Some((session, id, wanted)) = proto::decode_resend(&buf[..len]) else { continue };
                if n.ip() != Some(from.ip()) {
                    continue;
                }
                let recent = n.recent.lock().unwrap();
                let Some((_, _, jpeg)) = recent.iter().find(|f| (f.0, f.1) == (session, id)) else { continue };
                for i in wanted {
                    if proto::encode_video_chunk(&mut out, session, id, jpeg, i) {
                        let _ = n.video.send_to(&out, from);
                    }
                }
            }
        });
        // This PC also calls out for the Pi, in case only one direction works.
        let n = net.clone();
        let find = UdpSocket::bind("0.0.0.0:0")?;
        find.set_broadcast(true)?;
        find.set_read_timeout(Some(Duration::from_millis(500)))?;
        std::thread::spawn(move || {
            let (mut ask, mut buf) = (Vec::new(), [0u8; 512]);
            proto::encode_discover(&mut ask);
            loop {
                let _ = find.send_to(&ask, ("255.255.255.255", proto::DISCOVERY_PORT));
                for _ in 0..4 {
                    if let Ok((len, from)) = find.recv_from(&mut buf) {
                        if let Some(name) = proto::decode_discover_reply(&buf[..len]) {
                            n.seen(from.ip(), &name);
                        }
                    }
                }
                n.check_gone();
            }
        });
        Ok(net)
    }

    fn seen(&self, ip: IpAddr, name: &str) {
        let mut p = self.peer.lock().unwrap();
        if p.is_none_or(|(old, _)| old != ip) {
            self.st.forget_usage();
            log(&format!("connected to {name} at {ip}"));
        }
        *p = Some((ip, Instant::now()));
        self.st.connected.store(true, Relaxed);
    }

    fn check_gone(&self) {
        let mut p = self.peer.lock().unwrap();
        if p.is_some_and(|(_, at)| at.elapsed() > GONE) {
            log("the Pi stopped answering; waiting for it");
            *p = None;
            self.st.forget_usage();
            self.st.connected.store(self.fixed.is_some(), Relaxed);
        }
    }

    fn ip(&self) -> Option<IpAddr> {
        self.fixed.or_else(|| self.peer.lock().unwrap().map(|(ip, _)| ip))
    }

    /// Splits one JPEG into packets and sends them.
    pub fn send_frame(&self, session: u32, id: u32, jpeg: &[u8], scratch: &mut Vec<u8>) {
        let Some(ip) = self.ip() else { return };
        proto::for_each_video_chunk(session, id, jpeg, scratch, |pkt| {
            let _ = self.video.send_to(pkt, (ip, proto::VIDEO_PORT));
        });
        let mut recent = self.recent.lock().unwrap();
        // Reuses the oldest frame's memory.
        let mut old = if recent.len() >= 3 { recent.pop_front().map_or(Vec::new(), |f| f.2) } else { Vec::new() };
        old.clear();
        old.extend_from_slice(jpeg);
        recent.push_back((session, id, old));
        drop(recent);
        self.st.frames.fetch_add(1, Relaxed);
    }
}

pub fn random_session() -> u32 {
    let t = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    (t.as_nanos() as u32) ^ std::process::id().rotate_left(16)
}

/// Collects mono samples into 5 ms blocks and sends each one the moment it is
/// full. Each packet repeats the previous block, so a lost packet costs nothing.
pub struct AudioSink {
    net: Arc<Net>,
    session: u32,
    rate: u32,
    block: usize,
    cur: Vec<i16>,
    prev: Vec<i16>,
    seq: u32,
    buf: Vec<u8>,
}

impl AudioSink {
    pub fn new(net: Arc<Net>, rate: u32) -> Self {
        AudioSink {
            net,
            session: random_session(),
            rate,
            block: (rate as usize / 200).max(16),
            cur: Vec::new(),
            prev: Vec::new(),
            seq: 0,
            buf: Vec::new(),
        }
    }

    #[inline]
    pub fn push(&mut self, sample: f32) {
        self.cur.push((sample.clamp(-1.0, 1.0) * 32767.0) as i16);
        if self.cur.len() == self.block {
            self.flush();
        }
    }

    fn flush(&mut self) {
        proto::encode_audio(&mut self.buf, self.session, self.seq, self.rate, &self.cur, &self.prev);
        if let Some(ip) = self.net.ip() {
            if self.net.audio.send_to(&self.buf, (ip, proto::AUDIO_PORT)).is_ok() {
                self.net.st.packets.fetch_add(1, Relaxed);
            }
        }
        self.seq = self.seq.wrapping_add(1);
        std::mem::swap(&mut self.cur, &mut self.prev);
        self.cur.clear();
    }
}
