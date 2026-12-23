//! Microphone capture. Samples go out on the network straight from the audio
//! driver's own thread, so nothing waits in between.

use crate::net::{AudioSink, Net};
use crate::state::{log, report, State};
use anyhow::{anyhow, bail, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn start(st: Arc<State>, net: Arc<Net>, tone: bool) {
    std::thread::spawn(move || if tone { tone_loop(st, net) } else { mic_loop(st, net) });
}

fn name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| d.to_string())
}

/// The device to use right now: the chosen one, or Windows' default.
fn pick(want: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    match want {
        None => host.default_input_device().ok_or(anyhow!("Windows has no default microphone")),
        Some(w) => host
            .input_devices()?
            .find(|d| name(d).to_lowercase().contains(&w.to_lowercase()))
            .ok_or(anyhow!("{w} is not connected")),
    }
}

fn mic_loop(st: Arc<State>, net: Arc<Net>) {
    let mut open: Option<(String, cpal::Stream)> = None;
    let broken = Arc::new(AtomicBool::new(false));
    let mut last_look = None::<Instant>;
    loop {
        // Every 2 s: notice a changed default mic and refresh the menu's list.
        let look = last_look.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if !st.want_mic() {
            if open.take().is_some() {
                log("mic: off");
            }
            report(&st.mic_problem, "mic", "");
        } else if look || open.is_none() {
            let want = st.mic_name.lock().unwrap().clone();
            let failed = broken.swap(false, Relaxed);
            let result = pick(want.as_deref()).and_then(|dev| {
                let n = name(&dev);
                if failed || open.as_ref().is_none_or(|(o, _)| *o != n) {
                    open = None; // close the old one first
                    open = Some((n, capture(&dev, net.clone(), broken.clone())?));
                }
                Ok(())
            });
            match result {
                Ok(()) => report(&st.mic_problem, "mic", ""),
                Err(e) => {
                    open = None;
                    report(&st.mic_problem, "mic", &e.to_string());
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
        // After opening the mic, because listing devices is slow and the Mac may be waiting.
        if look {
            last_look = Some(Instant::now());
            if let Ok(devs) = cpal::default_host().input_devices() {
                *st.mics.lock().unwrap() = devs.map(|d| name(&d)).collect();
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn capture(dev: &cpal::Device, net: Arc<Net>, broken: Arc<AtomicBool>) -> Result<cpal::Stream> {
    let f = dev.default_input_config()?;
    let cfg = StreamConfig { channels: f.channels(), sample_rate: f.sample_rate(), buffer_size: cpal::BufferSize::Default };
    let sink = AudioSink::new(net, f.sample_rate());
    let stream = match f.sample_format() {
        SampleFormat::F32 => build::<f32>(dev, cfg, sink, broken),
        SampleFormat::I16 => build::<i16>(dev, cfg, sink, broken),
        SampleFormat::I32 => build::<i32>(dev, cfg, sink, broken),
        SampleFormat::U8 => build::<u8>(dev, cfg, sink, broken),
        other => bail!("unsupported sample format {other:?}"),
    }?;
    stream.play()?;
    log(&format!("mic: {} ({} Hz, {} channels)", name(dev), f.sample_rate(), f.channels()));
    Ok(stream)
}

fn build<T>(dev: &cpal::Device, cfg: StreamConfig, mut sink: AudioSink, broken: Arc<AtomicBool>) -> Result<cpal::Stream>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let ch = cfg.channels as usize;
    let data = move |data: &[T], _: &cpal::InputCallbackInfo| {
        for frame in data.chunks_exact(ch) {
            sink.push(frame.iter().map(|x| x.to_sample::<f32>()).sum::<f32>() / ch as f32);
        }
    };
    let error = move |e: cpal::Error| {
        // A single glitch is harmless; anything else means reopening the mic.
        if !e.to_string().contains("underrun or overrun") {
            log(&format!("mic: {e}"));
            broken.store(true, Relaxed);
        }
    };
    Ok(dev.build_input_stream(cfg, data, error, None)?)
}

/// `--tone`: a 440 Hz beep instead of the mic, for tests.
fn tone_loop(st: Arc<State>, net: Arc<Net>) {
    let mut sink = AudioSink::new(net, 48_000);
    let (mut phase, mut next) = (0f64, Instant::now());
    loop {
        for _ in 0..240 {
            if st.want_mic() {
                sink.push((phase * std::f64::consts::TAU).sin() as f32 * 0.3);
            }
            phase = (phase + 440.0 / 48_000.0) % 1.0;
        }
        next += Duration::from_millis(5);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}
