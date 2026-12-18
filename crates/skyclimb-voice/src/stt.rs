//! Streaming recogniser: a thin wrapper over a sherpa-onnx online transducer (or streaming CTC).
//!
//! Audio goes in as 16 kHz mono f32. The live stream decodes whenever the model has a full chunk.
//! Greedy transducer search only appends tokens, so its hypothesis never rewrites shown words.
//! Beam search (needed for hotwords) may rewrite the last words of the open segment.
//!
//! The default model (Kroko) decodes in 1.28 s chunks, so the live hypothesis moves in steps.
//! Two things hide that:
//! - `finish_segment` pads the open segment with silence at a pause, so a clause is complete as
//!   soon as the pause is detected rather than when the next chunk fills;
//! - `PreviewJob` re-decodes the short open segment on a throwaway stream of the same recogniser
//!   (on another thread) to show words while they are spoken.
//!
//! Optionally a second, non-streaming model re-decodes each finished segment (`SecondPass`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OnlineModelConfig, OnlineNemoCtcModelConfig, OnlineRecognizer, OnlineRecognizerConfig,
    OnlineStream, OnlineTransducerModelConfig,
};

pub const SAMPLE_RATE: u32 = 16_000;

/// The files that make up a streaming model.
#[derive(Clone, Debug)]
pub struct ModelFiles {
    pub kind: ModelKind,
    pub tokens: PathBuf,
}

#[derive(Clone, Debug)]
pub enum ModelKind {
    Transducer {
        encoder: PathBuf,
        decoder: PathBuf,
        joiner: PathBuf,
    },
    /// A single `model*.onnx` streaming CTC model (NeMo fast-conformer).
    Ctc { model: PathBuf },
}

/// First `prefix*.onnx` in `dir`, preferring int8 files when both exist.
fn pick(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut hits: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            n.starts_with(prefix) && n.ends_with(".onnx")
        })
        .collect();
    hits.sort_by_key(|p| (!p.to_string_lossy().contains("int8"), p.clone()));
    hits.into_iter().next()
}

/// The model directory (of `any_file`) if it holds external weight files (`*.weights`,
/// `*.onnx.data`).
fn weights_dir(any_file: &Path) -> Option<PathBuf> {
    let dir = any_file.parent()?;
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .any(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.ends_with(".weights") || n.ends_with(".onnx.data")
        })
        .then(|| dir.to_path_buf())
}

impl ModelFiles {
    /// Finds `encoder*.onnx`, `decoder*.onnx`, `joiner*.onnx` (or `model*.onnx`) and `tokens.txt`.
    pub fn find(dir: &Path) -> Result<Self, String> {
        let tokens = dir.join("tokens.txt");
        if !tokens.is_file() {
            return Err(format!("no tokens.txt in {}", dir.display()));
        }
        let kind = match (pick(dir, "encoder"), pick(dir, "decoder"), pick(dir, "joiner")) {
            (Some(encoder), Some(decoder), Some(joiner)) => ModelKind::Transducer { encoder, decoder, joiner },
            _ => match pick(dir, "model") {
                Some(model) => ModelKind::Ctc { model },
                None => return Err(format!("no encoder/decoder/joiner or model .onnx in {}", dir.display())),
            },
        };
        Ok(Self { kind, tokens })
    }
}

/// ONNX Runtime session options, passed to sherpa-onnx through a provider config file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrtOpts {
    /// CPU memory arena: keeps freed activation buffers for reuse.
    pub arena: bool,
    /// Memory pattern planning: preallocates one block per input shape.
    pub mem_pattern: bool,
    /// Weight pre-packing for faster int8 / fp32 matrix products (costs a packed copy).
    pub prepack: bool,
    /// ONNX Runtime graph optimisation level (0 none, 1 basic, 2 extended, 99 all); None keeps
    /// the runtime default (all).
    pub opt_level: Option<u8>,
}

impl Default for OrtOpts {
    /// Arena, memory pattern and pre-packing off. With the weights in an external file (see
    /// `onnx_ext`) this takes Kroko from about 167 MB private while listening to about 66 MB, and
    /// the peak while speaking from about 210 MB to about 90 MB, with identical transcripts and a
    /// few points more CPU. `--ort-arena on --ort-mem-pattern on --ort-prepack on` restores the
    /// ONNX Runtime defaults.
    fn default() -> Self {
        Self {
            arena: false,
            mem_pattern: false,
            prepack: false,
            opt_level: None,
        }
    }
}

