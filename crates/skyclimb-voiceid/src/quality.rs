//! Signal checks on 16 kHz mono audio: how much of it is speech, how loud, how clipped, how
//! noisy. A plain energy detector on 10 ms frames, relative to the clip's own noise floor. It
//! is an estimate: steady loud noise without speech can pass as speech, and very quiet speech
//! can be missed. Good enough to refuse a bad enrolment sample or call a segment too short.

/// 10 ms at 16 kHz.
pub const FRAME: usize = 160;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Analysis {
    /// Frames judged to be speech, in ms.
    pub speech_ms: u32,
    /// Whole clip, in ms.
    pub total_ms: u32,
    /// RMS level of the speech frames, dBFS.
    pub speech_dbfs: f32,
    /// RMS level of the quietest tenth of frames, dBFS (the noise floor estimate).
    pub floor_dbfs: f32,
    /// `speech_dbfs - floor_dbfs`. Low for noisy clips, and also for clips that are speech end to
    /// end (no quiet frame to measure the floor from).
    pub snr_db: f32,
    /// Share of samples at or above 0.99 full scale.
    pub clipped: f32,
    /// First and last speech frame, as sample offsets (end exclusive). Empty when no speech.
    pub speech_start: usize,
    pub speech_end: usize,
}

fn db(power: f64) -> f32 {
    (10.0 * power.max(1e-12).log10()) as f32
}

/// Analyses a clip. Frames count as speech when they are at least 9 dB over the floor (or 20 dB
/// under the loudest frame, whichever is lower) and over -55 dBFS, with isolated frames removed.
pub fn analyse(samples: &[f32]) -> Analysis {
    let n = samples.len() / FRAME;
    let total_ms = (samples.len() * 1000 / 16_000) as u32;
    if n == 0 {
        return Analysis {
            total_ms,
            speech_dbfs: -120.0,
            floor_dbfs: -120.0,
            ..Default::default()
        };
    }
    let energy: Vec<f64> = samples
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|f| f.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() / FRAME as f64)
        .collect();
    let mut sorted = energy.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let floor = sorted[n / 10];
    let peak = sorted[n - 1];
    let floor_db = db(floor);
    let peak_db = db(peak);
    let thr_db = (floor_db + 9.0).min(peak_db - 20.0).max(-55.0);
    let raw: Vec<bool> = energy.iter().map(|&e| db(e) >= thr_db).collect();
    // Remove single-frame blips and fill single-frame holes.
    let mut voiced = raw.clone();
    for i in 0..n {
        let prev = i > 0 && raw[i - 1];
        let next = i + 1 < n && raw[i + 1];
        if raw[i] && !prev && !next {
            voiced[i] = false;
        }
        if !raw[i] && prev && next {
            voiced[i] = true;
        }
    }
    let count = voiced.iter().filter(|&&v| v).count();
    let speech_power = if count > 0 {
        energy.iter().zip(&voiced).filter(|(_, v)| **v).map(|(e, _)| *e).sum::<f64>() / count as f64
    } else {
        0.0
    };
    let first = voiced.iter().position(|&v| v);
    let last = voiced.iter().rposition(|&v| v);
    let clipped = samples.iter().filter(|s| s.abs() >= 0.99).count() as f32 / samples.len() as f32;
    let speech_dbfs = if count > 0 { db(speech_power) } else { -120.0 };
    Analysis {
        speech_ms: (count * 10) as u32,
        total_ms,
        speech_dbfs,
        floor_dbfs: floor_db,
        snr_db: if count > 0 { speech_dbfs - floor_db } else { 0.0 },
        clipped,
        speech_start: first.map_or(0, |f| f * FRAME),
        speech_end: last.map_or(0, |l| (l + 1) * FRAME),
    }
}

/// The clip from 100 ms before its first speech frame to 100 ms after its last, or the whole
/// clip when no speech was found.
pub fn trim(samples: &[f32], a: &Analysis) -> std::ops::Range<usize> {
    if a.speech_end <= a.speech_start {
        return 0..samples.len();
    }
    let pad = 10 * FRAME;
    a.speech_start.saturating_sub(pad)..(a.speech_end + pad).min(samples.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(secs: f32, amp: f32) -> Vec<f32> {
        (0..(secs * 16_000.0) as usize)
            .map(|i| amp * (i as f32 * 2.0 * std::f32::consts::PI * 220.0 / 16_000.0).sin())
            .collect()
    }

    #[test]
    fn finds_the_loud_part() {
        let mut x = vec![0.0005f32; 8000];
        x.extend(tone(1.0, 0.2));
        x.extend(vec![0.0005f32; 8000]);
        let a = analyse(&x);
        assert!((950..=1050).contains(&a.speech_ms), "{a:?}");
        assert_eq!(a.total_ms, 2000);
        assert!(a.snr_db > 30.0, "{a:?}");
        assert!(a.clipped == 0.0);
        let r = trim(&x, &a);
        assert!(r.start >= 6000 && r.start <= 8000 && r.end >= 24000 && r.end <= 26000, "{r:?}");
    }

    #[test]
    fn silence_is_not_speech() {
        let a = analyse(&vec![0.0f32; 16000]);
        assert_eq!(a.speech_ms, 0);
        assert_eq!(analyse(&[]).speech_ms, 0);
    }

    #[test]
    fn counts_clipping() {
        let a = analyse(&tone(1.0, 1.5).iter().map(|s| s.clamp(-1.0, 1.0)).collect::<Vec<_>>());
        assert!(a.clipped > 0.3, "{a:?}");
    }
}
