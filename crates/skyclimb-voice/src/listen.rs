//! The listening pipeline shared by the live path and `transcribe`: VAD, recogniser, segmenter
//! and the pause rule. Feed it 16 kHz audio with the instant the last sample was captured; it
//! returns what happened, stamped with wall-clock instants derived from sample positions.

use std::time::{Duration, Instant};

use crate::intent;
use crate::segment::Segmenter;
use crate::stt::{PreviewJob, SAMPLE_RATE, Stt};
use crate::vad::{FRAME, Vad, VadEvent};

#[derive(Clone, Copy, Debug)]
pub struct ListenOpts {
    /// Silence that ends a clause.
    pub pause_ms: u64,
    /// Silence that ends a clause whose words so far are exactly a stop phrase.
    pub stop_pause_ms: u64,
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
            preview_ms: 250,
            preview_max_secs: 4.0,
        }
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
}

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
        }
    }

    /// Wall instant of a VAD frame index, from the sample clock.
    fn frame_instant(&self, frame: u64) -> Option<Instant> {
        let at = self.last_at?;
        let behind = self.fed.saturating_sub(frame * FRAME as u64);
        at.checked_sub(Duration::from_secs_f64(behind as f64 / SAMPLE_RATE as f64))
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
    pub fn set_preview(&mut self, seg_id: u64, text: &str) -> bool {
        if seg_id != self.seg_id {
            return false;
        }
        self.preview_pending = self.seg.pending(text);
        self.note_shown();
        true
    }

    /// A preview job is due (caller decides where to run it).
    pub fn preview_due(&mut self, now: Instant) -> Option<PreviewJob> {
        if self.opts.preview_ms == 0 || !self.seg_has_speech || !self.vad.speaking() {
            return None;
        }
        if self.stt.segment_audio_secs() > self.opts.preview_max_secs {
            return None;
        }
        // Previews re-decode the whole open segment, so they get dearer as it grows: space them
        // at least 1.5 times the audio they cover times a nominal 0.1 real-time factor.
        let adaptive = (self.stt.segment_audio_secs() * 150.0) as u64;
        let interval = self.opts.preview_ms.max(adaptive);
        if self
            .last_preview
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(interval))
        {
            return None;
        }
        self.last_preview = Some(now);
        self.stt.preview_job()
    }

    pub fn push(&mut self, samples: &[f32], at: Instant) -> Vec<Heard> {
        let mut out = Vec::new();
        self.fed += samples.len() as u64;
        self.last_at = Some(at);
        for e in self.vad.push(samples) {
            let VadEvent::SpeechStart(f) = e;
            self.seg_has_speech = true;
            out.push(Heard::SpeechStart(self.frame_instant(f).unwrap_or(at)));
        }
        if let Some(text) = self.stt.accept(samples) {
            for c in self.seg.on_partial(&text) {
                out.push(Heard::Clause {
                    text: c,
                    cut: Cut::Joiner,
                    speech_end: None,
                    stable_ms: None,
                });
            }
            self.note_shown();
            out.push(Heard::Partial(self.seg.pending(&text)));
        }
        let silence = self.vad.silence_ms().unwrap_or(0);
        let need = if intent::is_stop(&self.display_pending()) {
            self.opts.stop_pause_ms
        } else {
            self.opts.pause_ms
        };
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
        let (first, second) = self.stt.finish_segment(self.seg.committed() == 0);
        let text = match second {
            Some(s) if !s.is_empty() => s,
            _ => first,
        };
        self.shown.clear();
        self.seg_has_speech = false;
        self.seg_id += 1;
        self.preview_pending.clear();
        self.last_preview = None;
        self.seg.on_segment_end(&text).map(|text| Heard::Clause {
            text,
            cut,
            speech_end,
            stable_ms,
        })
    }
}
