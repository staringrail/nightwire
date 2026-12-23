//! nightwire-pi: runs on the Raspberry Pi.
//!
//! PC (nightwire) --Wi-Fi--> this program --USB--> Mac, which sees a normal
//! microphone and webcam. The USB identity itself is set up by nightwire-gadget.

mod audio;
#[allow(dead_code)]
mod proto;
mod video;

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const NAME: &str = "nightwire-pi";
const HELP: &str = "nightwire-pi: turns the nightwire stream into a USB mic and webcam
  --pc IP            the PC's address (default: found automatically)
  --jitter-ms 20     fixed safety buffer (default: finds the lowest safe one itself)
  --usb-ms 8         USB microphone buffer
  --idle FILE        picture shown while the PC sends no video
  --audio-device D   default plughw:UAC2Gadget
  --camera F         default uvc.0 ('none' = no camera)";

extern "C" {
    fn rl_big_receive_buffer(fd: i32, bytes: i32);
}

struct Args {
    pc: Option<IpAddr>,
    jitter_ms: Option<f64>,
    usb_ms: f64,
    idle: Option<String>,
    audio_device: String,
    camera: String,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        pc: None,
        jitter_ms: None,
        usb_ms: 8.0,
        idle: None,
        audio_device: "plughw:UAC2Gadget".into(),
        camera: "uvc.0".into(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        if k == "-h" || k == "--help" {
            println!("{HELP}");
            std::process::exit(0);
        }
        let v = it.next().ok_or(format!("{k} needs a value"))?;
        let ms = |v: &str| v.parse::<f64>().ok().filter(|x| (2.0..=500.0).contains(x)).ok_or(format!("{k}: use 2 to 500"));
        match k.as_str() {
            "--pc" => a.pc = Some(v.parse().map_err(|_| format!("{v} is not an IP address"))?),
            "--jitter-ms" => a.jitter_ms = Some(ms(&v)?),
            "--usb-ms" => a.usb_ms = ms(&v)?,
            "--idle" => a.idle = Some(v),
            "--audio-device" => a.audio_device = v,
            "--camera" => a.camera = v,
            _ => return Err(format!("unknown option {k}\n{HELP}")),
        }
    }
    Ok(a)
}

fn socket(port: u16, buffer: i32) -> UdpSocket {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).unwrap_or_else(|e| {
        eprintln!("cannot use UDP port {port}: {e}. Is nightwire-pi already running?");
        std::process::exit(1);
    });
    s.set_broadcast(true).expect("broadcast");
    unsafe { rl_big_receive_buffer(s.as_raw_fd(), buffer) };
    s
}

/// Answers the sender's "where are you?" broadcasts.
fn discovery(sock: UdpSocket) {
    let (mut buf, mut reply) = ([0u8; 512], Vec::new());
    proto::encode_discover_reply(&mut reply, NAME);
    loop {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if proto::kind_of(&buf[..n]) == Some(proto::KIND_DISCOVER) {
                let _ = sock.send_to(&reply, from);
            }
        }
    }
}

/// Asks for the stream once a second (in case broadcasts only work one way) and
/// tells the PC whether the Mac is using the mic and webcam, at once when that changes.
fn subscribe(sock: UdpSocket, fixed: Option<IpAddr>, found: Arc<Mutex<Option<IpAddr>>>, cam: &'static video::Camera, st: Arc<audio::Stats>) {
    let (mut pkt, mut in_use) = (Vec::new(), Vec::new());
    proto::encode_subscribe(&mut pkt, NAME);
    let (mut before, mut wait) = ((false, false), 0u32);
    loop {
        let now = (cam.watched(), st.listening.load(Relaxed));
        if now != before {
            for (what, now, before) in [("camera", now.0, before.0), ("mic", now.1, before.1)] {
                if now != before {
                    println!("{what}: the Mac {} it", if now { "opened" } else { "closed" });
                }
            }
            (before, wait) = (now, 0);
        }
        if wait > 0 {
            wait -= 1;
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        wait = 40;
        proto::encode_in_use(&mut in_use, now.0, now.1);
        let to = fixed.or(*found.lock().unwrap()).unwrap_or(Ipv4Addr::BROADCAST.into());
        for p in [&pkt, &in_use] {
            let _ = sock.send_to(p, (to, proto::AUDIO_PORT));
            if fixed.is_none() {
                let _ = sock.send_to(p, (Ipv4Addr::BROADCAST, proto::AUDIO_PORT));
            }
        }
    }
}

/// The USB port can stay dead after a reconnect. If the computer has not
/// connected for a while, exit: the service restarts and resets the port.
fn usb_watchdog() {
    let mut down = 0;
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let state = std::fs::read_dir("/sys/class/udc")
            .ok()
            .and_then(|mut d| d.next()?.ok())
            .and_then(|e| std::fs::read_to_string(e.path().join("state")).ok());
        down = match state.as_deref().map(str::trim) {
            Some("not attached") => down + 1,
            _ => 0,
        };
        if down >= 6 {
            eprintln!("usb: no connection for 30 s; restarting the USB port");
            std::process::exit(3);
        }
    }
}

