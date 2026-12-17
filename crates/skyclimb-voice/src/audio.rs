//! Microphone capture through cpal's WASAPI backend (shared mode), down-mixed to mono and
//! resampled to 16 kHz before it leaves the audio thread. Samples are only held in memory.

use std::sync::mpsc::Sender;
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat};

use crate::app::Ev;
use crate::stt::SAMPLE_RATE;

pub struct Capture {
    _stream: cpal::Stream,
    pub device: String,
    pub native_rate: u32,
    pub channels: u16,
}

pub fn start(tx: Sender<Ev>) -> Result<Capture, String> {
    let host = cpal::default_host();
    let device = host.default_input_device().ok_or("no default microphone")?;
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "default microphone".into());
    let config = device.default_input_config().map_err(|e| format!("microphone config: {e}"))?;
    let rate = config.sample_rate();
    let channels = config.channels();
    let format = config.sample_format();
    let stream_config: cpal::StreamConfig = config.into();
    let err_fn = |e: cpal::Error| eprintln!("microphone stream error: {e}");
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
    })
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
