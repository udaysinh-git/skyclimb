//! Energy voice activity detector on 10 ms frames with an adaptive noise floor.
//!
//! It only answers "is someone talking right now" for pause detection and the speech-start
//! timestamp; the recogniser decides what was said.

pub const FRAME: usize = 160; // 10 ms at 16 kHz

pub struct Vad {
    floor_db: f32,
    pending: Vec<f32>,
    speaking: bool,
    /// Consecutive voiced / unvoiced frames.
    run_voiced: u32,
    run_silent: u32,
    frames: u64,
    last_voiced_frame: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadEvent {
    /// Speech began; value is the frame index (10 ms units since the detector started).
    SpeechStart(u64),
}

impl Default for Vad {
    fn default() -> Self {
        Self::new()
    }
}

impl Vad {
    pub fn new() -> Self {
        Self {
            floor_db: -60.0,
            pending: Vec::with_capacity(FRAME),
            speaking: false,
            run_voiced: 0,
            run_silent: 0,
            frames: 0,
            last_voiced_frame: None,
        }
    }

    /// Processes samples; returns speech-start events found inside them.
    pub fn push(&mut self, samples: &[f32]) -> Vec<VadEvent> {
        let mut out = Vec::new();
        for &s in samples {
            self.pending.push(s);
            if self.pending.len() == FRAME {
                if let Some(e) = self.frame() {
                    out.push(e);
                }
                self.pending.clear();
            }
        }
        out
    }

    fn frame(&mut self) -> Option<VadEvent> {
        let energy = self.pending.iter().map(|x| x * x).sum::<f32>() / FRAME as f32;
        let db = 10.0 * (energy + 1e-12).log10();
        // Noise floor: falls fast, rises slowly, so speech does not drag it up.
        if db < self.floor_db {
            self.floor_db = 0.7 * self.floor_db + 0.3 * db;
        } else {
            self.floor_db += 0.002 * (db - self.floor_db);
        }
        self.floor_db = self.floor_db.clamp(-90.0, -25.0);
        let voiced = db > -55.0 && db > self.floor_db + 12.0;
        self.frames += 1;
        if voiced {
            self.run_voiced += 1;
            self.run_silent = 0;
            self.last_voiced_frame = Some(self.frames);
        } else {
            self.run_silent += 1;
            self.run_voiced = 0;
        }
        if !self.speaking && self.run_voiced >= 3 {
            self.speaking = true;
            return Some(VadEvent::SpeechStart(self.frames - 3));
        }
        // Re-arm after a short gap so speech after a clause pause gets its own start time.
        if self.speaking && self.run_silent >= 25 {
            self.speaking = false;
        }
        None
    }

    /// Milliseconds of silence since the last voiced frame, or None if nothing voiced yet.
    pub fn silence_ms(&self) -> Option<u64> {
        self.last_voiced_frame.map(|f| (self.frames - f) * 10)
    }

    pub fn speaking(&self) -> bool {
        self.speaking
    }

    pub fn last_voiced_frame(&self) -> Option<u64> {
        self.last_voiced_frame
    }
}
