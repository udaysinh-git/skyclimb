//! Microphone capture through cpal's WASAPI backend (shared mode), down-mixed to mono and
//! resampled to 16 kHz before it leaves the audio thread. Samples are only held in memory.
//!
//! Which microphone: the one chosen in the pop-up (by WASAPI endpoint id), or Windows' default
//! recording device. A stream opened on the default device ends with an error when Windows' default
//! changes or the device goes away; the core then opens the new default. A chosen device that is
//! unplugged falls back to the default until it comes back.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, Sample, SampleFormat};

use crate::app::Ev;
use crate::settings::MicChoice;
use crate::stt::SAMPLE_RATE;

pub struct Capture {
    _stream: cpal::Stream,
    pub device: String,
    pub native_rate: u32,
    pub channels: u16,
    /// The chosen device was missing, so this is the default instead.
    pub fallback: bool,
    /// Buffer overruns the driver reported (audio was dropped; the stream keeps running).
    pub xruns: Arc<AtomicU64>,
}

/// Why a stream stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicLost {
    /// The device went away (unplugged, disabled).
    Gone,
    /// Windows' default device changed, or the stream otherwise has to be opened again.
    Reopen,
    /// Something else failed; the stream may still be running.
    Other,
}

/// What to do after a stream error, by how often it has happened lately. A stream error never
/// ends the session: the worst case is "Mic off" with a note, and the user can turn it on again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicStep {
    /// Open the same choice again after this pause.
    Reopen(std::time::Duration),
    /// The chosen device keeps failing or is gone: use Windows' default microphone.
    UseDefault,
    /// Too many failures in a short time: stop trying on our own (Mic off, with a note).
    GiveUp,
}

/// Counts recent stream failures and picks the next step with a short backoff.
#[derive(Debug, Default)]
pub struct Recovery {
    recent: Vec<Instant>,
}

impl Recovery {
    const WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

    pub fn on_lost(&mut self, why: MicLost, now: Instant) -> MicStep {
        self.recent.retain(|t| now.saturating_duration_since(*t) < Self::WINDOW);
        self.recent.push(now);
        let n = self.recent.len();
        if n > 6 {
            return MicStep::GiveUp;
        }
        if why == MicLost::Gone || n > 3 {
            return MicStep::UseDefault;
        }
        // 200, 400, 800 ms.
        MicStep::Reopen(std::time::Duration::from_millis(100 << n))
    }
}

/// One capture device, from the device list only (it is not opened).
#[derive(Clone, Debug, PartialEq)]
pub struct MicInfo {
    pub id: String,
    pub name: String,
}

fn name_of(d: &cpal::Device) -> String {
    d.description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "microphone".into())
}

fn id_of(d: &cpal::Device) -> String {
    d.id().map(|i| i.to_string()).unwrap_or_default()
}

/// The default microphone's name, from the device list only (the device is not opened).
pub fn default_device_name() -> Option<String> {
    let device = cpal::default_host().default_input_device()?;
    Some(name_of(&device))
}

/// The capture devices Windows lists now, and which one is the default. Reads names only.
pub fn list() -> (Vec<MicInfo>, Option<String>) {
    let host = cpal::default_host();
    let default = host.default_input_device().map(|d| id_of(&d));
    let mut v: Vec<MicInfo> = host
        .input_devices()
        .map(|it| {
            it.map(|d| MicInfo {
                id: id_of(&d),
                name: name_of(&d),
            })
            .filter(|m| !m.id.is_empty())
            .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
    (v, default)
}

/// What to open for a choice, given the devices present: (device id or None for the default,
/// whether that is a fallback).
pub fn resolve(choice: &MicChoice, present: &[MicInfo]) -> (Option<String>, bool) {
    match choice {
        MicChoice::Default => (None, false),
        MicChoice::Device { id, .. } if present.iter().any(|m| &m.id == id) => (Some(id.clone()), false),
        MicChoice::Device { .. } => (None, true),
    }
}

/// The device a spoken or typed name means: an exact name, else the one name that contains every
/// word said. None when nothing or more than one fits.
pub fn by_name<'a>(said: &str, present: &'a [MicInfo]) -> Option<&'a MicInfo> {
    let said = said.trim().to_lowercase();
    if said.is_empty() {
        return None;
    }
    if let Some(m) = present.iter().find(|m| m.name.to_lowercase() == said) {
        return Some(m);
    }
    let words: Vec<&str> = said
        .split_whitespace()
        .filter(|w| !matches!(*w, "the" | "my" | "microphone" | "mic"))
        .collect();
    if words.is_empty() {
        return None;
    }
    let fits: Vec<&MicInfo> = present
        .iter()
        .filter(|m| {
            let n = m.name.to_lowercase();
            words.iter().all(|w| n.contains(w))
        })
        .collect();
    if fits.len() == 1 { Some(fits[0]) } else { None }
}

