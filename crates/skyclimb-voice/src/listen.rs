//! The listening pipeline shared by the live path and `transcribe`: VAD, recogniser, segmenter
//! and the pause rule. Feed it 16 kHz audio with the instant the last sample was captured; it
//! returns what happened, stamped with wall-clock instants derived from sample positions.

use std::time::{Duration, Instant};

use crate::intent;
use crate::segment::Segmenter;
use crate::stt::{PreviewJob, PreviewOut, SAMPLE_RATE, Stt};
use crate::vad::{FRAME, Vad, VadEvent};

#[derive(Clone, Copy, Debug)]
pub struct ListenOpts {
    /// Silence that ends a clause.
    pub pause_ms: u64,
    /// Silence that ends a clause whose words so far are exactly a stop phrase.
    pub stop_pause_ms: u64,
    /// Silence that ends a clause that already reads as a whole one-step command.
    pub complete_pause_ms: u64,
    /// Interval between preview decodes while speaking; 0 disables previews.
    pub preview_ms: u64,
    /// No previews for segments longer than this (cost grows with length).
    pub preview_max_secs: f32,
}

impl Default for ListenOpts {
    fn default() -> Self {
        Self {
            pause_ms: 350,
            stop_pause_ms: 150,
            complete_pause_ms: 200,
            preview_ms: 250,
            preview_max_secs: 4.0,
        }
    }
}

/// The silence that ends the open clause: short for a stop phrase, shorter than usual for a whole
/// one-step command, the usual pause otherwise (or longer while the clause is held open).
pub fn clause_pause(o: &ListenOpts, stop: bool, complete: bool, hold_ms: u64) -> u64 {
    if stop {
        o.stop_pause_ms
    } else if complete && hold_ms == 0 {
        o.complete_pause_ms.min(o.pause_ms)
    } else {
        o.pause_ms.max(hold_ms)
    }
}

#[cfg(test)]
mod pause_tests {
    use super::*;

    #[test]
    fn a_whole_command_ends_sooner_and_open_speech_keeps_its_pause() {
        let o = ListenOpts::default();
        assert_eq!(clause_pause(&o, false, false, 0), 350);
        assert_eq!(clause_pause(&o, false, true, 0), 200);
        assert_eq!(clause_pause(&o, true, true, 0), 150, "a stop is quicker still");
        assert_eq!(clause_pause(&o, false, true, 700), 700, "held open wins over complete");
        let slow = ListenOpts { pause_ms: 150, ..o };
        assert_eq!(clause_pause(&slow, false, true, 0), 150, "never longer than the usual pause");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    Pause,
    Joiner,
    Endpoint,
    Flush,
    /// Cloud backend: the server committed the segment after our commit request.
    Commit,
}

impl Cut {
    pub fn as_str(self) -> &'static str {
        match self {
            Cut::Pause => "pause",
            Cut::Joiner => "joiner",
            Cut::Endpoint => "endpoint",
            Cut::Flush => "flush",
            Cut::Commit => "commit",
        }
    }
}

pub enum Heard {
    SpeechStart(Instant),
    /// The unsent words of the open segment changed.
    Partial(String),
    /// A clause the recogniser considers finished. The release gate decides when it is sent.
    /// `stable_ms`: how long the shown words had not changed when it was cut.
    Clause {
        text: String,
        cut: Cut,
        speech_end: Option<Instant>,
        stable_ms: Option<f64>,
        /// Released from a cloud partial before the committed text: never an approval answer.
        early: bool,
    },
    /// Backend problem worth showing (cloud errors, lost connection).
    Error(String),
    /// The backend's final text for a clause it already released early from a partial.
    /// Nothing is sent again; this is kept to measure how often the early text was right.
    Final {
        released: String,
        text: String,
    },
}

pub struct Listener {
    pub stt: Stt,
    vad: Vad,
    seg: Segmenter,
    opts: ListenOpts,
    /// Samples fed so far and the capture instant of the latest one.
    fed: u64,
    last_at: Option<Instant>,
    seg_has_speech: bool,
    seg_id: u64,
    last_preview: Option<Instant>,
    /// Latest preview text for the current segment (unsent words only).
    preview_pending: String,
    /// When the shown words last changed.
    shown: String,
    shown_changed: Instant,
    /// Absolute sample index up to which the latest preview job covered the audio.
    preview_covered: u64,
    /// While an instant command has already acted on the open clause, its end waits this long
    /// (the action is done, so waiting costs nothing and lets "... and indigo on the right"
    /// extend it).
    hold_open_ms: u64,
    /// The open clause reads as a whole command (`complete`).
    complete: bool,
    /// The last 10 s of audio fed, for voice recognition (never written anywhere).
    ring: std::collections::VecDeque<f32>,
    /// Sample index where speech started in the open segment.
    speech_from: Option<u64>,
    /// The audio of the latest clause: its start in ms on the sample clock, and the samples.
    clause_audio: Option<(u64, Vec<f32>)>,
}

