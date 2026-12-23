//! Webcam capture with Windows Media Foundation.

use crate::frame::{best_mode, Mode, Pixels, Quality, Raw, H, TOO_BIG, W};
use crate::net::{random_session, Net};
use crate::state::{log, report, State};
use anyhow::{anyhow, bail, Context, Result};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Media::KernelStreaming::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

pub fn start(st: Arc<State>, net: Arc<Net>) {
    std::thread::spawn(move || {
        let ready = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_LITE)
        };
        if let Err(e) = ready {
            report(&st.cam_problem, "webcam", &format!("Windows media features missing: {e}"));
            return;
        }
        loop {
            if st.want_cam() {
                match run(&st, &net) {
                    Ok(()) if st.want_cam() => {} // switching mode
                    Ok(()) => log("webcam: off"),
                    Err(e) => {
                        report(&st.cam_problem, "webcam", &explain(&e));
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            } else {
                report(&st.cam_problem, "webcam", "");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

fn explain(e: &anyhow::Error) -> String {
    let text = format!("{e:#}");
    if ["C00D3704", "C00D3EA3", "80070020", "80070005"].iter().any(|c| text.to_uppercase().contains(c)) {
        format!("in use by another app, or blocked in Windows privacy settings ({text})")
    } else {
        text
    }
}

/// Closes the webcam (and its light) when dropped.
struct Source(IMFMediaSource);
impl Drop for Source {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Shutdown() };
    }
}

fn open_first() -> Result<(String, Source)> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.context("attributes")?;
        attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut count) = (std::ptr::null_mut(), 0u32);
        MFEnumDeviceSources(&attrs, &mut list, &mut count)?;
        let mut found: Vec<IMFActivate> = Vec::new();
        for i in 0..count as usize {
            found.extend((*list.add(i)).take());
        }
        CoTaskMemFree(Some(list as _));
        let dev = found.first().ok_or(anyhow!("no webcam found"))?;
        let (mut name, mut len) = (PWSTR::null(), 0u32);
        dev.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut name, &mut len)?;
        let text = name.to_string().unwrap_or_default();
        CoTaskMemFree(Some(name.0 as _));
        Ok((text, Source(dev.ActivateObject()?)))
    }
}

fn pixels(g: &GUID) -> Option<Pixels> {
    [(MFVideoFormat_MJPG, Pixels::Mjpg), (MFVideoFormat_NV12, Pixels::Nv12), (MFVideoFormat_YUY2, Pixels::Yuy2)]
        .into_iter()
        .find(|(x, _)| x == g)
        .map(|(_, p)| p)
}

fn describe(stream: u32, index: u32, t: &IMFMediaType) -> Option<Mode> {
    unsafe {
        let p = pixels(&t.GetGUID(&MF_MT_SUBTYPE).ok()?)?;
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let rate = t.GetUINT64(&MF_MT_FRAME_RATE).ok()?; // numerator | denominator
        let fps = (rate >> 32) as f64 / ((rate as u32).max(1)) as f64;
        Some(Mode { stream, index, width: (size >> 32) as u32, height: size as u32, fps, pixels: p })
    }
}

fn all_modes(r: &IMFSourceReader) -> Vec<Mode> {
    let mut modes = Vec::new();
    for stream in 0..8 {
        for index in 0..500 {
            match unsafe { r.GetNativeMediaType(stream, index) } {
                Ok(t) => modes.extend(describe(stream, index, &t)),
                Err(e) if e.code() == MF_E_INVALIDSTREAMNUMBER => return modes,
                Err(_) => break,
            }
        }
    }
    modes
}

#[repr(C)]
#[derive(Default)]
struct CameraSetting {
    property: KSIDENTIFIER,
    value: i32,
    flags: u32,
    capabilities: u32,
}

/// Many webcams halve their frame rate in dim light to get a brighter picture
/// ("exposure priority"). 0 = always keep the full frame rate.
fn set_exposure_priority(src: &IMFMediaSource, value: i32) -> windows::core::Result<()> {
    let ks: IKsControl = src.cast()?;
    let mut s = CameraSetting::default();
    s.property.Anonymous.Anonymous.Set = PROPSETID_VIDCAP_CAMERACONTROL;
    s.property.Anonymous.Anonymous.Id = KSPROPERTY_CAMERACONTROL_AUTO_EXPOSURE_PRIORITY.0 as u32;
    s.property.Anonymous.Anonymous.Flags = 2; // KSPROPERTY_TYPE_SET
    s.value = value;
    s.flags = 2; // manual
    let size = std::mem::size_of::<CameraSetting>() as u32;
    let mut out = CameraSetting { value, flags: 2, ..Default::default() };
    let mut used = 0;
    unsafe { ks.KsProperty(&s.property, size, &mut out as *mut _ as _, size, &mut used) }
}

