//! nightwire: lives in the Windows system tray and streams this PC's mic
//! and webcam to the Raspberry Pi, which plugs into the Mac as a USB mic/webcam.
//!
//! main.rs      starts everything
//! state.rs     the switches, settings file and log shared by all threads
//! net.rs       finds the Pi, owns the sockets, packs audio
//! mic.rs       microphone capture
//! camera.rs    webcam capture (Windows Media Foundation)
//! tray.rs      the tray icon and its menu

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod camera;
mod frame;
mod mic;
mod net;
mod state;
#[cfg(windows)]
mod tray;

use state::State;
use std::sync::Arc;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();

    #[cfg(windows)]
    if !tray::only_instance() {
        return; // already in the tray
    }
    let st = Arc::new(State::load());
    state::log(&format!("Nightwire {} started", env!("CARGO_PKG_VERSION")));

    let net = match net::Net::start(st.clone(), value("--to").or(st.fixed_ip())) {
        Ok(n) => n,
        Err(e) => {
            state::log(&format!("network: {e:#}"));
            #[cfg(windows)]
            tray::error_box(&format!(
                "Nightwire could not start:\n\n{e:#}\n\nIs another program using its network ports?"
            ));
            std::process::exit(1);
        }
    };
    mic::start(st.clone(), net.clone(), has("--tone"));
    if has("--test-video") {
        frame::start_test_pattern(st.clone(), net.clone());
    } else {
        #[cfg(windows)]
        camera::start(st.clone(), net.clone());
    }
    state::start_rate_meter(st.clone());

    if let Some(s) = value("--run-seconds") {
        // For automated tests: no tray, stop by itself.
        std::thread::sleep(Duration::from_secs(s.parse().unwrap_or(10)));
        return;
    }
    #[cfg(windows)]
    tray::run(st);
    #[cfg(not(windows))]
    loop {
        std::thread::park();
    }
}
