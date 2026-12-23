//! Switches, settings file and log. Every thread holds an `Arc<State>`.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub struct State {
    /// The two "Allow" switches in the tray menu. Off = the Mac can't use it.
    pub mic_on: AtomicBool,
    pub cam_on: AtomicBool,
    /// Open the device only while an app on the Mac is using it. Settings file only.
    mic_on_demand: AtomicBool,
    cam_on_demand: AtomicBool,
    /// What the Pi last said about the Mac.
    usage: Mutex<Usage>,
    /// Stop the webcam from halving its frame rate in dim light.
    pub steady_fps: AtomicBool,
    /// Part of a microphone's name; None = whatever Windows' default is.
    pub mic_name: Mutex<Option<String>>,
    /// Microphones to offer in the menu, refreshed by the mic thread.
    pub mics: Mutex<Vec<String>>,
    /// Set by the network thread while the Pi is answering.
    pub connected: AtomicBool,
    pub packets: AtomicU64,
    pub frames: AtomicU64,
    pub mic_rate: AtomicU64,
    pub cam_rate: AtomicU64,
    /// Last problem per device, shown in the menu. Empty = fine.
    pub mic_problem: Mutex<String>,
    pub cam_problem: Mutex<String>,
    pub first_run: bool,
    fixed: Option<String>,
}

/// Whether the Mac is using one device.
#[derive(Default)]
struct Use {
    now: bool,
    last: Option<Instant>,
}

struct Usage {
    /// The Pi has reported at least once since it connected.
    heard: bool,
    since: Instant,
    mic: Use,
    cam: Use,
}

impl Usage {
    fn new() -> Self {
        Usage { heard: false, since: Instant::now(), mic: Use::default(), cam: Use::default() }
    }

    fn needed(&self, which: &Use) -> bool {
        if !self.heard {
            // Normally the report comes within a second. If it never does, its way
            // here is blocked: better to send than to have no mic at all.
            return self.since.elapsed() > NO_REPORT;
        }
        which.now || which.last.is_some_and(|t| t.elapsed() < LINGER)
    }
}

impl Use {
    fn set(&mut self, now: bool, what: &str) {
        if self.now != now {
            log(&format!("the Mac {} the {what}", if now { "opened" } else { "closed" }));
        }
        if now || self.now {
            self.last = Some(Instant::now());
        }
        self.now = now;
    }
}

/// Keep a device open this long after the Mac closes it, so that switching
/// between windows or settings in Zoom doesn't restart it.
const LINGER: Duration = Duration::from_secs(4);
const NO_REPORT: Duration = Duration::from_secs(5);

/// The folder with start-nightwire.bat, or else the folder of the .exe.
pub fn home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        let found = exe.ancestors().skip(1).find(|d| d.join("start-nightwire.bat").exists());
        found.or(exe.parent()).map(PathBuf::from).unwrap_or_default()
    })
}

pub fn log_path() -> PathBuf {
    home().join("nightwire.log")
}

fn clock() -> String {
    #[cfg(windows)]
    {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        let t = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
        format!("{}", t.as_secs())
    }
}

pub fn log(text: &str) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock();
    let p = log_path();
    if fs::metadata(&p).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = fs::rename(&p, home().join("nightwire.old.log"));
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{}  {text}", clock());
    }
}

impl State {
    pub fn load() -> Self {
        let text = fs::read_to_string(home().join("nightwire-settings.txt")).ok();
        let get = |key: &str| {
            text.as_deref()?.lines().find_map(|l| {
                let (k, v) = l.split_once('=')?;
                (k.trim() == key && !v.trim().is_empty()).then(|| v.trim().to_string())
            })
        };
        let on = |key: &str| get(key).is_none_or(|v| v != "off");
        State {
            mic_on: AtomicBool::new(on("microphone")),
            cam_on: AtomicBool::new(on("webcam")),
            mic_on_demand: AtomicBool::new(on("microphone_on_demand")),
            cam_on_demand: AtomicBool::new(on("webcam_on_demand")),
            usage: Mutex::new(Usage::new()),
            steady_fps: AtomicBool::new(on("steady_fps")),
            mic_name: Mutex::new(get("microphone_name")),
            mics: Mutex::default(),
            connected: AtomicBool::new(false),
            packets: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            mic_rate: AtomicU64::new(0),
            cam_rate: AtomicU64::new(0),
            mic_problem: Mutex::default(),
            cam_problem: Mutex::default(),
            first_run: text.is_none(),
            fixed: get("pi_address"),
        }
    }

