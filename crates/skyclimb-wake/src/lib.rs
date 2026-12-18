//! Local wake-phrase spotter for skyclimb's Asleep state.
//!
//! A small streaming keyword spotter (sherpa-onnx `KeywordSpotter`, GigaSpeech Zipformer, 3.3 M
//! parameters, int8) behind an energy gate, so it decodes only while someone is talking. Audio
//! never leaves the process and nothing is stored.
//!
//! ```no_run
//! use skyclimb_wake::{Config, Spotter};
//! let dir = skyclimb_wake::model::GIGASPEECH_3M.dir();
//! let mut spotter = Spotter::new(&dir, Config::default()).unwrap();
//! let chunk = vec![0f32; 1600]; // 16 kHz mono, any chunk size
//! if let Some(d) = spotter.accept(&chunk) {
//!     println!("{} at {} ms (started {} ms)", d.phrase, d.t_ms, d.start_ms);
//! }
//! ```

pub mod gate;
pub mod model;
pub mod tokens;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use sherpa_onnx::{KeywordSpotter, KeywordSpotterConfig, OnlineStream, OnlineTransducerModelConfig};

use gate::{FRAME, Gate, GateConfig, Step};
use tokens::Tokenizer;

pub const SAMPLE_RATE: u32 = 16_000;

/// One wake phrase.
#[derive(Clone, Debug, PartialEq)]
pub struct Phrase {
    /// Plain English words, for example "hey sky".
    pub text: String,
    /// Overrides [`Config::threshold`] for this phrase.
    pub threshold: Option<f32>,
    /// Overrides [`Config::boost`] for this phrase.
    pub boost: Option<f32>,
}

impl Phrase {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_string(),
            threshold: None,
            boost: None,
        }
    }
}

impl From<&str> for Phrase {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

/// The recommended phrase (see INTEGRATION.md for the measurements behind it).
pub const DEFAULT_PHRASE: &str = "okay sky";
/// The recommended threshold for [`DEFAULT_PHRASE`].
pub const DEFAULT_THRESHOLD: f32 = 0.15;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub phrases: Vec<Phrase>,
    /// Keyword threshold, 0..1: how sure the model must be. Higher means fewer false wakes and
    /// more missed ones. See [`Config::with_sensitivity`].
    pub threshold: f32,
    /// Boost added to each keyword token while it is being matched (sherpa-onnx
    /// `keywords_score`). Measured: 1.5 and 2.5 missed more phrases than 1.0, so leave it.
    pub boost: f32,
    /// Blank frames the model must emit after the last token before it fires.
    pub trailing_blanks: i32,
    /// Decoding paths kept per step. 16 misses about half as often as sherpa-onnx's default of 4
    /// in noise, for no measurable CPU.
    pub max_active_paths: i32,
    /// Energy gate in front of the model; None feeds every sample.
    pub gate: Option<GateConfig>,
    /// Fire only when the phrase starts after this much quiet (ms). 0 (the default) disables the
    /// check; it needs the gate. Measured for "sky" at 400 ms: false wakes in ordinary speech fell
    /// only from 7.5 to 6.6 per hour, and with other people talking in the background half the
    /// real wakes were lost, so it does not rescue a one-word phrase.
    pub pause_before_ms: u32,
    /// ONNX Runtime with no CPU arena, no memory patterns and no weight pre-packing. For this
    /// model it saves about 10 MB of working set over the defaults.
    pub lean: bool,
    pub threads: i32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            phrases: vec![Phrase::new(DEFAULT_PHRASE)],
            threshold: DEFAULT_THRESHOLD,
            boost: 1.0,
            trailing_blanks: 1,
            max_active_paths: 16,
            gate: Some(GateConfig::default()),
            pause_before_ms: 0,
            lean: true,
            threads: 1,
        }
    }
}