const RING: usize = 10 * SAMPLE_RATE as usize;

impl Listener {
    pub fn new(stt: Stt, opts: ListenOpts) -> Self {
        Self {
            stt,
            vad: Vad::new(),
            seg: Segmenter::new(),
            opts,
            fed: 0,
            last_at: None,
            seg_has_speech: false,
            seg_id: 0,
            last_preview: None,
            preview_pending: String::new(),
            shown: String::new(),
            shown_changed: Instant::now(),
            preview_covered: 0,
            hold_open_ms: 0,
            complete: false,
            ring: std::collections::VecDeque::with_capacity(RING),
            speech_from: None,
            clause_audio: None,
        }
    }

    /// The audio of the clause handed out last (from 100 ms before its speech began), with its
    /// start in ms on this listener's sample clock. For voice recognition only.
    pub fn clause_audio(&self) -> Option<(u64, Vec<f32>)> {
        self.clause_audio.clone()
    }

    /// Copies the open segment's speech so far as the latest clause's audio.
    fn keep_clause_audio(&mut self) {
        let Some(from) = self.speech_from else { return };
        let from = from.saturating_sub(SAMPLE_RATE as u64 / 10);
        let ring_start = self.fed - self.ring.len() as u64;
        let from = from.max(ring_start);
        let skip = (from - ring_start) as usize;
        let samples: Vec<f32> = self.ring.iter().skip(skip).copied().collect();
        self.clause_audio = Some((from * 1000 / SAMPLE_RATE as u64, samples));
    }

    /// Wall instant of a VAD frame index, from the sample clock.
    fn frame_instant(&self, frame: u64) -> Option<Instant> {
        self.sample_instant(frame * FRAME as u64)
    }

    /// Wall instant of an absolute sample index, from the sample clock.
    pub fn sample_instant(&self, sample: u64) -> Option<Instant> {
        let at = self.last_at?;
        let behind = self.fed.saturating_sub(sample);
        at.checked_sub(Duration::from_secs_f64(behind as f64 / SAMPLE_RATE as f64))
    }

    /// Words of the latest hypothesis with the instant each began, when the model reports it.
    pub fn words(&self) -> Vec<(String, Option<Instant>)> {
        self.stt
            .words()
            .iter()
            .map(|w| (w.text.clone(), w.at.and_then(|s| self.sample_instant(s))))
            .collect()
    }

    /// Sets the extra wait before the open clause ends (0 = the normal pause).
    pub fn hold_open(&mut self, ms: u64) {
        self.hold_open_ms = ms;
    }

    /// The open clause reads as a whole one-step command: `complete_pause_ms` ends it, unless it
    /// is held open.
    pub fn complete(&mut self, on: bool) {
        self.complete = on;
    }

    pub fn seg_id(&self) -> u64 {
        self.seg_id
    }

    pub fn speaking(&self) -> bool {
        self.vad.speaking()
    }

    pub fn silence_ms(&self) -> u64 {
        self.vad.silence_ms().unwrap_or(0)
    }

    fn note_shown(&mut self) {
        let d = self.display_pending();
        if d != self.shown {
            self.shown = d;
            self.shown_changed = self.last_at.unwrap_or_else(Instant::now);
        }
    }

    /// Unsent words for display: the live hypothesis, or the preview when it has more.
    pub fn display_pending(&self) -> String {
        let live = self.seg.pending(self.stt.text());
        if self.preview_pending.split_whitespace().count() > live.split_whitespace().count() {
            self.preview_pending.clone()
        } else {
            live
        }
    }

    /// Records a preview result for `seg_id`. Returns false if the segment has moved on.
    pub fn set_preview(&mut self, seg_id: u64, out: &PreviewOut) -> bool {
        if seg_id != self.seg_id {
            return false;
        }
        let Some(text) = self.stt.apply_preview(out) else { return false };
        self.preview_pending = self.seg.pending(&text);
        self.note_shown();
        true
    }

