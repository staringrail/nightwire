//! The tray icon, its menu, and "Start with Windows".

use crate::state::{log, log_path, State};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const TRAY: u32 = WM_APP + 1;
const MIC: usize = 1;
const CAM: usize = 2;
const STARTUP: usize = 3;
const STEADY: usize = 4;
const LOG: usize = 5;
const QUIT: usize = 6;
const DEFAULT_MIC: usize = 100;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("Nightwire");

static STATE: OnceLock<Arc<State>> = OnceLock::new();
static ICONS: OnceLock<[usize; 5]> = OnceLock::new();
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub fn only_instance() -> bool {
    unsafe {
        let made = CreateMutexW(None, false, w!("nightwire-tray"));
        let fresh = GetLastError() != ERROR_ALREADY_EXISTS;
        std::mem::forget(made); // keep it until the program ends
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        fresh
    }
}

pub fn error_box(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Nightwire"), MB_OK | MB_ICONERROR) };
}

fn starts_with_windows() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

fn set_startup(on: bool) {
    let result = unsafe {
        if on {
            let exe = std::env::current_exe().unwrap_or_default();
            let cmd: Vec<u16> = format!("\"{}\"\0", exe.display()).encode_utf16().collect();
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, REG_SZ.0, Some(cmd.as_ptr() as _), cmd.len() as u32 * 2)
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME)
        }
    };
    log(&format!("start with Windows: {} ({})", if on { "on" } else { "off" }, if result.is_ok() { "saved" } else { "failed" }));
}

/// Draws a small microphone in the given color.
fn icon(rgb: [u8; 3]) -> usize {
    const N: usize = 32;
    let mut px = vec![0u8; N * N * 4];
    for y in 0..N {
        for x in 0..N {
            // 4x4 samples per pixel for smooth edges.
            let mut hit = 0;
            for s in 0..16 {
                let fx = x as f32 + (s % 4) as f32 / 4.0 + 0.125 - 16.0;
                let fy = y as f32 + (s / 4) as f32 / 4.0 + 0.125;
                let to = |cy: f32| (fx * fx + (fy - cy) * (fy - cy)).sqrt();
                let head = to(fy.clamp(7.5, 14.5)) <= 5.5;
                let cup = fy >= 14.5 && (7.5..=10.0).contains(&to(14.5));
                let stem = fx.abs() <= 1.3 && (24.0..=28.0).contains(&fy);
                let foot = fx.abs() <= 6.0 && (27.5..=30.0).contains(&fy);
                hit += (head || cup || stem || foot) as u32;
            }
            let i = (y * N + x) * 4;
            px[i..i + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], (hit * 255 / 16) as u8]);
        }
    }
    let mask = vec![0u8; N * N / 8];
    unsafe { CreateIcon(None, N as i32, N as i32, 1, 32, mask.as_ptr(), px.as_ptr()) }.map_or(0, |i| i.0 as usize)
}

const BLOCKED: usize = 0;
const WAITING: usize = 1;
const STANDBY: usize = 2;
const LIVE: usize = 3;
const PROBLEM: usize = 4;
/// In the order above. Only LIVE is green: it means the Mac can hear or see you.
const COLORS: [[u8; 3]; 5] = [[130, 130, 130], [240, 180, 40], [90, 160, 240], [60, 200, 90], [230, 70, 60]];

/// (icon number, one-line summary)
fn status(st: &State) -> (usize, String) {
    let (mic, cam) = (st.mic_on.load(Relaxed), st.cam_on.load(Relaxed));
    if !mic && !cam {
        return (BLOCKED, "Mic and webcam blocked".into());
    }
    if !st.connected.load(Relaxed) {
        return (WAITING, "Waiting for the Pi".into());
    }
    // Live from the moment a device is wanted until the last data has gone out.
    let (packets, fps) = (st.mic_rate.load(Relaxed), st.cam_rate.load(Relaxed));
    let mic_live = mic && (st.want_mic() || packets > 0);
    let cam_live = cam && (st.want_cam() || fps > 0);
    let trouble = |on: bool, p: &std::sync::Mutex<String>| on && !p.lock().unwrap().is_empty();
    let (bad_mic, bad_cam) = (trouble(mic, &st.mic_problem), trouble(cam, &st.cam_problem));
    if !mic_live && !cam_live && !bad_mic && !bad_cam {
        let blocked = if !mic { ", mic blocked" } else if !cam { ", webcam blocked" } else { "" };
        return (STANDBY, format!("Standby, nothing is being sent{blocked}"));
    }
    let part = |on: bool, bad: bool, live: bool, good: String| match (on, bad, live) {
        (false, ..) => "blocked".to_string(),
        (_, true, _) => "problem".to_string(),
        (.., false) => "standby".to_string(),
        _ => good,
    };
    let text = format!(
        "Mic {}, webcam {}",
        part(mic, bad_mic, mic_live, "LIVE".into()),
        part(cam, bad_cam, cam_live, if fps > 0 { format!("LIVE ({fps} fps)") } else { "starting".into() }),
    );
    (if bad_mic || bad_cam { PROBLEM } else { LIVE }, text)
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let (n, text) = STATE.get().map_or((0, String::new()), |s| status(s));
    let mut d = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: TRAY,
        hIcon: HICON(ICONS.get().map_or(0, |i| i[n]) as _),
        ..Default::default()
    };
    for (to, from) in d.szTip.iter_mut().take(127).zip(format!("Nightwire: {text}").encode_utf16()) {
        *to = from;
    }
    d
}