impl Config {
    pub fn with_phrases<I, P>(mut self, phrases: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<Phrase>,
    {
        self.phrases = phrases.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the threshold from a sensitivity slider, 0 (strict) to 1 (eager). 0.5 gives the
    /// recommended threshold; the ends map to 0.35 and 0.08.
    pub fn with_sensitivity(mut self, sensitivity: f32) -> Self {
        self.threshold = sensitivity_to_threshold(sensitivity);
        self
    }
}

/// Maps a 0..1 sensitivity to a keyword threshold (piecewise linear through
/// [`DEFAULT_THRESHOLD`] at 0.5).
pub fn sensitivity_to_threshold(s: f32) -> f32 {
    let s = s.clamp(0.0, 1.0);
    const STRICT: f32 = 0.35;
    const EAGER: f32 = 0.08;
    if s <= 0.5 {
        STRICT + (DEFAULT_THRESHOLD - STRICT) * (s / 0.5)
    } else {
        DEFAULT_THRESHOLD + (EAGER - DEFAULT_THRESHOLD) * ((s - 0.5) / 0.5)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    /// The phrase as given in [`Config::phrases`].
    pub phrase: String,
    /// When the spotter fired: audio time in ms since `Spotter::new` or the last `reset`, at the
    /// end of the chunk that completed the detection.
    pub t_ms: u64,
    /// Where to cut the ring buffer handed to the recogniser, on the same clock: the phrase start
    /// estimated from the model's token times minus 250 ms, and never later than 1.5 s before
    /// `t_ms`. Usually 0 to 0.4 s before the phrase starts; the phrase itself is then in the
    /// transcript and should be stripped there.
    pub start_ms: u64,
    /// Detection confidence in 0..1: the threshold the phrase passed. sherpa-onnx does not
    /// expose the keyword probability, so this is the configured threshold of the phrase that
    /// fired; compare it across phrases, not across detections.
    pub score: f32,
}

/// Errors from [`Spotter::new`].
#[derive(Debug)]
pub enum Error {
    Model(String),
    Phrase(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Model(s) => write!(f, "wake model: {s}"),
            Error::Phrase(s) => write!(f, "wake phrase: {s}"),
        }
    }
}

impl std::error::Error for Error {}

struct Keyword {
    phrase: String,
    threshold: f32,
}

/// Maps model stream positions back to input positions while the gate skips audio.
#[derive(Clone, Copy)]
struct Span {
    stream: u64,
    input: u64,
}

/// Margin taken off the first token time for `start_ms`: tokens are emitted a little after the
/// sound starts.
const START_MARGIN_MS: u64 = 250;
/// `start_ms` is at least this far before the detection. The token times are occasionally a
/// second late (2 of 54 detections in one long stream); this keeps the cut before the phrase.
const LOOKBACK_MS: u64 = 1_500;
/// After this much gated-out audio the stream is recreated, so its buffers and stale context do
/// not grow.
const FRESH_STREAM_AFTER_MS: u64 = 5_000;
/// Audio one decode step consumes: the pinned model's `decode_chunk_len` of 32 feature frames
/// at 10 ms. Token times restart at each keyword reset, so the reset point is counted in steps.
const STEP_SAMPLES: u64 = 32 * 160;

/// The wake-phrase spotter. Dropping it frees the model and the ONNX Runtime sessions.
pub struct Spotter {
    kws: KeywordSpotter,
    stream: OnlineStream,
    keywords: Vec<Keyword>,
    gate: Option<Gate>,
    pause_before_ms: u32,
    /// Partial 10 ms frame carried between calls.
    pending: Vec<f32>,
    /// Samples seen by `accept` since new / reset.
    input_pos: u64,
    /// Samples fed to the current stream.
    stream_pos: u64,
    spans: VecDeque<Span>,
    closed_samples: u64,
    /// Decode steps run on the current stream, and the count at its last keyword reset.
    steps: u64,
    steps_at_reset: u64,
    queued: VecDeque<Detection>,
    /// Audio waiting to go to the model (the pre-roll, or one frame).
    feed: Vec<f32>,
}

impl Spotter {
    /// Loads the model from `model_dir` (see [`model::GIGASPEECH_3M`]) and compiles `cfg.phrases`.
    pub fn new(model_dir: &Path, cfg: Config) -> Result<Self, Error> {
        let files = model::ModelFiles::find(model_dir).map_err(Error::Model)?;
        let tok = Tokenizer::load(model_dir).map_err(Error::Model)?;
        if cfg.phrases.is_empty() {
            return Err(Error::Phrase("no phrases".into()));
        }
        let mut keywords = Vec::new();
        let mut buf = String::new();
        for (i, p) in cfg.phrases.iter().enumerate() {
            let pieces = tok.encode(&p.text).map_err(Error::Phrase)?;
            let threshold = p.threshold.unwrap_or(cfg.threshold).clamp(0.0, 1.0);
            let boost = p.boost.unwrap_or(cfg.boost);
            buf.push_str(&format!("{} :{boost} #{threshold} @k{i}\n", pieces.join(" ")));
            keywords.push(Keyword {
                phrase: p.text.clone(),
                threshold,
            });
        }
        let s = |p: &Path| Some(p.to_string_lossy().into_owned());
        let mut c = KeywordSpotterConfig::default();
        c.model_config.transducer = OnlineTransducerModelConfig {
            encoder: s(&files.encoder),
            decoder: s(&files.decoder),
            joiner: s(&files.joiner),
        };
        c.model_config.tokens = s(&files.tokens);
        c.model_config.num_threads = cfg.threads.max(1);
        c.model_config.provider = Some(if cfg.lean {
            lean_provider(model_dir).map_err(Error::Model)?
        } else {
            "cpu".into()
        });
        c.model_config.debug = std::env::var_os("SKYCLIMB_WAKE_DEBUG").is_some();
        c.max_active_paths = cfg.max_active_paths;
        c.num_trailing_blanks = cfg.trailing_blanks;
        c.keywords_score = cfg.boost;
        c.keywords_threshold = cfg.threshold;
        c.keywords_buf = Some(buf);
        let kws = KeywordSpotter::create(&c).ok_or_else(|| Error::Model("sherpa-onnx rejected the model or keywords".into()))?;
        let stream = kws.create_stream();
        Ok(Self {
            kws,
            stream,
            keywords,
            gate: cfg.gate.map(Gate::new),
            pause_before_ms: cfg.pause_before_ms,
            pending: Vec::with_capacity(FRAME),
            input_pos: 0,
            stream_pos: 0,
            spans: VecDeque::new(),
            closed_samples: 0,
            steps: 0,
            steps_at_reset: 0,
            queued: VecDeque::new(),
            feed: Vec::with_capacity(FRAME * 64),
        })
    }

    /// The model pieces a phrase compiles to, or why it cannot be used. For a settings field
    /// that validates a typed phrase without loading the model.
    pub fn check_phrase(model_dir: &Path, phrase: &str) -> Result<Vec<String>, String> {
        Tokenizer::load(model_dir)?.encode(phrase)
    }

    /// Feeds 16 kHz mono samples (any chunk size, -1..1). Returns a detection if one completed;
    /// further detections from the same chunk come out of later calls (or [`Spotter::poll`]).
    pub fn accept(&mut self, samples: &[f32]) -> Option<Detection> {
        let Some(_) = self.gate else {
            self.feed_now(samples);
            return self.queued.pop_front();
        };
        let mut rest = samples;
        while !rest.is_empty() {
            let need = FRAME - self.pending.len();
            let take = need.min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == FRAME {
                let mut frame = [0f32; FRAME];
                frame.copy_from_slice(&self.pending);
                self.pending.clear();
                self.gated_frame(&frame);
            }
        }
        self.flush_feed();
        self.queued.pop_front()
    }

    /// Same as [`Spotter::accept`] for 16-bit PCM.
    pub fn accept_i16(&mut self, samples: &[i16]) -> Option<Detection> {
        let mut out = None;
        let mut buf = [0f32; 1024];
        for chunk in samples.chunks(buf.len()) {
            for (d, s) in buf.iter_mut().zip(chunk) {
                *d = f32::from(*s) / 32768.0;
            }
            if let Some(d) = self.accept(&buf[..chunk.len()]) {
                if out.is_none() {
                    out = Some(d);
                } else {
                    self.queued.push_front(d);
                }
            }
        }
        out
    }

    /// A detection left over from an earlier `accept` call.
    pub fn poll(&mut self) -> Option<Detection> {
        self.queued.pop_front()
    }

    /// Forgets all audio and restarts the clock at 0. Call when entering Asleep.
    pub fn reset(&mut self) {
        self.stream = self.kws.create_stream();
        if let Some(g) = &mut self.gate {
            g.reset();
        }
        self.pending.clear();
        self.input_pos = 0;
        self.stream_pos = 0;
        self.spans.clear();
        self.closed_samples = 0;
        self.steps = 0;
        self.steps_at_reset = 0;
        self.queued.clear();
        self.feed.clear();
    }

    /// Audio time seen so far (ms), on the clock of [`Detection::t_ms`].
    pub fn now_ms(&self) -> u64 {
        (self.input_pos + self.pending.len() as u64) * 1000 / u64::from(SAMPLE_RATE)
    }

    /// True while the energy gate is passing audio to the model.
    pub fn gate_open(&self) -> bool {
        self.gate.as_ref().is_none_or(Gate::is_open)
    }

    fn gated_frame(&mut self, frame: &[f32; FRAME]) {
        let gate = self.gate.as_mut().expect("gated_frame without a gate");
        match gate.step(frame) {
            Step::Skip => {
                self.input_pos += FRAME as u64;
                self.closed_samples += FRAME as u64;
                if self.closed_samples * 1000 / u64::from(SAMPLE_RATE) >= FRESH_STREAM_AFTER_MS && self.stream_pos > 0 {
                    self.stream = self.kws.create_stream();
                    self.stream_pos = 0;
                    self.spans.clear();
                    self.steps = 0;
                    self.steps_at_reset = 0;
                }
            }
            Step::Open => {
                self.closed_samples = 0;
                let pre: Vec<[f32; FRAME]> = gate.take_preroll().collect();
                // The pre-roll ends with this frame.
                let start = (self.input_pos + FRAME as u64).saturating_sub((pre.len() * FRAME) as u64);
                self.push_span(start);
                for f in &pre {
                    self.feed.extend_from_slice(f);
                }
                self.input_pos += FRAME as u64;
            }
            Step::Feed => {
                self.feed.extend_from_slice(frame);
                self.input_pos += FRAME as u64;
            }
        }
        // Fed frame by frame, so `t_ms` is exact to 10 ms. The model only runs once a whole
        // chunk has arrived, so this costs nothing extra.
        self.flush_feed();
    }

    fn push_span(&mut self, input: u64) {
        let stream = self.stream_pos + self.feed.len() as u64;
        self.spans.push_back(Span { stream, input });
        while self.spans.len() > 64 {
            self.spans.pop_front();
        }
    }

    fn flush_feed(&mut self) {
        if self.feed.is_empty() {
            return;
        }
        let feed = std::mem::take(&mut self.feed);
        self.decode(&feed);
        self.feed = feed;
        self.feed.clear();
    }

    /// Ungated: every sample goes to the model.
    fn feed_now(&mut self, samples: &[f32]) {
        if self.spans.is_empty() {
            self.spans.push_back(Span {
                stream: self.stream_pos,
                input: self.input_pos,
            });
        }
        // The input clock moves with the model clock.
        self.input_pos += samples.len() as u64;
        self.decode_at(samples, false);
    }

    fn decode(&mut self, samples: &[f32]) {
        self.decode_at(samples, true);
    }

    fn decode_at(&mut self, samples: &[f32], gated: bool) {
        self.stream.accept_waveform(SAMPLE_RATE as i32, samples);
        self.stream_pos += samples.len() as u64;
        while self.kws.is_ready(&self.stream) {
            self.kws.decode(&self.stream);
            self.steps += 1;
            let Some(r) = self.kws.get_result(&self.stream) else {
                continue;
            };
            if r.keyword.is_empty() {
                continue;
            }
            self.kws.reset(&self.stream);
            let base = self.steps_at_reset * STEP_SAMPLES;
            self.steps_at_reset = self.steps;
            if std::env::var_os("SKYCLIMB_WAKE_DEBUG").is_some() {
                eprintln!(
                    "kws: stream {} ms, input {} ms, reset base {} ms, {}",
                    self.stream_pos / 16,
                    self.input_pos / 16,
                    base / 16,
                    r.json
                );
            }
            let Some(k) = r
                .keyword
                .strip_prefix('k')
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| self.keywords.get(i))
            else {
                continue;
            };
            let t_ms = self.input_pos * 1000 / u64::from(SAMPLE_RATE);
            // Token times are seconds since the last keyword reset.
            let first = r.timestamps.first().copied().unwrap_or(r.start_time).max(0.0);
            let start_stream = base + (f64::from(first) * f64::from(SAMPLE_RATE)) as u64;
            let start_input = self.stream_to_input(start_stream);
            // Never later than LOOKBACK_MS before the detection: a cut that is too early only
            // hands the recogniser a little more audio, one that is too late loses words.
            let start_ms = (start_input * 1000 / u64::from(SAMPLE_RATE))
                .saturating_sub(START_MARGIN_MS)
                .min(t_ms.saturating_sub(LOOKBACK_MS));
            if gated && self.pause_before_ms > 0 && !self.had_pause_before(start_ms) {
                continue;
            }
            self.queued.push_back(Detection {
                phrase: k.phrase.clone(),
                t_ms,
                start_ms,
                score: k.threshold,
            });
        }
    }

    fn stream_to_input(&self, stream: u64) -> u64 {
        match self.spans.iter().rev().find(|s| s.stream <= stream) {
            Some(s) => s.input + (stream - s.stream),
            None => self.spans.front().map_or(0, |s| s.input),
        }
    }

    /// Was the audio before `start_ms` quiet for `pause_before_ms`?
    fn had_pause_before(&self, start_ms: u64) -> bool {
        let Some(g) = &self.gate else { return true };
        let now_ms = self.input_pos * 1000 / u64::from(SAMPLE_RATE);
        // The estimate carries START_MARGIN_MS of slack; look before that.
        let ago = (now_ms.saturating_sub(start_ms) / 10) as usize;
        let frames = (self.pause_before_ms / 10) as usize;
        // No history that far back (just started, or a very long phrase): let it through.
        g.voiced_fraction(ago, frames).is_none_or(|f| f <= 0.1)
    }
}

/// Lean ONNX Runtime settings, written to a small config file next to the model and handed to
/// sherpa-onnx as `cpu:<file>` (the same mechanism skyclimb-voice uses): no CPU memory arena,
/// no memory-pattern planning, no weight pre-packing.
fn lean_provider(model_dir: &Path) -> Result<String, String> {
    let cfg = "# written by skyclimb-wake\nEnableCpuMemArena=0\nEnableMemPattern=0\nSessionConfig.session.disable_prepacking=1\n";
    let path: PathBuf = model_dir.join("ort-lean.cfg");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(cfg) {
        std::fs::write(&path, cfg).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(format!("cpu:{}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitivity_maps_through_the_default() {
        assert!((sensitivity_to_threshold(0.5) - DEFAULT_THRESHOLD).abs() < 1e-6);
        assert!((sensitivity_to_threshold(0.0) - 0.35).abs() < 1e-6);
        assert!((sensitivity_to_threshold(1.0) - 0.08).abs() < 1e-6);
        assert!(sensitivity_to_threshold(0.25) > sensitivity_to_threshold(0.75));
    }

    fn installed() -> Option<PathBuf> {
        let d = model::find_installed();
        if d.is_none() {
            eprintln!("model not installed; skipped (set SKYCLIMB_WAKE_MODEL)");
        }
        d
    }

    #[test]
    fn silence_never_fires_and_resets_the_clock() {
        let Some(dir) = installed() else { return };
        let mut s = Spotter::new(&dir, Config::default().with_phrases(["sky", "hey sky", "okay sky"])).unwrap();
        let chunk = vec![0f32; 480];
        for _ in 0..200 {
            assert_eq!(s.accept(&chunk), None);
        }
        assert_eq!(s.now_ms(), 6000);
        assert!(!s.gate_open());
        s.reset();
        assert_eq!(s.now_ms(), 0);
        let pcm = vec![0i16; 1000];
        assert_eq!(s.accept_i16(&pcm), None);
        assert_eq!(s.now_ms(), 62);
    }

    #[test]
    fn rejects_unspellable_phrases() {
        let Some(dir) = installed() else { return };
        let e = Spotter::new(&dir, Config::default().with_phrases(["sky 9"]));
        assert!(matches!(e, Err(Error::Phrase(_))));
        assert_eq!(Spotter::check_phrase(&dir, "hey sky").unwrap().join(" "), "▁HE Y ▁S K Y");
    }
}