/// Opens a microphone and starts sending audio. Errors on the stream arrive as `Ev::MicLost`.
pub fn start(tx: Sender<Ev>, choice: &MicChoice, generation: u64) -> Result<Capture, String> {
    let host = cpal::default_host();
    let (present, _) = list();
    let (want, fallback) = resolve(choice, &present);
    let device = match &want {
        Some(id) => id
            .parse::<cpal::DeviceId>()
            .ok()
            .and_then(|i| host.device_by_id(&i))
            .ok_or("the chosen microphone is not available")?,
        None => host.default_input_device().ok_or("no microphone found")?,
    };
    let name = name_of(&device);
    let config = device.default_input_config().map_err(|e| format!("microphone config: {e}"))?;
    let rate = config.sample_rate();
    let channels = config.channels();
    let format = config.sample_format();
    let stream_config: cpal::StreamConfig = config.into();
    let etx = tx.clone();
    let xruns = Arc::new(AtomicU64::new(0));
    let xr = Arc::clone(&xruns);
    let err_fn = move |e: cpal::Error| {
        let lost = match e.kind() {
            // An overrun drops a little audio and the stream goes on: count it, nothing else.
            // (This is the "buffer underrun or overrun" message; it is not a reason to reopen.)
            ErrorKind::Xrun => {
                xr.fetch_add(1, Ordering::Relaxed);
                return;
            }
            ErrorKind::DeviceNotAvailable => MicLost::Gone,
            ErrorKind::StreamInvalidated | ErrorKind::DeviceChanged => MicLost::Reopen,
            _ => MicLost::Other,
        };
        eprintln!("microphone stream error: {e}");
        let _ = etx.send(Ev::MicLost(generation, lost));
    };
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, &stream_config, rate, channels, tx, err_fn)?,
        SampleFormat::I16 => build::<i16>(&device, &stream_config, rate, channels, tx, err_fn)?,
        SampleFormat::I32 => build::<i32>(&device, &stream_config, rate, channels, tx, err_fn)?,
        SampleFormat::U16 => build::<u16>(&device, &stream_config, rate, channels, tx, err_fn)?,
        other => return Err(format!("unsupported microphone sample format {other}")),
    };
    stream.play().map_err(|e| format!("cannot start microphone: {e}"))?;
    Ok(Capture {
        _stream: stream,
        device: name,
        native_rate: rate,
        channels,
        fallback,
        xruns,
    })
}

/// Opens Windows' default microphone (after the chosen one kept failing).
pub fn start_default(tx: Sender<Ev>, generation: u64) -> Result<Capture, String> {
    let mut c = start(tx, &MicChoice::Default, generation)?;
    c.fallback = true;
    Ok(c)
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    rate: u32,
    channels: u16,
    tx: Sender<Ev>,
    err_fn: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream, String>
where
    T: Sample + cpal::SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let resampler = if rate != SAMPLE_RATE {
        sherpa_onnx::LinearResampler::create(rate as i32, SAMPLE_RATE as i32)
    } else {
        None
    };
    let ch = channels.max(1) as usize;
    let mut mono: Vec<f32> = Vec::with_capacity(4096);
    device
        .build_input_stream(
            *config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let at = Instant::now();
                mono.clear();
                for frame in data.chunks(ch) {
                    let sum: f32 = frame.iter().map(|s| f32::from_sample(*s)).sum();
                    mono.push(sum / ch as f32);
                }
                let out = match &resampler {
                    Some(r) => r.resample(&mono, false),
                    None => mono.clone(),
                };
                if !out.is_empty() {
                    let _ = tx.send(Ev::Audio(out, at));
                }
            },
            err_fn,
            None,
        )
        .map_err(|e| format!("cannot open microphone: {e}"))
}

