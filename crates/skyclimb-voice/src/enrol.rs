//! Voice enrolment from the settings window: five phrases recorded from the microphone the user
//! talks to skyclimb with, checked and turned into a profile by skyclimb-voiceid, then a short
//! check round. While it records, microphone audio goes here only, never to the recogniser, so
//! a phrase such as "close every window" is never acted on. No audio is kept.

use std::collections::VecDeque;

use skyclimb_ui::host::{EnrolPhase, EnrolView};
use skyclimb_voiceid::{EnrolConfig, Enroller, Problem, enroll::PHRASES};

const RATE: usize = 16_000;
const FRAME: usize = RATE / 50; // 20 ms
const PREROLL: usize = RATE * 3 / 10;
const END_QUIET_FRAMES: usize = 40; // 0.8 s
const MAX_SAMPLES: usize = RATE * 8;
const ONSET_FRAMES: usize = 3;
pub const NEED: usize = 5;
/// Phrases for the check round: a long yes (usually recognised) and a bare one (usually unsure).
pub const CHECKS: &[&str] = &["Yes, please go ahead and do it.", "Yes."];

/// Cuts one spoken phrase out of the microphone stream: from just before speech starts until
/// 0.8 s of quiet, or 8 s.
#[derive(Default)]
pub struct Cutter {
    frame: Vec<f32>,
    pre: VecDeque<f32>,
    rec: Vec<f32>,
    loud_run: usize,
    quiet_run: usize,
    started: bool,
    /// Background level in dBFS, from quiet frames.
    floor: Option<f32>,
}

fn db(frame: &[f32]) -> f32 {
    let e = frame.iter().map(|x| x * x).sum::<f32>() / frame.len().max(1) as f32;
    10.0 * (e + 1e-12).log10()
}

impl Cutter {
    pub fn reset(&mut self) {
        *self = Cutter {
            floor: self.floor,
            ..Cutter::default()
        };
    }

    fn threshold(&self) -> f32 {
        self.floor.map_or(-45.0, |f| (f + 12.0).max(-50.0))
    }

    /// Feeds samples; returns a finished phrase when one ends.
    pub fn push(&mut self, samples: &[f32]) -> Option<Vec<f32>> {
        for &s in samples {
            self.frame.push(s);
            if self.frame.len() < FRAME {
                continue;
            }
            let frame = std::mem::take(&mut self.frame);
            let level = db(&frame);
            let loud = level > self.threshold();
            if self.started {
                self.rec.extend_from_slice(&frame);
                self.quiet_run = if loud { 0 } else { self.quiet_run + 1 };
                if self.quiet_run >= END_QUIET_FRAMES || self.rec.len() >= MAX_SAMPLES {
                    let out = std::mem::take(&mut self.rec);
                    self.reset();
                    return Some(out);
                }
                continue;
            }
            if loud {
                self.loud_run += 1;
            } else {
                self.loud_run = 0;
                self.floor = Some(match self.floor {
                    Some(f) => f * 0.95 + level * 0.05,
                    None => level,
                });
            }
            self.pre.extend(frame.iter().copied());
            while self.pre.len() > PREROLL {
                self.pre.pop_front();
            }
            if self.loud_run >= ONSET_FRAMES {
                self.started = true;
                self.rec = self.pre.drain(..).collect();
                self.quiet_run = 0;
            }
        }
        None
    }
}

pub enum Step {
    /// Show the view again; nothing else to do.
    Show,
    /// The profile was saved: the verifier must be opened again.
    Saved,
}

/// One enrolment in progress.
pub struct Session {
    pub enroller: Enroller,
    pub cutter: Cutter,
    /// Index into `PHRASES` of the phrase being asked for.
    pub phrase: usize,
    /// In the check round: which check.
    pub check: Option<usize>,
    pub accepted_checks: usize,
    pub view: EnrolView,
}

impl Session {
    pub fn new(enroller: Enroller) -> Session {
        let mut s = Session {
            enroller,
            cutter: Cutter::default(),
            phrase: 0,
            check: None,
            accepted_checks: 0,
            view: EnrolView::default(),
        };
        s.show();
        s
    }

    fn show(&mut self) {
        self.view.phase = match self.check {
            Some(i) => EnrolPhase::Recording {
                index: i,
                of: CHECKS.len(),
                text: CHECKS[i].to_string(),
                test: true,
            },
            None => EnrolPhase::Recording {
                index: self.enroller.samples().len(),
                of: NEED,
                text: PHRASES[self.phrase % PHRASES.len()].to_string(),
                test: false,
            },
        };
    }

