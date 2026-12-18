//! Energy gate in front of the model: 10 ms frames of pre-emphasised audio, an adaptive noise
//! floor (the rule of skyclimb-voice's `vad.rs`, plus a 300 ms warm-up after a reset), a short
//! pre-roll so the start of a word is not lost, and a hangover so the model sees the quiet it
//! needs after a phrase to fire.

use std::collections::VecDeque;

pub const FRAME: usize = 160; // 10 ms at 16 kHz

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GateConfig {
    /// A frame counts as voiced when it is this many dB above the noise floor...
    pub margin_db: f32,
    /// ...and above this absolute level (dBFS).
    pub min_db: f32,
    /// Consecutive voiced frames that open the gate.
    pub open_frames: u32,
    /// Audio kept from before the gate opened and fed with it.
    pub preroll_ms: u32,
    /// Quiet audio still fed after the last voiced frame.
    pub hangover_ms: u32,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            margin_db: 5.0,
            min_db: -60.0,
            open_frames: 2,
            preroll_ms: 300,
            hangover_ms: 800,
        }
    }
}

/// What to do with one 10 ms frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Gate closed: do not feed.
    Skip,
    /// Gate open: feed this frame.
    Feed,
    /// Gate just opened: feed the pre-roll (which ends with this frame).
    Open,
}

pub struct Gate {
    cfg: GateConfig,
    floor_db: f32,
    open: bool,
    run_voiced: u32,
    run_quiet: u32,
    preroll: VecDeque<[f32; FRAME]>,
    /// Voiced flag per frame for the last few seconds (newest at the back).
    history: VecDeque<bool>,
    frames: u32,
    /// Last sample of the previous frame, for the pre-emphasis.
    prev: f32,
}

const HISTORY_FRAMES: usize = 400;
/// The first 300 ms after a reset only learn the noise floor.
const WARMUP_FRAMES: u32 = 30;

impl Gate {
    pub fn new(cfg: GateConfig) -> Self {
        Self {
            cfg,
            floor_db: -60.0,
            open: false,
            run_voiced: 0,
            run_quiet: 0,
            preroll: VecDeque::with_capacity((cfg.preroll_ms / 10) as usize + 1),
            history: VecDeque::with_capacity(HISTORY_FRAMES),
            frames: 0,
            prev: 0.0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Classifies one frame and updates the state.
    pub fn step(&mut self, frame: &[f32; FRAME]) -> Step {
        // Energy after pre-emphasis (y = x[n] - 0.97 x[n-1]): fans, hum and rumble sit low in
        // the spectrum and swing a lot from frame to frame; without this a laptop fan held the
        // gate open 99% of the time, with it 0%, while speech still opens it as before.
        let mut energy = 0f32;
        for &x in frame {
            let y = x - 0.97 * self.prev;
            self.prev = x;
            energy += y * y;
        }
        let energy = energy / FRAME as f32;
        let db = 10.0 * (energy + 1e-12).log10();
        self.frames += 1;
        let warming = self.frames <= WARMUP_FRAMES;
        if warming {
            // Learn the floor from the quietest frame of the first 300 ms, so a steady fan does
            // not hold the gate open for the seconds the slow rise below would take.
            self.floor_db = if self.frames == 1 { db } else { self.floor_db.min(db) };
        } else if db < self.floor_db {
            // Noise floor: falls fast, rises slowly, so speech does not drag it up.
            self.floor_db = 0.7 * self.floor_db + 0.3 * db;
        } else {
            self.floor_db += 0.002 * (db - self.floor_db);
        }
        self.floor_db = self.floor_db.clamp(-90.0, -25.0);
        let voiced = !warming && db > self.cfg.min_db && db > self.floor_db + self.cfg.margin_db;
        if self.history.len() == HISTORY_FRAMES {
            self.history.pop_front();
        }
        self.history.push_back(voiced);
        if voiced {
            self.run_voiced += 1;
            self.run_quiet = 0;
        } else {
            self.run_voiced = 0;
            self.run_quiet += 1;
        }
        if self.open {
            if self.run_quiet * 10 >= self.cfg.hangover_ms {
                self.open = false;
            }
            return Step::Feed;
        }
        let keep = (self.cfg.preroll_ms / 10).max(1) as usize;
        if self.preroll.len() >= keep {
            self.preroll.pop_front();
        }
        self.preroll.push_back(*frame);
        if self.run_voiced >= self.cfg.open_frames {
            self.open = true;
            return Step::Open;
        }
        Step::Skip
    }

    /// The pre-roll frames (oldest first), emptied.
    pub fn take_preroll(&mut self) -> impl Iterator<Item = [f32; FRAME]> + '_ {
        self.preroll.drain(..)
    }

    /// Fraction of voiced frames among the `frames` frames that ended `ago` frames before the
    /// newest one. None when the history does not reach back that far.
    pub fn voiced_fraction(&self, ago: usize, frames: usize) -> Option<f32> {
        let n = self.history.len();
        if frames == 0 || ago + frames > n {
            return None;
        }
        let end = n - ago;
        let v = self.history.range(end - frames..end).filter(|v| **v).count();
        Some(v as f32 / frames as f32)
    }

    pub fn reset(&mut self) {
        let cfg = self.cfg;
        *self = Self::new(cfg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amp: f32) -> [f32; FRAME] {
        let mut f = [0f32; FRAME];
        for (i, s) in f.iter_mut().enumerate() {
            *s = amp * (i as f32 * 0.3).sin();
        }
        f
    }

    #[test]
    fn stays_shut_in_silence_and_opens_on_speech() {
        let mut g = Gate::new(GateConfig::default());
        for _ in 0..200 {
            assert_eq!(g.step(&tone(0.0005)), Step::Skip);
        }
        assert_eq!(g.step(&tone(0.1)), Step::Skip);
        assert_eq!(g.step(&tone(0.1)), Step::Open);
        assert_eq!(g.take_preroll().count(), 30);
        assert_eq!(g.step(&tone(0.1)), Step::Feed);
        // Hangover: about 80 quiet frames are still fed, then it shuts. (The first quiet frame
        // still carries the edge of the loud one through the pre-emphasis.)
        let mut fed = 0;
        while g.is_open() {
            assert_eq!(g.step(&tone(0.0005)), Step::Feed);
            fed += 1;
            assert!(fed <= 82, "gate did not shut");
        }
        assert!(fed >= 80, "shut after {fed} frames");
        assert_eq!(g.step(&tone(0.0005)), Step::Skip);
        assert_eq!(g.voiced_fraction(0, 50), Some(0.0));
        assert!(g.voiced_fraction(81, 3).unwrap() > 0.5);
    }

    #[test]
    fn steady_noise_raises_the_floor() {
        let mut g = Gate::new(GateConfig::default());
        // The warm-up learns a steady noise at once, so it never opens the gate.
        for _ in 0..3000 {
            assert_ne!(g.step(&tone(0.02)), Step::Open);
        }
        assert!(!g.is_open());
        // Speech well above that noise still does.
        assert_eq!(g.step(&tone(0.2)), Step::Skip);
        assert_eq!(g.step(&tone(0.2)), Step::Open);
    }
}
