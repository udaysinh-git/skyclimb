//! Enrolment: collects several spoken phrases from the owner, checks each one, and builds a
//! [`Profile`]. The audio is analysed and turned into an embedding, then dropped.

use crate::model::ModelSpec;
use crate::profile::Profile;
use crate::quality::{self, Analysis};
use crate::{Embedder, dot, normalise};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnrolConfig {
    /// Phrases needed before [`Enroller::finish`] succeeds.
    pub min_samples: usize,
    /// Speech needed in each phrase, ms.
    pub min_sample_speech_ms: u32,
    /// Speech needed across all phrases, ms.
    pub min_total_speech_ms: u32,
    /// Speech quieter than this (dBFS, RMS of speech frames) is refused.
    pub min_dbfs: f32,
    /// More than this share of samples at full scale is refused.
    pub max_clipped: f32,
    /// Speech must be this far over the noise floor, dB. Only checked when the phrase has at
    /// least 300 ms of quiet to measure the floor from.
    pub min_snr_db: f32,
    /// Each phrase must score at least this against the mean of the others.
    pub min_consistency: f32,
}

impl Default for EnrolConfig {
    fn default() -> Self {
        Self {
            min_samples: 5,
            min_sample_speech_ms: 1_500,
            min_total_speech_ms: 10_000,
            min_dbfs: -42.0,
            max_clipped: 0.001,
            min_snr_db: 15.0,
            min_consistency: 0.45,
        }
    }
}

/// Why a phrase or the enrolment was refused. `Display` gives a sentence for the settings
/// window.
#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    TooShort {
        speech_ms: u32,
        need_ms: u32,
    },
    TooQuiet {
        dbfs: f32,
    },
    Clipped {
        share: f32,
    },
    Noisy {
        snr_db: f32,
    },
    /// Phrase `index` does not sound like the others (another voice, or very different
    /// conditions). Remove it and record it again.
    Inconsistent {
        index: usize,
        score: f32,
    },
    NotEnough {
        have: usize,
        need: usize,
    },
    NotEnoughSpeech {
        speech_ms: u32,
        need_ms: u32,
    },
    Model(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::TooShort { speech_ms, need_ms } => write!(
                f,
                "That was {:.1} s of speech; say the whole phrase ({:.1} s or more).",
                *speech_ms as f32 / 1000.0,
                *need_ms as f32 / 1000.0
            ),
            Problem::TooQuiet { dbfs } => {
                write!(f, "Too quiet ({dbfs:.0} dBFS). Speak up or move closer to the microphone.")
            }
            Problem::Clipped { share } => write!(
                f,
                "Too loud: {:.2}% of the recording is clipped. Speak a little further from the microphone.",
                share * 100.0
            ),
            Problem::Noisy { snr_db } => write!(
                f,
                "Too much background noise (speech only {snr_db:.0} dB over it). Try somewhere quieter."
            ),
            Problem::Inconsistent { index, score } => write!(
                f,
                "Phrase {} does not sound like the others (score {score:.2}). Record it again.",
                index + 1
            ),
            Problem::NotEnough { have, need } => write!(f, "{have} of {need} phrases recorded."),
            Problem::NotEnoughSpeech { speech_ms, need_ms } => write!(
                f,
                "{:.1} s of speech so far; {:.1} s needed. Record another phrase.",
                *speech_ms as f32 / 1000.0,
                *need_ms as f32 / 1000.0
            ),
            Problem::Model(s) => write!(f, "voice ID model: {s}"),
        }
    }
}

/// One accepted phrase.
#[derive(Clone, Debug)]
pub struct Sample {
    pub analysis: Analysis,
    embedding: Vec<f32>,
}

pub struct Enroller {
    embedder: Embedder,
    spec: &'static ModelSpec,
    pub cfg: EnrolConfig,
    samples: Vec<Sample>,
}

/// The phrases the settings window asks for: varied sounds, each about 2 to 3 s when read at a
/// normal pace, in the way the owner will talk to skyclimb.
pub const PHRASES: &[&str] = &[
    "Open my downloads folder and sort the files by date.",
    "Yes, go ahead and send that message now.",
    "Close every window except the one I am using.",
    "Turn the volume down and pause the music.",
    "No, cancel that and take me back to the desktop.",
    "Show me what is on my calendar for tomorrow morning.",
];

impl Enroller {
    pub fn new(embedder: Embedder, spec: &'static ModelSpec, cfg: EnrolConfig) -> Self {
        Self {
            embedder,
            spec,
            cfg,
            samples: Vec::new(),
        }
    }

    pub fn samples(&self) -> &[Sample] {
        &self.samples
    }

    pub fn speech_ms(&self) -> u32 {
        self.samples.iter().map(|s| s.analysis.speech_ms).sum()
    }

