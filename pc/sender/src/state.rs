//! Switches, settings file and log. Every thread holds an `Arc<State>`.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub struct State {
    /// The two switches in the tray menu.
    pub mic_on: AtomicBool,
    pub cam_on: AtomicBool,
    /// Open the webcam only while an app on the Mac is using it.
    pub on_demand: AtomicBool,
    /// What the Pi last said: None = nothing yet (or an older Pi version).
    watched: Mutex<Option<Watched>>,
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

struct Watched {
    now: bool,
    last: Option<Instant>,
}

/// Keep the webcam open this long after the Mac closes it, so that switching
/// between windows or settings in Zoom doesn't restart it.
const LINGER: Duration = Duration::from_secs(4);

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
            on_demand: AtomicBool::new(on("webcam_on_demand")),
            watched: Mutex::new(None),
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
            "microphone={}\nwebcam={}\nwebcam_on_demand={}\nsteady_fps={}\nmicrophone_name={}\npi_address={}\n",
            w(&self.mic_on),
            w(&self.cam_on),
            w(&self.on_demand),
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

    /// Devices are opened only while their switch is on and the Pi is there, so
    /// the webcam light is off whenever nothing is being sent.
    pub fn want_mic(&self) -> bool {
        self.mic_on.load(Relaxed) && self.connected.load(Relaxed)
    }
    pub fn want_cam(&self) -> bool {
        self.cam_on.load(Relaxed) && self.connected.load(Relaxed) && self.cam_needed()
    }

    /// The Mac is using the webcam, or we can't tell, or the user wants it always on.
    pub fn cam_needed(&self) -> bool {
        !self.on_demand.load(Relaxed)
            || self.watched.lock().unwrap().as_ref().is_none_or(|w| w.now || w.last.is_some_and(|t| t.elapsed() < LINGER))
    }

    pub fn set_watched(&self, now: bool) {
        let mut g = self.watched.lock().unwrap();
        let w = g.get_or_insert(Watched { now: false, last: None });
        if w.now != now {
            log(&format!("the Mac {} the webcam", if now { "opened" } else { "closed" }));
        }
        if now || w.now {
            w.last = Some(Instant::now());
        }
        w.now = now;
    }

    pub fn forget_watched(&self) {
        *self.watched.lock().unwrap() = None;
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