impl OrtOpts {
    /// ONNX Runtime's own defaults, which sherpa-onnx uses when given no config.
    pub const STOCK: OrtOpts = OrtOpts {
        arena: true,
        mem_pattern: true,
        prepack: true,
        opt_level: None,
    };

    /// The provider string for sherpa-onnx: `cpu`, or `cpu:<config file>`. `weights_dir` is
    /// where external weight files live: sherpa-onnx hands ONNX Runtime the model as bytes, so
    /// ONNX Runtime must be told the folder. It then maps the weights from the file instead of
    /// copying them into private memory.
    fn provider(&self, weights_dir: Option<&Path>) -> Result<String, String> {
        if *self == Self::STOCK && weights_dir.is_none() {
            return Ok("cpu".into());
        }
        let mut cfg = String::from("# written by skyclimb-voice\n");
        if !self.arena {
            cfg.push_str("EnableCpuMemArena=0\n");
        }
        if !self.mem_pattern {
            cfg.push_str("EnableMemPattern=0\n");
        }
        if !self.prepack {
            cfg.push_str("SessionConfig.session.disable_prepacking=1\n");
        }
        if let Some(l) = self.opt_level {
            cfg.push_str(&format!("GraphOptimizationLevel={l}\n"));
        }
        if let Some(d) = weights_dir {
            cfg.push_str(&format!(
                "SessionConfig.session.model_external_initializers_file_folder_path={}\n",
                d.display()
            ));
        }
        let dir = crate::paths::data_dir().join("ort");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let tag: String = {
            use sha2::{Digest, Sha256};
            Sha256::digest(cfg.as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect()
        };
        let path = dir.join(format!("cpu-{tag}.cfg"));
        if std::fs::read_to_string(&path).ok().as_deref() != Some(cfg.as_str()) {
            std::fs::write(&path, &cfg).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(format!("cpu:{}", path.display()))
    }
}

#[derive(Clone, Debug)]
pub struct SttOpts {
    pub threads: i32,
    /// Silence appended at a cut; must cover the model's chunk plus right context (Kroko: 1.41 s).
    pub pad_ms: u32,
    /// Modified beam search with this many active paths; None = greedy search.
    pub beam: Option<i32>,
    /// Boost per hotword token (beam search only).
    pub hotwords_score: f32,
    /// Phrases always boosted (beam search only), on top of terms from the screen.
    pub hotwords: Vec<String>,
    pub ort: OrtOpts,
    pub second: Option<SecondPassOpts>,
    /// The model directory holds a non-streaming model: decode each open segment whole.
    pub offline_only: bool,
}

impl Default for SttOpts {
    fn default() -> Self {
        Self {
            threads: 1,
            pad_ms: 1500,
            beam: None,
            hotwords_score: 1.5,
            hotwords: Vec::new(),
            ort: OrtOpts::default(),
            second: None,
            offline_only: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SecondPassOpts {
    pub dir: PathBuf,
    /// Segments longer than this keep the streaming text.
    pub max_secs: f32,
    /// Load the model at the first segment rather than at start.
    pub lazy: bool,
}

pub struct Stt {
    engine: Engine,
    text: String,
    /// Real audio of the open segment, kept for preview decodes and the second pass.
    seg_audio: Vec<f32>,
    pad_ms: u32,
    vocab: Vocab,
    beam: bool,
    /// Encoded hotwords for new streams ('/'-separated), and whether the open stream lacks them.
    hotwords: Arc<str>,
    base_hotwords: Vec<String>,
    hotwords_dirty: bool,
    second: Option<SecondPass>,
    /// Samples accepted since the recogniser was made; `seg_audio` ends at this index.
    total: u64,
    /// Non-streaming models: words of the open segment that are settled, and the offset in
    /// `seg_audio` where the still-open part (what later decodes cover) begins.
    frozen: Vec<Word>,
    offset: usize,
    /// Absolute sample from which open words count (between the last frozen word and the first
    /// open one); 0 when nothing is frozen.
    keep_from: u64,
    /// Words of the latest hypothesis of the open segment (or of the segment just finished).
    words: Vec<Word>,
}

enum Engine {
    Online {
        rec: Arc<OnlineRecognizer>,
        stream: OnlineStream,
    },
    /// A non-streaming model: previews re-decode the open segment, the pause decodes it once more.
    Offline {
        rec: Arc<OfflineRecognizer>,
    },
}

/// A recognised word and, when the model reports token times, the absolute sample index (in
/// samples fed since the recogniser started) at which it began.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    pub at: Option<u64>,
}

/// Non-streaming models: once the open clause holds more than this much audio past the frozen
/// part, words that ended well before its end are frozen and later decodes cover only the rest.
/// Partials keep coming on long clauses and each decode stays short.
const FREEZE_AFTER_SECS: f32 = 3.5;
/// Words starting within this much of the end of the decoded audio stay open.
const KEEP_OPEN_SECS: f32 = 1.2;
/// Leading silence `offline_decode` adds before the audio.
const LEAD_PAD_MS: u32 = 100;
/// Audio before the open part that window decodes also get, for acoustic context; words that
/// start in it are dropped.
const CONTEXT_SECS: f32 = 1.0;
/// At the pause the whole clause is decoded again when it is at most this long (full context is
/// more accurate than the windows); longer clauses keep the frozen words.
const FULL_FINAL_SECS: f32 = 15.0;

/// A snapshot of the open segment that can be decoded on another thread.
pub struct PreviewJob {
    rec: PreviewRec,
    audio: Vec<f32>,
    pad_ms: u32,
    hotwords: Arc<str>,
    /// Absolute sample index of `audio[0]`.
    base: u64,
    /// Words starting before this absolute sample are context, not output.
    keep_from: u64,
}

/// What a preview decode produced.
#[derive(Clone, Debug, Default)]
pub struct PreviewOut {
    /// Streaming models: the whole open segment's text.
    pub text: String,
    /// Non-streaming models: the words of the decoded window (absolute times).
    pub words: Vec<Word>,
    /// Absolute sample range the decode covered.
    pub base: u64,
    pub end: u64,
}

enum PreviewRec {
    Online(Arc<OnlineRecognizer>),
    Offline(Arc<OfflineRecognizer>),
}

fn new_stream(rec: &OnlineRecognizer, hotwords: &str) -> OnlineStream {
    if hotwords.is_empty() {
        rec.create_stream()
    } else {
        rec.create_stream_with_hotwords(hotwords)
    }
}

/// Keeps letters, digits, apostrophes and percent signs; the rest becomes spaces.
fn clean_words(s: &str) -> String {
    normalise(&strip_markup(s).replace(|c: char| !c.is_alphanumeric() && c != '\'' && c != ' ' && c != '%', " "))
}

/// Decodes a whole clip with a non-streaming model.
fn offline_decode(rec: &OfflineRecognizer, audio: &[f32], hotwords: &str) -> String {
    offline_words(rec, audio, hotwords, 0)
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Decodes a clip whose first sample is absolute sample `base`; words carry absolute start
/// samples when the model reports token times (transducers do).
fn offline_words(rec: &OfflineRecognizer, audio: &[f32], hotwords: &str, base: u64) -> Vec<Word> {
    let s = if hotwords.is_empty() {
        rec.create_stream()
    } else {
        rec.create_stream_with_hotwords(hotwords)
    };
    // A little silence on both sides helps the models end cleanly.
    let mut a = silence(LEAD_PAD_MS);
    a.extend_from_slice(audio);
    a.extend(silence(300));
    s.accept_waveform(SAMPLE_RATE as i32, &a);
    rec.decode(&s);
    let Some(r) = s.get_result() else { return Vec::new() };
    words_from_tokens(&r.text, &r.tokens, r.timestamps.as_deref(), base)
}

/// Splits a result into words with start times. Token pieces that begin a word start with the
/// SentencePiece marker (or a space once sherpa-onnx has decoded it). Falls back to the text
/// without times when the tokens do not spell it.
fn words_from_tokens(text: &str, tokens: &[String], times: Option<&[f32]>, base: u64) -> Vec<Word> {
    let plain = || {
        clean_words(text)
            .split_whitespace()
            .map(|w| Word {
                text: w.to_string(),
                at: None,
            })
            .collect::<Vec<_>>()
    };
    let Some(times) = times.filter(|t| t.len() == tokens.len() && !tokens.is_empty()) else {
        return plain();
    };
    let mut raw: Vec<(String, f32)> = Vec::new();
    for (tok, &t) in tokens.iter().zip(times) {
        let starts = tok.starts_with(WORD_START) || tok.starts_with(' ');
        let piece = tok.trim_start_matches(WORD_START).trim_start_matches(' ');
        match raw.last_mut() {
            Some(last) if !starts => last.0.push_str(piece),
            _ => raw.push((piece.to_string(), t)),
        }
    }
    let lead = LEAD_PAD_MS as f32 / 1000.0;
    let mut out = Vec::new();
    for (w, t) in raw {
        let at = base + ((t - lead).max(0.0) * SAMPLE_RATE as f32) as u64;
        for part in clean_words(&w).split_whitespace() {
            out.push(Word {
                text: part.to_string(),
                at: Some(at),
            });
        }
    }
    // The timed words must say what the text says; otherwise trust the text.
    let joined = out.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    if joined != clean_words(text) { plain() } else { out }
}

fn join_words(w: &[Word]) -> String {
    w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// Drops `<...>` markers some models emit (`<cap>`, `<upp>`, `<.>`), keeping the words.
fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        match rest[i..].find('>') {
            Some(j) if j <= 8 => {
                out.push_str(&rest[..i]);
                out.push(' ');
                rest = &rest[i + j + 1..];
            }
            _ => {
                out.push_str(&rest[..=i]);
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

impl PreviewJob {
    pub fn run(&self) -> PreviewOut {
        let mut out = PreviewOut {
            base: self.base,
            end: self.base + self.audio.len() as u64,
            ..Default::default()
        };
        match &self.rec {
            PreviewRec::Online(rec) => {
                let s = new_stream(rec, &self.hotwords);
                s.accept_waveform(SAMPLE_RATE as i32, &self.audio);
                s.accept_waveform(SAMPLE_RATE as i32, &silence(self.pad_ms));
                s.input_finished();
                while rec.is_ready(&s) {
                    rec.decode(&s);
                }
                out.text = rec.get_result(&s).map(|r| normalise(&r.text)).unwrap_or_default();
            }
            PreviewRec::Offline(rec) => {
                out.words = offline_words(rec, &self.audio, &self.hotwords, self.base);
                out.words.retain(|w| w.at.is_none_or(|a| a >= self.keep_from));
                out.text = join_words(&out.words);
            }
        }
        out
    }

    pub fn audio_secs(&self) -> f32 {
        self.audio.len() as f32 / SAMPLE_RATE as f32
    }
}

fn silence(ms: u32) -> Vec<f32> {
    vec![0.0f32; (SAMPLE_RATE * ms / 1000) as usize]
}

impl Stt {
    pub fn new(files: &ModelFiles, o: &SttOpts) -> Result<Self, String> {
        let engine = if o.offline_only {
            let dir = files.tokens.parent().unwrap_or(Path::new("."));
            let mut c = offline_config(dir, o.threads, o.ort)?;
            if o.beam.is_some() {
                c.decoding_method = Some("modified_beam_search".into());
                c.max_active_paths = o.beam.unwrap_or(4);
                c.hotwords_score = o.hotwords_score;
            }
            Engine::Offline {
                rec: Arc::new(OfflineRecognizer::create(&c).ok_or("sherpa-onnx rejected the offline model")?),
            }
        } else {
            let rec = online_recognizer(files, o)?;
            Engine::Online {
                stream: rec.create_stream(),
                rec: Arc::new(rec),
            }
        };
        let vocab = Vocab::load(&files.tokens)?;
        let second = match &o.second {
            Some(sp) => Some(SecondPass::new(sp, o.threads, o.ort)?),
            None => None,
        };
        let mut stt = Self {
            engine,
            text: String::new(),
            seg_audio: Vec::new(),
            pad_ms: o.pad_ms,
            vocab,
            beam: o.beam.is_some() && (o.offline_only || matches!(files.kind, ModelKind::Transducer { .. })),
            hotwords: Arc::from(""),
            base_hotwords: o.hotwords.clone(),
            hotwords_dirty: false,
            second,
            total: 0,
            frozen: Vec::new(),
            offset: 0,
            keep_from: 0,
            words: Vec::new(),
        };
        if stt.beam && !stt.base_hotwords.is_empty() {
            stt.set_hotwords(&[])?;
            stt.new_segment_stream();
        }
        Ok(stt)
    }

    fn new_segment_stream(&mut self) {
        if let Engine::Online { rec, stream } = &mut self.engine {
            if self.hotwords_dirty {
                *stream = new_stream(rec, &self.hotwords);
            } else {
                rec.reset(stream);
            }
        }
        self.hotwords_dirty = false;
    }

    /// Phrases to boost from now on (the fixed list plus `terms`). They apply from the next
    /// segment. Returns how many phrases could be encoded with the model's tokens.
    pub fn set_hotwords(&mut self, terms: &[String]) -> Result<usize, String> {
        if !self.beam {
            return Err("hotwords need beam search (--beam N)".into());
        }
        let mut lines: Vec<String> = Vec::new();
        let mut used = 0;
        for t in self.base_hotwords.iter().chain(terms) {
            let enc = self.vocab.encode_phrase(t);
            if !enc.is_empty() {
                used += 1;
            }
            for e in enc {
                if !lines.contains(&e) {
                    lines.push(e);
                }
            }
        }
        let joined = lines.join("/");
        if *self.hotwords != *joined {
            self.hotwords = Arc::from(joined.as_str());
            self.hotwords_dirty = true;
        }
        Ok(used)
    }

    /// Feeds 16 kHz mono samples and decodes what is ready. Returns the hypothesis if it changed.
    pub fn accept(&mut self, samples: &[f32]) -> Option<String> {
        self.seg_audio.extend_from_slice(samples);
        self.total += samples.len() as u64;
        if let Engine::Online { stream, .. } = &self.engine {
            stream.accept_waveform(SAMPLE_RATE as i32, samples);
        }
        self.decode_ready()
    }

    fn decode_ready(&mut self) -> Option<String> {
        let Engine::Online { rec, stream } = &self.engine else {
            return None;
        };
        let mut decoded = false;
        while rec.is_ready(stream) {
            rec.decode(stream);
            decoded = true;
        }
        if !decoded {
            return None;
        }
        let text = rec.get_result(stream).map(|r| normalise(&r.text)).unwrap_or_default();
        if text != self.text {
            self.text = text.clone();
            Some(text)
        } else {
            None
        }
    }

    /// True when the model's own endpoint rule fired (long silence or very long segment).
    pub fn is_endpoint(&self) -> bool {
        match &self.engine {
            Engine::Online { rec, stream } => rec.is_endpoint(stream),
            Engine::Offline { .. } => false,
        }
    }

    /// Before any speech in the segment: keeps only the last `keep_ms` of audio, so a
    /// non-streaming model does not re-decode a long silence. Streaming models keep their own
    /// state and are left alone.
    pub fn trim_idle(&mut self, keep_ms: u32) {
        if matches!(self.engine, Engine::Offline { .. }) && self.frozen.is_empty() && self.keep_from == 0 {
            let keep = (SAMPLE_RATE * keep_ms / 1000) as usize;
            if self.seg_audio.len() > keep * 2 {
                self.seg_audio.drain(..self.seg_audio.len() - keep);
                self.offset = 0;
            }
        }
    }

    /// Absolute sample index of `seg_audio[0]`.
    fn seg_origin(&self) -> u64 {
        self.total - self.seg_audio.len() as u64
    }

    pub fn is_offline(&self) -> bool {
        matches!(self.engine, Engine::Offline { .. })
    }

    /// Words of the latest hypothesis of the open (or just finished) segment.
    pub fn words(&self) -> &[Word] {
        &self.words
    }

    /// Takes a preview result. Returns the whole open segment's text, or None when the result is
    /// for audio the segment no longer starts with (a freeze or a cut happened meanwhile).
    pub fn apply_preview(&mut self, out: &PreviewOut) -> Option<String> {
        if !self.is_offline() {
            return Some(out.text.clone());
        }
        let origin = self.seg_origin();
        if out.base != origin + self.offset as u64 {
            return None;
        }
        let open_from = self.keep_from.max(out.base);
        let mut full = self.frozen.clone();
        full.extend(out.words.iter().cloned());
        self.words = full;
        // Long clause: settle the words that ended well before the end of the decoded audio.
        if out.end.saturating_sub(open_from) as f32 / SAMPLE_RATE as f32 > FREEZE_AFTER_SECS {
            let limit = out.end.saturating_sub((KEEP_OPEN_SECS * SAMPLE_RATE as f32) as u64);
            let w = &out.words;
            // Freeze words[..k] when words[k] (the first open word) starts before the limit and
            // every frozen word has a time.
            let k = (1..w.len())
                .rev()
                .find(|&k| w[k].at.is_some_and(|a| a < limit) && w[..k].iter().all(|x| x.at.is_some()));
            if let Some(k) = k {
                let first_open = w[k].at.unwrap_or(0);
                let last_frozen = w[k - 1].at.unwrap_or(first_open);
                let keep_from = last_frozen + (first_open - last_frozen) / 2;
                let ctx = (CONTEXT_SECS * SAMPLE_RATE as f32) as u64;
                let start = keep_from.saturating_sub(ctx).max(origin);
                if keep_from > open_from && start >= out.base {
                    self.frozen.extend(w[..k].iter().cloned());
                    self.keep_from = keep_from;
                    self.offset = (start - origin) as usize;
                }
            }
        }
        Some(join_words(&self.words))
    }

    /// Ends the open segment now: pads it with silence so the encoder sees its full right
    /// context, decodes, returns the final text and starts a fresh segment. With a second pass,
    /// also returns that model's text for the segment (when it ran).
    pub fn finish_segment(&mut self, want_second: bool, had_speech: bool) -> (String, Option<String>) {
        let origin = self.seg_origin();
        let text = match &self.engine {
            Engine::Online { stream, .. } => {
                stream.accept_waveform(SAMPLE_RATE as i32, &silence(self.pad_ms));
                self.decode_ready();
                self.words.clear();
                std::mem::take(&mut self.text)
            }
            // Whole-clip models invent words ("thank you") in pure silence. Only the part after
            // the frozen words is decoded again.
            Engine::Offline { rec } if had_speech => {
                self.text.clear();
                let secs = self.seg_audio.len() as f32 / SAMPLE_RATE as f32;
                self.words = if self.frozen.is_empty() || secs <= FULL_FINAL_SECS {
                    offline_words(rec, &self.seg_audio, &self.hotwords, origin)
                } else {
                    let from = self.offset.min(self.seg_audio.len());
                    let mut tail = offline_words(rec, &self.seg_audio[from..], &self.hotwords, origin + from as u64);
                    tail.retain(|w| w.at.is_none_or(|a| a >= self.keep_from));
                    let mut full = std::mem::take(&mut self.frozen);
                    full.extend(tail);
                    full
                };
                join_words(&self.words)
            }
            Engine::Offline { .. } => {
                self.words.clear();
                String::new()
            }
        };
        let second = match &mut self.second {
            Some(sp) if want_second && !text.is_empty() => sp.decode(&self.seg_audio, &self.hotwords),
            _ => None,
        };
        self.new_segment_stream();
        self.seg_audio.clear();
        self.frozen.clear();
        self.offset = 0;
        self.keep_from = 0;
        (text, second)
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn preview_job(&self) -> Option<PreviewJob> {
        let from = if self.is_offline() {
            self.offset.min(self.seg_audio.len())
        } else {
            0
        };
        if self.seg_audio.len() <= from {
            return None;
        }
        Some(PreviewJob {
            rec: match &self.engine {
                Engine::Online { rec, .. } => PreviewRec::Online(Arc::clone(rec)),
                Engine::Offline { rec } => PreviewRec::Offline(Arc::clone(rec)),
            },
            audio: self.seg_audio[from..].to_vec(),
            pad_ms: self.pad_ms,
            hotwords: Arc::clone(&self.hotwords),
            base: self.seg_origin() + from as u64,
            keep_from: self.keep_from,
        })
    }

    /// Audio a preview decode would cover: the whole open segment for streaming models, the part
    /// after the frozen words for non-streaming ones.
    pub fn segment_audio_secs(&self) -> f32 {
        if self.is_offline() && self.keep_from > 0 {
            return self.total.saturating_sub(self.keep_from) as f32 / SAMPLE_RATE as f32;
        }
        self.seg_audio.len() as f32 / SAMPLE_RATE as f32
    }
}

fn online_recognizer(files: &ModelFiles, o: &SttOpts) -> Result<OnlineRecognizer, String> {
    let s = |p: &Path| Some(p.to_string_lossy().into_owned());
    let mut model_config = OnlineModelConfig {
        tokens: s(&files.tokens),
        num_threads: o.threads,
        provider: Some(o.ort.provider(weights_dir(&files.tokens).as_deref())?),
        ..Default::default()
    };
    match &files.kind {
        ModelKind::Transducer { encoder, decoder, joiner } => {
            model_config.transducer = OnlineTransducerModelConfig {
                encoder: s(encoder),
                decoder: s(decoder),
                joiner: s(joiner),
            }
        }
        ModelKind::Ctc { model } => model_config.nemo_ctc = OnlineNemoCtcModelConfig { model: s(model) },
    }
    let beam = o.beam.is_some() && matches!(files.kind, ModelKind::Transducer { .. });
    let config = OnlineRecognizerConfig {
        model_config,
        decoding_method: Some(if beam { "modified_beam_search" } else { "greedy_search" }.into()),
        max_active_paths: o.beam.unwrap_or(4),
        hotwords_score: o.hotwords_score,
        // The model's own endpointing is only a backstop; clauses are cut on pauses.
        enable_endpoint: true,
        rule1_min_trailing_silence: 2.4,
        rule2_min_trailing_silence: 1.2,
        rule3_min_utterance_length: 20.0,
        ..Default::default()
    };
    OnlineRecognizer::create(&config).ok_or_else(|| "sherpa-onnx rejected the model configuration".into())
}

/// Lower-cases and collapses whitespace. The English models emit upper-case BPE text.
pub fn normalise(s: &str) -> String {
    s.split_whitespace().map(|w| w.to_lowercase()).collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------------------------
// Second pass: a non-streaming model re-decodes the finished segment.

pub struct SecondPass {
    config: OfflineRecognizerConfig,
    rec: Option<OfflineRecognizer>,
    max_secs: f32,
    hotwords_ok: bool,
}

impl SecondPass {
    fn new(o: &SecondPassOpts, threads: i32, ort: OrtOpts) -> Result<Self, String> {
        let config = offline_config(&o.dir, threads, ort)?;
        let rec = if o.lazy {
            None
        } else {
            Some(OfflineRecognizer::create(&config).ok_or("sherpa-onnx rejected the second-pass model")?)
        };
        Ok(Self {
            config,
            rec,
            max_secs: o.max_secs,
            hotwords_ok: false,
        })
    }

    fn decode(&mut self, audio: &[f32], hotwords: &str) -> Option<String> {
        let secs = audio.len() as f32 / SAMPLE_RATE as f32;
        if secs > self.max_secs || secs < 0.2 {
            return None;
        }
        if self.rec.is_none() {
            self.rec = OfflineRecognizer::create(&self.config);
        }
        // The streaming model's pieces only fit the second model when both share tokens.
        let hw = if self.hotwords_ok { hotwords } else { "" };
        Some(offline_decode(self.rec.as_ref()?, audio, hw))
    }
}

/// Builds an offline recogniser config from a model directory (Moonshine, Whisper, NeMo
/// transducer / TDT, NeMo CTC).
fn offline_config(dir: &Path, threads: i32, ort: OrtOpts) -> Result<OfflineRecognizerConfig, String> {
    let s = |p: PathBuf| Some(p.to_string_lossy().into_owned());
    let tokens = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("tokens.txt")))
        .ok_or_else(|| format!("no tokens.txt in {}", dir.display()))?;
    let mut c = OfflineRecognizerConfig::default();
    c.model_config.tokens = s(tokens);
    c.model_config.num_threads = threads;
    c.model_config.provider = Some(ort.provider(weights_dir(&dir.join("tokens.txt")).as_deref())?);
    c.decoding_method = Some("greedy_search".into());
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
    let find = |frag: &str| -> Option<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                n.contains(frag) && (n.ends_with(".onnx") || n.ends_with(".ort"))
            })
            .collect();
        v.sort_by_key(|p| (!p.to_string_lossy().contains("int8"), p.clone()));
        v.into_iter().next()
    };
    if name.contains("moonshine") {
        let m = &mut c.model_config.moonshine;
        m.preprocessor = find("preprocess").and_then(s);
        m.encoder = find("encode").and_then(s);
        m.uncached_decoder = find("uncached").and_then(s);
        m.cached_decoder = find("cached_decode")
            .filter(|p| !p.to_string_lossy().contains("uncached"))
            .and_then(s);
        m.merged_decoder = find("merged").and_then(s);
    } else if name.contains("whisper") {
        let w = &mut c.model_config.whisper;
        w.encoder = find("encoder").and_then(s);
        w.decoder = find("decoder").and_then(s);
        w.language = Some("en".into());
        w.task = Some("transcribe".into());
        w.tail_paddings = -1;
    } else if let (Some(e), Some(d), Some(j)) = (find("encoder"), find("decoder"), find("joiner")) {
        c.model_config.transducer.encoder = s(e);
        c.model_config.transducer.decoder = s(d);
        c.model_config.transducer.joiner = s(j);
        if name.contains("nemo") || name.contains("parakeet") {
            c.model_config.model_type = Some("nemo_transducer".into());
        }
    } else if let Some(m) = find("model") {
        c.model_config.nemo_ctc.model = s(m);
    } else {
        return Err(format!("cannot tell which model is in {}", dir.display()));
    }
    Ok(c)
}

// ---------------------------------------------------------------------------------------------
// Hotwords: the Kroko package has no bpe.model / bpe.vocab, but sherpa-onnx accepts phrases
// already split into pieces from tokens.txt (first piece starting with U+2581). This splits
// words into tokens.txt pieces itself.

const WORD_START: char = '\u{2581}';

pub struct Vocab {
    pieces: HashSet<String>,
    upper: bool,
}

impl Vocab {
    pub fn load(tokens: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(tokens).map_err(|e| format!("{}: {e}", tokens.display()))?;
        Ok(Self::from_tokens(&text))
    }

    pub fn from_tokens(text: &str) -> Self {
        let pieces: HashSet<String> = text
            .lines()
            .filter_map(|l| l.rsplit_once(' ').map(|(p, _)| p.to_string()))
            .filter(|p| !p.is_empty() && !p.starts_with('<'))
            .collect();
        let (up, low) = pieces.iter().flat_map(|p| p.chars()).fold((0, 0), |(u, l), c| {
            (u + usize::from(c.is_ascii_uppercase()), l + usize::from(c.is_ascii_lowercase()))
        });
        Self { pieces, upper: up > low }
    }

    /// Fewest pieces covering the word, the first one marked as word start.
    fn split_word(&self, w: &str) -> Option<Vec<String>> {
        #[derive(Clone, Copy)]
        enum Step {
            /// The lone word-start piece, covering nothing.
            Lone,
            /// A word-start piece covering chars[..j].
            Head,
            /// A plain piece covering chars[i..j].
            From(usize),
        }
        let chars: Vec<char> = w.chars().collect();
        let n = chars.len();
        if n == 0 {
            return None;
        }
        // best[j]: fewest pieces covering chars[..j], and the last step.
        let mut best: Vec<Option<(usize, Step)>> = vec![None; n + 1];
        let lone = WORD_START.to_string();
        if self.pieces.contains(&lone) {
            best[0] = Some((1, Step::Lone));
        }
        for j in 1..=n {
            let p: String = std::iter::once(WORD_START).chain(chars[..j].iter().copied()).collect();
            if self.pieces.contains(&p) {
                best[j] = Some((1, Step::Head));
            }
        }
        for i in 0..n {
            let Some((cost, _)) = best[i] else { continue };
            for j in (i + 1)..=n {
                let p: String = chars[i..j].iter().collect();
                if self.pieces.contains(&p) && best[j].is_none_or(|(c, _)| cost + 1 < c) {
                    best[j] = Some((cost + 1, Step::From(i)));
                }
            }
        }
        let mut out: Vec<String> = Vec::new();
        let mut j = n;
        loop {
            match best[j]?.1 {
                Step::Lone => {
                    out.push(lone);
                    break;
                }
                Step::Head => {
                    out.push(std::iter::once(WORD_START).chain(chars[..j].iter().copied()).collect());
                    break;
                }
                Step::From(i) => {
                    out.push(chars[i..j].iter().collect());
                    j = i;
                }
            }
        }
        out.reverse();
        Some(out)
    }

    /// Encodes a phrase as hotword lines (one or two splits). Empty if any word cannot be
    /// spelled with the model's pieces; such a line would make sherpa-onnx exit.
    pub fn encode_phrase(&self, phrase: &str) -> Vec<String> {
        let words: Vec<String> = phrase
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|w| !w.is_empty())
            .map(|w| if self.upper { w.to_uppercase() } else { w.to_lowercase() })
            .collect();
        if words.is_empty() || words.len() > 6 {
            return Vec::new();
        }
        let mut pieces = Vec::new();
        for w in &words {
            match self.split_word(w) {
                Some(p) => pieces.extend(p),
                None => return Vec::new(),
            }
        }
        if pieces.iter().any(|p| p.contains(['/', ':']) || p.starts_with(':')) {
            return Vec::new();
        }
        vec![pieces.join(" ")]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vocab() -> Vocab {
        Vocab::from_tokens(
            "<blk> 0\n\u{2581}the 1\n\u{2581} 2\nno 3\nte 4\npad 5\n\u{2581}note 6\n\u{2581}open 7\ns 8\nt 9\ne 10\n\u{2581}s 11\n",
        )
    }

    #[test]
    fn splits_words_into_pieces() {
        let v = vocab();
        assert_eq!(v.encode_phrase("Open Notepad"), vec!["\u{2581}open \u{2581}note pad"]);
        assert_eq!(v.encode_phrase("notes"), vec!["\u{2581}note s"]);
        // No word-start piece for "pad": falls back to the lone marker.
        assert_eq!(v.encode_phrase("pad"), vec!["\u{2581} pad"]);
        assert!(v.encode_phrase("xyz").is_empty());
        assert!(v.encode_phrase("open xyz").is_empty());
    }

    #[test]
    fn markup_is_dropped() {
        assert_eq!(normalise(&strip_markup("turn<cap> on <upp>dark mode<.>")), "turn on dark mode");
        assert_eq!(strip_markup("a < b"), "a < b");
    }
}