/// Set once the webcam's own JPEGs turn out too big; lasts until the app restarts.
static COMPRESS_HERE: AtomicBool = AtomicBool::new(false);

/// Streams until the switch is turned off (Ok) or something fails (Err).
fn run(st: &State, net: &Net) -> Result<()> {
    let (name, src) = open_first()?;
    let reader = unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 2)?;
        let a = a.context("attributes")?;
        a.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
        a.SetUINT32(&MF_LOW_LATENCY, 1)?;
        MFCreateSourceReaderFromMediaSource(&src.0, &a)?
    };
    let modes = all_modes(&reader);
    // Raw pictures at full speed, for when this PC does the compressing.
    let raw: Vec<Mode> = modes.iter().copied().filter(|m| m.pixels == Pixels::Nv12 && m.fps > 29.0).collect();
    let raw = best_mode(&raw);
    let chosen = if COMPRESS_HERE.load(Relaxed) { raw.or(best_mode(&modes)) } else { best_mode(&modes) };
    let Some(m) = chosen else {
        bail!("{name} has no {W}x{H} mode (found: {modes:?})");
    };
    let list: Vec<String> = modes
        .iter()
        .filter(|m| (m.width, m.height) == (W, H))
        .map(|m| format!("{:?}@{:.0}", m.pixels, m.fps))
        .collect();
    let full = unsafe {
        let t = reader.GetNativeMediaType(m.stream, m.index)?;
        reader.SetStreamSelection(ALL_STREAMS, false)?;
        reader.SetStreamSelection(m.stream, true)?;
        reader.SetCurrentMediaType(m.stream, None, &t).context("setting the webcam mode")?;
        t.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0) == MFNominalRange_0_255.0 as u32
    };
    log(&format!("webcam: {name}, {W}x{H} at {:.0} fps, {:?} (720p choices: {})", m.fps, m.pixels, list.join(" ")));
    let mut steady = None;

    let (session, mut id) = (random_session(), 0u32);
    let (mut jpeg, mut scratch) = (Vec::new(), Vec::new());
    let (mut quality, mut average) = (Quality::new(), 0usize);
    let (mut count, mut busy, mut bytes, mut since) = (0u32, Duration::ZERO, 0usize, Instant::now());
    while st.want_cam() {
        let want = st.steady_fps.load(Relaxed);
        if steady != Some(want) {
            steady = Some(want);
            match set_exposure_priority(&src.0, !want as i32) {
                Ok(()) => log(&format!("webcam: steady frame rate {}", if want { "on" } else { "off" })),
                Err(e) => log(&format!("webcam: frame rate in dim light can't be controlled here ({e})")),
            }
        }
        let (mut flags, mut sample) = (0u32, None);
        unsafe { reader.ReadSample(m.stream, 0, None, Some(&mut flags), None, Some(&mut sample)) }?;
        if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
            bail!("the webcam was disconnected");
        }
        let Some(sample) = sample else { continue };
        let start = Instant::now();
        let buf = unsafe { sample.ConvertToContiguousBuffer() }?;
        let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
        unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }?;
        let data: &[u8] = if ptr.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(ptr, len as usize) } };
        id = id.wrapping_add(1);
        if m.pixels == Pixels::Mjpg {
            if data.starts_with(&[0xFF, 0xD8]) {
                bytes += data.len();
                net.send_frame(session, id, data, &mut scratch);
                average = if average == 0 { data.len() } else { (average * 29 + data.len()) / 30 };
                if average > TOO_BIG && count > 30 && raw.is_some() {
                    log(&format!("webcam: its frames are too big ({} KB); compressing them here instead", average / 1024));
                    COMPRESS_HERE.store(true, Relaxed);
                    unsafe { buf.Unlock() }?;
                    return Ok(()); // the caller opens the webcam again right away
                }
            }
        } else if Raw::new(data, m.pixels, full).is_some_and(|r| r.to_jpeg(&mut jpeg, quality.get())) {
            bytes += jpeg.len();
            quality.learn(jpeg.len());
            net.send_frame(session, id, &jpeg, &mut scratch);
        }
        unsafe { buf.Unlock() }?;
        busy += start.elapsed();
        count += 1;
        if count == 1 {
            report(&st.cam_problem, "webcam", "");
        }
        if count == 150 {
            log(&format!(
                "webcam: {:.1} fps, {} KB per frame, {:.1} ms to prepare and send",
                149.0 / since.elapsed().as_secs_f64(),
                bytes / 150 / 1024,
                busy.as_secs_f64() * 1e3 / 150.0
            ));
        } else if count == 1 {
            since = Instant::now();
        }
    }
    Ok(())
}