unsafe fn show_menu(hwnd: HWND, st: &State) -> windows::core::Result<()> {
    let menu = CreatePopupMenu()?;
    let item = |m: HMENU, id: usize, text: &str, on: bool| {
        AppendMenuW(m, if on { MF_CHECKED } else { MF_UNCHECKED }, id, &HSTRING::from(text))
    };
    let label = |text: &str| AppendMenuW(menu, MF_GRAYED, 0, &HSTRING::from(text.replace('&', "&&")));
    let line = || AppendMenuW(menu, MF_SEPARATOR, 0, None);

    label(&status(st).1)?;
    for (on, p, what) in [(&st.mic_on, &st.mic_problem, "Mic"), (&st.cam_on, &st.cam_problem, "Webcam")] {
        let p = p.lock().unwrap();
        if on.load(Relaxed) && !p.is_empty() {
            label(&format!("{what}: {}", p.chars().take(90).collect::<String>()))?;
        }
    }
    line()?;
    item(menu, MIC, "Allow microphone", st.mic_on.load(Relaxed))?;
    item(menu, CAM, "Allow webcam", st.cam_on.load(Relaxed))?;
    line()?;
    let mics = CreatePopupMenu()?;
    let chosen = st.mic_name.lock().unwrap().clone();
    item(mics, DEFAULT_MIC, "Windows default", chosen.is_none())?;
    for (i, m) in st.mics.lock().unwrap().iter().enumerate() {
        item(mics, DEFAULT_MIC + 1 + i, &m.replace('&', "&&"), chosen.as_ref() == Some(m))?;
    }
    AppendMenuW(menu, MF_POPUP, mics.0 as usize, w!("Microphone"))?;
    item(menu, STEADY, "Keep 30 fps in dim light", st.steady_fps.load(Relaxed))?;
    item(menu, STARTUP, "Start with Windows", starts_with_windows())?;
    line()?;
    item(menu, LOG, "Open log", false)?;
    item(menu, QUIT, "Quit", false)?;

    let mut p = POINT::default();
    GetCursorPos(&mut p)?;
    let _ = SetForegroundWindow(hwnd); // so that a click elsewhere closes the menu
    let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, None, hwnd, None);
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    DestroyMenu(menu)
}

unsafe fn clicked(hwnd: HWND, st: &State, id: usize) {
    let flip = |b: &AtomicBool| !b.fetch_xor(true, Relaxed);
    match id {
        MIC => log(&format!("microphone {}", if flip(&st.mic_on) { "allowed" } else { "blocked" })),
        CAM => log(&format!("webcam {}", if flip(&st.cam_on) { "allowed" } else { "blocked" })),
        STEADY => {
            flip(&st.steady_fps);
        }
        STARTUP => return set_startup(!starts_with_windows()),
        LOG => {
            ShellExecuteW(None, w!("open"), &HSTRING::from(log_path().as_os_str()), None, None, SW_SHOWNORMAL);
            return;
        }
        QUIT => {
            let _ = DestroyWindow(hwnd);
            return;
        }
        DEFAULT_MIC => *st.mic_name.lock().unwrap() = None,
        n if n > DEFAULT_MIC => {
            if let Some(m) = st.mics.lock().unwrap().get(n - DEFAULT_MIC - 1) {
                *st.mic_name.lock().unwrap() = Some(m.clone());
            }
        }
        _ => return,
    }
    st.save();
    let _ = Shell_NotifyIconW(NIM_MODIFY, &tray_data(hwnd));
}

unsafe extern "system" fn on_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(st) = STATE.get() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        TRAY if matches!(lp.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => {
            if let Err(e) = show_menu(hwnd, st) {
                log(&format!("menu: {e}"));
            }
        }
        WM_COMMAND => clicked(hwnd, st, wp.0 & 0xFFFF),
        WM_TIMER => {
            let d = tray_data(hwnd);
            // Fails if Windows was not ready for the icon at login: add it then.
            if !Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() {
                let _ = Shell_NotifyIconW(NIM_ADD, &d);
            }
        }
        WM_DESTROY => {
            let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
            log("quit");
            PostQuitMessage(0);
        }
        // Explorer restarted: the icon has to be added again.
        m if m == TASKBAR_CREATED.load(Relaxed) && m != 0 => {
            let _ = Shell_NotifyIconW(NIM_ADD, &tray_data(hwnd));
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// Runs the tray icon until the user picks Quit.
pub fn run(st: Arc<State>) {
    if st.first_run {
        set_startup(true);
        st.save();
    } else if starts_with_windows() {
        set_startup(true); // keeps the path right if the folder was moved
    }
    let _ = STATE.set(st);
    let _ = ICONS.set(COLORS.map(icon));
    let result = unsafe {
        (|| -> windows::core::Result<()> {
            let module = GetModuleHandleW(None)?;
            let class = WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: module.into(), lpszClassName: w!("nightwire-tray"), ..Default::default() };
            RegisterClassW(&class);
            TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0), class.lpszClassName, w!("Nightwire"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(module.into()), None,
            )?;
            let _ = Shell_NotifyIconW(NIM_ADD, &tray_data(hwnd));
            SetTimer(Some(hwnd), 1, 500, None);
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            Ok(())
        })()
    };
    if let Err(e) = result {
        log(&format!("tray: {e}"));
        error_box(&format!("Nightwire could not show its tray icon: {e}"));
    }
}
