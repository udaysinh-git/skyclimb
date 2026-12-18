//! Short sounds that say what happened without words: heard, working, done, needs you, stopped.
//! Made here as small WAV buffers (no files) and played with `PlaySoundW`, quietly. They can be
//! turned off (menu, "sounds off", `--cues off`), and are never played when speech goes to silent
//! buffers (tests and `--ui-demo`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    /// A request was heard and taken.
    Heard,
    /// The agent started on it.
    Working,
    Done,
    /// A question waits for yes or no.
    NeedsYou,
    Stopped,
}

static ON: AtomicBool = AtomicBool::new(false);
/// "Sound volume" in percent (60 is the cue's own level, about -20 dBFS).
static VOLUME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(60);

pub fn set_volume(pct: u32) {
    VOLUME.store(pct.min(100), Ordering::Relaxed);
}
/// Set once for the process: no cue is ever played (silent speech, tests, demo).
static NEVER: AtomicBool = AtomicBool::new(false);

pub fn set_on(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed) && !NEVER.load(Ordering::Relaxed)
}

pub fn never() {
    NEVER.store(true, Ordering::Relaxed);
}

const RATE: u32 = 22_050;

/// Notes as (frequency Hz, start ms, length ms).
fn notes(c: Cue) -> &'static [(f32, f32, f32)] {
    match c {
        Cue::Heard => &[(880.0, 0.0, 60.0)],
        Cue::Working => &[(660.0, 0.0, 50.0), (660.0, 90.0, 50.0)],
        Cue::Done => &[(784.0, 0.0, 90.0), (1047.0, 80.0, 140.0)],
        Cue::NeedsYou => &[(988.0, 0.0, 110.0), (740.0, 130.0, 110.0), (988.0, 260.0, 160.0)],
        Cue::Stopped => &[(523.0, 0.0, 110.0), (392.0, 100.0, 180.0)],
    }
}

/// A mono 16-bit WAV of the cue: soft sine notes with short fades, about -20 dBFS.
/// `wav` at a volume in percent (60: the cue's own level).
pub fn wav_at(c: Cue, pct: u32) -> Vec<u8> {
    let gain = pct.min(100) as f32 / 60.0;
    let ns = notes(c);
    let end_ms = ns.iter().map(|(_, s, l)| s + l).fold(0.0, f32::max) + 20.0;
    let n = (end_ms / 1000.0 * RATE as f32) as usize;
    let mut buf = vec![0f32; n];
    for &(f, s, l) in ns {
        let s0 = (s / 1000.0 * RATE as f32) as usize;
        let len = (l / 1000.0 * RATE as f32) as usize;
        let fade = (RATE as f32 * 0.008) as usize;
        for i in 0..len {
            let t = i as f32 / RATE as f32;
            let env = (i.min(len - i) as f32 / fade as f32).min(1.0) * (1.0 - 0.5 * i as f32 / len as f32);
            let v = (t * f * std::f32::consts::TAU).sin() + 0.2 * (t * f * 2.0 * std::f32::consts::TAU).sin();
            if let Some(x) = buf.get_mut(s0 + i) {
                *x += 0.1 * gain * env * v;
            }
        }
    }
    let data: Vec<u8> = buf
        .iter()
        .flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect();
    let mut w = Vec::with_capacity(44 + data.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    w
}

/// The cue at the current volume. Each buffer is kept for the life of the process (async
/// playback reads it after `play` returns); volumes come in 5% steps, so there are few.
fn buffer(c: Cue) -> &'static [u8] {
    type Bufs = std::sync::Mutex<std::collections::HashMap<(u8, u32), &'static [u8]>>;
    static B: OnceLock<Bufs> = OnceLock::new();
    let i = match c {
        Cue::Heard => 0,
        Cue::Working => 1,
        Cue::Done => 2,
        Cue::NeedsYou => 3,
        Cue::Stopped => 4,
    };
    let v = VOLUME.load(Ordering::Relaxed) / 5 * 5;
    let mut m = B.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry((i, v)).or_insert_with(|| Box::leak(wav_at(c, v).into_boxed_slice()))
}

/// Plays a cue if cues are on. Returns whether it was played.
pub fn play(c: Cue) -> bool {
    if !is_on() || cfg!(test) {
        return false;
    }
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    let b = buffer(c);
    // SAFETY: the buffer is a complete WAV in static memory, so it outlives the async playback.
    unsafe {
        PlaySoundW(
            windows::core::PCWSTR(b.as_ptr() as *const u16),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    }
    .as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_are_short_quiet_and_never_play_in_tests() {
        for c in [Cue::Heard, Cue::Working, Cue::Done, Cue::NeedsYou, Cue::Stopped] {
            let w = wav_at(c, 60);
            // Louder at 100%, silent at 0%.
            assert!(wav_at(c, 100)[44..].iter().zip(&w[44..]).any(|(a, b)| a != b));
            assert!(wav_at(c, 0)[44..].chunks(2).all(|b| i16::from_le_bytes([b[0], b[1]]) == 0));
            assert_eq!(&w[..4], b"RIFF");
            let secs = (w.len() - 44) as f32 / (RATE as f32 * 2.0);
            assert!(secs < 0.5, "{c:?} {secs}");
            let peak = w[44..]
                .chunks(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
                .max()
                .unwrap();
            assert!(peak < 8000, "{c:?} peak {peak}");
        }
        set_on(true);
        assert!(!play(Cue::Done));
        set_on(false);
    }
}