fn main() {
    let args = parse_args().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    let idle = args.idle.as_ref().map_or(Vec::new(), |p| {
        std::fs::read(p).unwrap_or_else(|e| {
            eprintln!("cannot read {p}: {e}");
            Vec::new()
        })
    });
    let cam = video::init(idle);
    let stats = Arc::new(audio::Stats::default());
    let queue: audio::Queue = Default::default();
    let auto = args.jitter_ms.is_none();
    stats.target.store((args.jitter_ms.unwrap_or(20.0) / 1000.0 * audio::RATE as f64) as usize, Relaxed);
    let pc = Arc::new(Mutex::new(None::<IpAddr>));

    let audio_sock = socket(proto::AUDIO_PORT, 1 << 18);
    let video_sock = socket(proto::VIDEO_PORT, 8 << 20);
    let find_sock = socket(proto::DISCOVERY_PORT, 1 << 16);

    std::thread::spawn(move || discovery(find_sock));
    {
        let (s, found, st) = (audio_sock.try_clone().expect("socket"), pc.clone(), stats.clone());
        std::thread::spawn(move || subscribe(s, args.pc, found, cam, st));
    }
    {
        let (q, st) = (queue.clone(), stats.clone());
        std::thread::spawn(move || audio::usb_loop(args.audio_device, q, auto, args.usb_ms, st));
    }
    {
        let (q, st, pc) = (queue.clone(), stats.clone(), pc.clone());
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 65_536];
            let mut jitter = audio::Jitter::new();
            loop {
                let Ok((n, from)) = audio_sock.recv_from(&mut buf) else { continue };
                let Some(pkt) = proto::decode_audio(&buf[..n]) else { continue };
                st.packets.fetch_add(1, Relaxed);
                let mut known = pc.lock().unwrap();
                if *known != Some(from.ip()) {
                    println!("receiving from the PC at {}", from.ip());
                    *known = Some(from.ip());
                }
                drop(known);
                let fill = st.fill.load(Relaxed) as usize;
                let samples = jitter.handle(&pkt, fill, &st);
                let mut q = q.lock().unwrap();
                if q.len() < audio::RATE as usize {
                    q.extend(samples);
                }
            }
        });
    }
    std::thread::spawn(move || video::network_loop(video_sock, cam));
    std::thread::spawn(usb_watchdog_if(args.camera != "none"));
    {
        let st = stats.clone();
        std::thread::spawn(move || {
            let (mut packets, mut frames, mut shown) = (0, 0, 0);
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let (p, f, o) = (st.packets.load(Relaxed), cam.frames.load(Relaxed), cam.shown_new.load(Relaxed));
                println!(
                    "mic: {}, {} packets/s, buffer {:.0} ms (aiming for {:.0}), lost {}, repaired {}, underruns {} | camera: {}, {:.0} fps in, {:.0} fps out, repaired {}, dropped {}",
                    if st.listening.load(Relaxed) { "in use" } else { "idle" },
                    (p - packets) / 5,
                    st.fill.load(Relaxed) as f64 / 48.0,
                    st.target.load(Relaxed) as f64 / 48.0,
                    st.lost.load(Relaxed),
                    st.repaired.load(Relaxed),
                    st.underruns.load(Relaxed),
                    if cam.watched() { "in use" } else { "idle" },
                    (f - frames) as f64 / 5.0,
                    (o - shown) as f64 / 5.0,
                    cam.repaired.load(Relaxed),
                    cam.dropped.load(Relaxed),
                );
                (packets, frames, shown) = (p, f, o);
            }
        });
    }
    println!("nightwire-pi running, waiting for the PC");
    if args.camera == "none" {
        loop {
            std::thread::park();
        }
    }
    std::process::exit(video::run_usb(&args.camera));
}

fn usb_watchdog_if(on: bool) -> impl FnOnce() + Send {
    move || {
        if on {
            usb_watchdog()
        }
    }
}