    /// Checks one recorded phrase (16 kHz mono) and keeps it if it passes.
    pub fn add(&mut self, audio: &[f32]) -> Result<&Sample, Problem> {
        let a = quality::analyse(audio);
        let c = &self.cfg;
        if a.speech_ms < c.min_sample_speech_ms {
            return Err(Problem::TooShort {
                speech_ms: a.speech_ms,
                need_ms: c.min_sample_speech_ms,
            });
        }
        if a.clipped > c.max_clipped {
            return Err(Problem::Clipped { share: a.clipped });
        }
        if a.speech_dbfs < c.min_dbfs {
            return Err(Problem::TooQuiet { dbfs: a.speech_dbfs });
        }
        if a.total_ms.saturating_sub(a.speech_ms) >= 300 && a.snr_db < c.min_snr_db {
            return Err(Problem::Noisy { snr_db: a.snr_db });
        }
        let embedding = self
            .embedder
            .embed(&audio[quality::trim(audio, &a)])
            .ok_or_else(|| Problem::Model("no embedding for this phrase".into()))?;
        // With two or more phrases kept, a new one must agree with them.
        if self.samples.len() >= 2 {
            let score = dot(&embedding, &mean(self.samples.iter().map(|s| &s.embedding)));
            if score < c.min_consistency {
                return Err(Problem::Inconsistent {
                    index: self.samples.len(),
                    score,
                });
            }
        }
        self.samples.push(Sample { analysis: a, embedding });
        Ok(self.samples.last().expect("just pushed"))
    }

    /// Drops phrase `index` (to record it again).
    pub fn remove(&mut self, index: usize) {
        if index < self.samples.len() {
            self.samples.remove(index);
        }
    }

    /// Each phrase's score against the mean of the others.
    pub fn consistency(&self) -> Vec<f32> {
        (0..self.samples.len())
            .map(|i| {
                let others = self.samples.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, s)| &s.embedding);
                dot(&self.samples[i].embedding, &mean(others))
            })
            .collect()
    }

    /// Checks the set as a whole and builds the profile. Refuses with too few phrases, too
    /// little speech, or a phrase that disagrees with the rest (the worst one is named).
    pub fn finish(&self) -> Result<Profile, Problem> {
        if self.samples.len() < self.cfg.min_samples {
            return Err(Problem::NotEnough {
                have: self.samples.len(),
                need: self.cfg.min_samples,
            });
        }
        if self.speech_ms() < self.cfg.min_total_speech_ms {
            return Err(Problem::NotEnoughSpeech {
                speech_ms: self.speech_ms(),
                need_ms: self.cfg.min_total_speech_ms,
            });
        }
        let cons = self.consistency();
        if let Some((index, &score)) = cons.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1))
            && score < self.cfg.min_consistency
        {
            return Err(Problem::Inconsistent { index, score });
        }
        Ok(Profile::new(
            self.spec,
            self.samples.iter().map(|s| s.embedding.clone()).collect(),
            self.samples.iter().map(|s| s.analysis.speech_ms).collect(),
        ))
    }
}

fn mean<'a>(it: impl Iterator<Item = &'a Vec<f32>>) -> Vec<f32> {
    let mut c: Vec<f32> = Vec::new();
    for e in it {
        if c.is_empty() {
            c = vec![0.0; e.len()];
        }
        for (a, b) in c.iter_mut().zip(e) {
            *a += b;
        }
    }
    normalise(&mut c);
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LoadOpts, model};

    /// A tone in quiet, `secs` long, between 0.3 s of near silence on each side.
    fn phrase(secs: f32, amp: f32) -> Vec<f32> {
        let mut x = vec![0.0002f32; 4800];
        x.extend((0..(secs * 16_000.0) as usize).map(|i| amp * (i as f32 * 0.07).sin() * (1.0 + 0.3 * (i as f32 * 0.001).sin())));
        x.extend(vec![0.0002f32; 4800]);
        x
    }

    #[test]
    fn refuses_bad_phrases_and_too_few() {
        let Some(dir) = model::find_installed() else {
            eprintln!("model not installed; skipped");
            return;
        };
        let e = Embedder::load(&dir, LoadOpts::default()).unwrap();
        let mut en = Enroller::new(e, model::DEFAULT, EnrolConfig::default());
        assert!(matches!(en.add(&phrase(0.8, 0.2)), Err(Problem::TooShort { .. })));
        // About -46 dBFS: found as speech, but too quiet to enrol.
        assert!(matches!(en.add(&phrase(2.0, 0.007)), Err(Problem::TooQuiet { .. })));
        let loud: Vec<f32> = phrase(2.0, 2.0).iter().map(|s| s.clamp(-1.0, 1.0)).collect();
        assert!(matches!(en.add(&loud), Err(Problem::Clipped { .. })));
        assert!(en.add(&phrase(2.0, 0.2)).is_ok());
        assert_eq!(en.samples().len(), 1);
        assert_eq!(en.finish().unwrap_err(), Problem::NotEnough { have: 1, need: 5 });
        for p in [
            Problem::TooShort {
                speech_ms: 800,
                need_ms: 1500,
            },
            Problem::Inconsistent { index: 2, score: 0.1 },
        ] {
            assert!(!p.to_string().is_empty());
        }
    }
}