    /// A preview job is due (caller decides where to run it).
    pub fn preview_due(&mut self, now: Instant) -> Option<PreviewJob> {
        if self.opts.preview_ms == 0 || !self.seg_has_speech {
            return None;
        }
        // As soon as the user pauses, one more decode covers the last words, so an instant
        // command can fire inside the pause instead of after the clause ends.
        let last_voiced = self.vad.last_voiced_frame().map_or(0, |f| f * FRAME as u64);
        let silence = self.vad.silence_ms().unwrap_or(0);
        let pause_catch_up = (60..self.opts.pause_ms.max(self.hold_open_ms)).contains(&silence) && self.preview_covered < last_voiced;
        if !self.vad.speaking() && !pause_catch_up {
            return None;
        }
        // Non-streaming models only re-decode the open part after the frozen words, so this cap
        // does not stop their partials on long clauses.
        if self.stt.segment_audio_secs() > self.opts.preview_max_secs {
            return None;
        }
        // Previews re-decode the open part, so they get dearer as it grows: space them at least
        // 1.5 times the audio they cover times a nominal 0.1 real-time factor.
        let adaptive = (self.stt.segment_audio_secs() * 150.0) as u64;
        let interval = self.opts.preview_ms.max(adaptive);
        if !pause_catch_up
            && self
                .last_preview
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(interval))
        {
            return None;
        }
        self.last_preview = Some(now);
        self.preview_covered = self.fed;
        self.stt.preview_job()
    }

    pub fn push(&mut self, samples: &[f32], at: Instant) -> Vec<Heard> {
        let mut out = Vec::new();
        self.fed += samples.len() as u64;
        self.last_at = Some(at);
        self.ring.extend(samples.iter().copied());
        while self.ring.len() > RING {
            self.ring.pop_front();
        }
        for e in self.vad.push(samples) {
            let VadEvent::SpeechStart(f) = e;
            if !self.seg_has_speech {
                self.speech_from = Some(f * FRAME as u64);
            }
            self.seg_has_speech = true;
            out.push(Heard::SpeechStart(self.frame_instant(f).unwrap_or(at)));
        }
        if !self.seg_has_speech {
            self.stt.trim_idle(1000);
        }
        if let Some(text) = self.stt.accept(samples) {
            for c in self.seg.on_partial(&text) {
                self.keep_clause_audio();
                out.push(Heard::Clause {
                    text: c,
                    cut: Cut::Joiner,
                    speech_end: None,
                    stable_ms: None,
                    early: false,
                });
            }
            self.note_shown();
            out.push(Heard::Partial(self.seg.pending(&text)));
        }
        let silence = self.vad.silence_ms().unwrap_or(0);
        let need = clause_pause(
            &self.opts,
            intent::is_stop(&self.display_pending()),
            self.complete,
            self.hold_open_ms,
        );
        if self.seg_has_speech && silence >= need {
            out.extend(self.cut(Cut::Pause));
        } else if self.stt.is_endpoint() {
            out.extend(self.cut(Cut::Endpoint));
        }
        out
    }

    /// Ends the open segment now (pause, endpoint, or the user stopped listening).
    pub fn cut(&mut self, cut: Cut) -> Option<Heard> {
        let speech_end = self.vad.last_voiced_frame().and_then(|f| self.frame_instant(f));
        let stable_ms = self
            .last_at
            .map(|a| a.saturating_duration_since(self.shown_changed).as_secs_f64() * 1000.0);
        // The second pass re-decodes the whole segment, so it only replaces the text when no
        // joining word has already sent part of it.
        let (first, second) = self.stt.finish_segment(self.seg.committed() == 0, self.seg_has_speech);
        let text = match second {
            Some(s) if !s.is_empty() => s,
            _ => first,
        };
        self.keep_clause_audio();
        self.speech_from = None;
        self.shown.clear();
        self.seg_has_speech = false;
        self.seg_id += 1;
        self.preview_pending.clear();
        self.last_preview = None;
        self.hold_open_ms = 0;
        self.complete = false;
        self.seg.on_segment_end(&text).map(|text| Heard::Clause {
            text,
            cut,
            speech_end,
            stable_ms,
            early: false,
        })
    }
}