/// Input level as 0 to 5 bars, from the RMS of a chunk (dBFS: -60 is silence, -12 is loud).
pub fn level(samples: &[f32]) -> u8 {
    if samples.is_empty() {
        return 0;
    }
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    let db = 20.0 * rms.max(1e-6).log10();
    (((db + 60.0) / 48.0 * 5.0).round().clamp(0.0, 5.0)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mics() -> Vec<MicInfo> {
        vec![
            MicInfo {
                id: "wasapi:a".into(),
                name: "Microphone Array (Realtek Audio)".into(),
            },
            MicInfo {
                id: "wasapi:b".into(),
                name: "Headset Microphone (Jabra Evolve2)".into(),
            },
            MicInfo {
                id: "wasapi:c".into(),
                name: "Headset Microphone (Plantronics)".into(),
            },
        ]
    }

    #[test]
    fn a_missing_choice_falls_back_to_the_default() {
        let m = mics();
        assert_eq!(resolve(&MicChoice::Default, &m), (None, false));
        let jabra = MicChoice::Device {
            id: "wasapi:b".into(),
            name: "Headset Microphone (Jabra Evolve2)".into(),
        };
        assert_eq!(resolve(&jabra, &m), (Some("wasapi:b".into()), false));
        // Unplugged: the default, and say so.
        assert_eq!(resolve(&jabra, &m[..1]), (None, true));
    }

    #[test]
    fn names_pick_one_device_or_none() {
        let m = mics();
        assert_eq!(by_name("jabra", &m).map(|x| x.id.as_str()), Some("wasapi:b"));
        assert_eq!(by_name("the realtek microphone", &m).map(|x| x.id.as_str()), Some("wasapi:a"));
        // Two headsets: ambiguous, nothing is switched.
        assert!(by_name("headset", &m).is_none());
        assert!(by_name("usb", &m).is_none());
        assert!(by_name("microphone", &m).is_none());
    }

    #[test]
    fn stream_errors_back_off_then_fall_back_and_never_end_the_session() {
        use std::time::Duration;
        let mut r = Recovery::default();
        let t = Instant::now();
        assert_eq!(r.on_lost(MicLost::Reopen, t), MicStep::Reopen(Duration::from_millis(200)));
        assert_eq!(r.on_lost(MicLost::Other, t), MicStep::Reopen(Duration::from_millis(400)));
        assert_eq!(r.on_lost(MicLost::Reopen, t), MicStep::Reopen(Duration::from_millis(800)));
        assert_eq!(r.on_lost(MicLost::Reopen, t), MicStep::UseDefault);
        for _ in 0..2 {
            assert_eq!(r.on_lost(MicLost::Reopen, t), MicStep::UseDefault);
        }
        assert_eq!(r.on_lost(MicLost::Reopen, t), MicStep::GiveUp);
        // A minute later the count starts again.
        assert_eq!(
            r.on_lost(MicLost::Reopen, t + Duration::from_secs(61)),
            MicStep::Reopen(Duration::from_millis(200))
        );
        // An unplugged device goes straight to the default.
        assert_eq!(Recovery::default().on_lost(MicLost::Gone, t), MicStep::UseDefault);
    }

    #[test]
    fn level_maps_loudness_to_bars() {
        assert_eq!(level(&[]), 0);
        assert_eq!(level(&[0.0; 160]), 0);
        assert_eq!(level(&[0.25; 160]), 5);
        let quiet = level(&[0.003; 160]);
        assert!((1..=2).contains(&quiet), "{quiet}");
    }
}