    /// One recorded phrase. `check` scores a check phrase against the saved profile.
    pub fn take(&mut self, audio: &[f32], check: &mut dyn FnMut(&[f32]) -> skyclimb_voiceid::Decision) -> Step {
        if let Some(i) = self.check {
            let line = match check(audio) {
                skyclimb_voiceid::Decision::Accept => {
                    self.accepted_checks += 1;
                    (true, format!("\u{201c}{}\u{201d}: recognised as you.", CHECKS[i]))
                }
                skyclimb_voiceid::Decision::Unsure => (
                    true,
                    format!(
                        "\u{201c}{}\u{201d}: not sure, so a spoken yes would still need the code.",
                        CHECKS[i]
                    ),
                ),
                skyclimb_voiceid::Decision::Reject => (
                    false,
                    format!(
                        "\u{201c}{}\u{201d}: did not sound like you. Enrol again if this keeps happening.",
                        CHECKS[i]
                    ),
                ),
            };
            self.view.phrases.push(line);
            if i + 1 < CHECKS.len() {
                self.check = Some(i + 1);
                self.show();
            } else {
                self.view.phase = EnrolPhase::Idle;
                self.view.result = Some(format!(
                    "Done. Recognised you in {} of {} checks. A short \u{201c}yes\u{201d} is often too short to tell; the code works then. Turn on Recognise my voice below to use it.",
                    self.accepted_checks,
                    CHECKS.len()
                ));
            }
            return Step::Show;
        }
        let n = self.enroller.samples().len();
        match self.enroller.add(audio) {
            Ok(s) => {
                let secs = s.analysis.speech_ms as f32 / 1000.0;
                self.view.phrases.push((true, format!("Good: {secs:.1} s of speech.")));
                self.phrase += 1;
            }
            Err(p) => {
                self.view.phrases.push((false, format!("{p} Say it again.")));
                if matches!(p, Problem::Inconsistent { .. }) {
                    // A different phrase may go better than the same one again.
                    self.phrase += 1;
                }
            }
        }
        if self.enroller.samples().len() > n && self.enroller.samples().len() >= NEED {
            match self.enroller.finish() {
                Ok(profile) => match profile.save(&skyclimb_voiceid::profile::default_path()) {
                    Ok(_) => {
                        self.view.enrolled = true;
                        self.view.phrases.push((true, "Voice saved.".into()));
                        self.check = Some(0);
                        self.show();
                        return Step::Saved;
                    }
                    Err(e) => {
                        self.view.phase = EnrolPhase::Idle;
                        self.view.result = Some(format!("Could not save the voice: {e}"));
                        return Step::Show;
                    }
                },
                Err(Problem::Inconsistent { index, score }) => {
                    self.enroller.remove(index);
                    self.view.phrases.push((false, Problem::Inconsistent { index, score }.to_string()));
                    self.phrase += 1;
                }
                Err(p) => self.view.phrases.push((false, p.to_string())),
            }
        }
        self.show();
        Step::Show
    }
}

/// Loads the model (downloading it first when missing; the panel says so before the user starts).
pub fn prepare_model() -> Result<std::path::PathBuf, String> {
    let m = skyclimb_voiceid::model::DEFAULT;
    let dir = m.dir();
    if !m.is_installed(&dir) {
        m.download(&dir, true)?;
    }
    Ok(dir)
}

pub fn new_enroller(dir: &std::path::Path) -> Result<Enroller, String> {
    let e = skyclimb_voiceid::Embedder::load(dir, skyclimb_voiceid::LoadOpts::default()).map_err(|e| e.to_string())?;
    Ok(Enroller::new(e, skyclimb_voiceid::model::DEFAULT, EnrolConfig::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(secs: f32, amp: f32) -> Vec<f32> {
        (0..(secs * RATE as f32) as usize).map(|i| amp * (i as f32 * 0.07).sin()).collect()
    }

    #[test]
    fn a_phrase_is_cut_at_the_pause_with_a_little_before_it() {
        let mut c = Cutter::default();
        assert!(c.push(&tone(1.0, 0.001)).is_none());
        assert!(c.push(&tone(2.0, 0.3)).is_none());
        let got = c.push(&tone(1.0, 0.001)).expect("ends after 0.8 s of quiet");
        let secs = got.len() as f32 / RATE as f32;
        assert!((2.7..3.4).contains(&secs), "{secs}");
        // Nothing more until someone speaks again.
        assert!(c.push(&tone(2.0, 0.001)).is_none());
    }

    #[test]
    fn a_long_phrase_stops_at_eight_seconds() {
        let mut c = Cutter::default();
        c.push(&tone(0.5, 0.001));
        let got = c.push(&tone(10.0, 0.3)).expect("cut at the limit");
        assert!(got.len() <= MAX_SAMPLES + FRAME);
    }
}