    pub fn save(&self) {
        let w = |b: &AtomicBool| if b.load(Relaxed) { "on" } else { "off" };
        let text = format!(
            "microphone={}\nwebcam={}\nmicrophone_on_demand={}\nwebcam_on_demand={}\nsteady_fps={}\nmicrophone_name={}\npi_address={}\n",
            w(&self.mic_on),
            w(&self.cam_on),
            w(&self.mic_on_demand),
            w(&self.cam_on_demand),
            w(&self.steady_fps),
            self.mic_name.lock().unwrap().as_deref().unwrap_or(""),
            self.fixed.as_deref().unwrap_or(""),
        );
        if let Err(e) = fs::write(home().join("nightwire-settings.txt"), text) {
            log(&format!("could not save settings: {e}"));
        }
    }

    pub fn fixed_ip(&self) -> Option<String> {
        self.fixed.clone()
    }

    /// Devices are opened only while they are allowed, the Pi is there and the Mac
    /// is using them. Otherwise nothing is recorded or sent.
    pub fn want_mic(&self) -> bool {
        self.mic_on.load(Relaxed) && self.connected.load(Relaxed) && self.mic_needed()
    }
    pub fn want_cam(&self) -> bool {
        self.cam_on.load(Relaxed) && self.connected.load(Relaxed) && self.cam_needed()
    }

    /// The Mac is using it, or we can't tell, or the settings file says always on.
    pub fn mic_needed(&self) -> bool {
        let u = self.usage.lock().unwrap();
        !self.mic_on_demand.load(Relaxed) || u.needed(&u.mic)
    }
    pub fn cam_needed(&self) -> bool {
        let u = self.usage.lock().unwrap();
        !self.cam_on_demand.load(Relaxed) || u.needed(&u.cam)
    }

    /// The Pi's report on what the Mac is using.
    pub fn set_usage(&self, cam: bool, mic: bool) {
        let mut u = self.usage.lock().unwrap();
        u.heard = true;
        u.cam.set(cam, "webcam");
        u.mic.set(mic, "microphone");
    }

    /// The Pi came or went: wait for a new report.
    pub fn forget_usage(&self) {
        *self.usage.lock().unwrap() = Usage::new();
    }
}

/// Records a problem once (not on every retry). "" clears it.
pub fn report(slot: &Mutex<String>, what: &str, problem: &str) {
    let mut p = slot.lock().unwrap();
    if *p != problem {
        *p = problem.to_string();
        if !problem.is_empty() {
            log(&format!("{what}: {problem}"));
        }
    }
}

pub fn start_rate_meter(st: Arc<State>) {
    std::thread::spawn(move || {
        let (mut p0, mut f0, mut n) = (0, 0, 0u32);
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let (p, f) = (st.packets.load(Relaxed), st.frames.load(Relaxed));
            st.mic_rate.store((p - p0) / 2, Relaxed);
            st.cam_rate.store((f - f0).div_ceil(2), Relaxed);
            n += 1;
            if n % 30 == 0 && (p > p0 || f > f0) {
                log(&format!("sending: mic {} packets/s, webcam {:.1} fps", (p - p0) / 2, (f - f0) as f64 / 2.0));
            }
            (p0, f0) = (p, f);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ago(d: Duration) -> Instant {
        Instant::now().checked_sub(d).unwrap()
    }

    #[test]
    fn devices_follow_the_mac() {
        let st = State::load();
        st.connected.store(true, Relaxed);
        assert!(!st.want_mic() && !st.want_cam()); // just connected, no report yet
        st.set_usage(false, false);
        assert!(!st.want_mic() && !st.want_cam());
        st.set_usage(false, true);
        assert!(st.want_mic() && !st.want_cam());
        st.set_usage(true, false);
        assert!(st.want_mic() && st.want_cam()); // the mic lingers a moment
        st.usage.lock().unwrap().mic.last = Some(ago(LINGER));
        assert!(!st.want_mic() && st.want_cam());
        st.cam_on.store(false, Relaxed);
        assert!(!st.want_cam()); // blocked wins, at once
    }

    #[test]
    fn sends_if_reports_never_arrive() {
        let st = State::load();
        st.connected.store(true, Relaxed);
        st.usage.lock().unwrap().since = ago(NO_REPORT + Duration::from_secs(1));
        assert!(st.want_mic() && st.want_cam());
        st.forget_usage();
        assert!(!st.want_mic());
    }
}
