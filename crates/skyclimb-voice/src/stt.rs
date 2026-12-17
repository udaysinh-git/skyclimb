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
use std::time::{Duration, Instant};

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
    Transducer { encoder: PathBuf, decoder: PathBuf, joiner: PathBuf },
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

    pub fn onnx_bytes(&self) -> u64 {
        let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        match &self.kind {
            ModelKind::Transducer { encoder, decoder, joiner } => size(encoder) + size(decoder) + size(joiner),
            ModelKind::Ctc { model } => size(model),
        }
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
    fn default() -> Self {
        Self::STOCK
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

    /// The provider string for sherpa-onnx: `cpu`, or `cpu:<config file>`.
    fn provider(&self) -> Result<String, String> {
        if *self == Self::STOCK {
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
        let dir = crate::paths::data_dir().join("ort");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(format!(
            "cpu-a{}-m{}-p{}-o{}.cfg",
            u8::from(self.arena),
            u8::from(self.mem_pattern),
            u8::from(self.prepack),
            self.opt_level.map_or("d".to_string(), |l| l.to_string())
        ));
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
    rec: Arc<OnlineRecognizer>,
    stream: OnlineStream,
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
}

/// A snapshot of the open segment that can be decoded on another thread.
pub struct PreviewJob {
    rec: Arc<OnlineRecognizer>,
    audio: Vec<f32>,
    pad_ms: u32,
    hotwords: Arc<str>,
}

fn new_stream(rec: &OnlineRecognizer, hotwords: &str) -> OnlineStream {
    if hotwords.is_empty() {
        rec.create_stream()
    } else {
        rec.create_stream_with_hotwords(hotwords)
    }
}

impl PreviewJob {
    pub fn run(&self) -> String {
        let s = new_stream(&self.rec, &self.hotwords);
        s.accept_waveform(SAMPLE_RATE as i32, &self.audio);
        s.accept_waveform(SAMPLE_RATE as i32, &silence(self.pad_ms));
        s.input_finished();
        while self.rec.is_ready(&s) {
            self.rec.decode(&s);
        }
        self.rec.get_result(&s).map(|r| normalise(&r.text)).unwrap_or_default()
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
        let s = |p: &Path| Some(p.to_string_lossy().into_owned());
        let mut model_config = OnlineModelConfig {
            tokens: s(&files.tokens),
            num_threads: o.threads,
            provider: Some(o.ort.provider()?),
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
        let rec = OnlineRecognizer::create(&config).ok_or("sherpa-onnx rejected the model configuration")?;
        let vocab = Vocab::load(&files.tokens)?;
        let second = match &o.second {
            Some(sp) => Some(SecondPass::new(sp, o.threads, o.ort)?),
            None => None,
        };
        let mut stt = Self {
            stream: rec.create_stream(),
            rec: Arc::new(rec),
            text: String::new(),
            seg_audio: Vec::new(),
            pad_ms: o.pad_ms,
            vocab,
            beam,
            hotwords: Arc::from(""),
            base_hotwords: o.hotwords.clone(),
            hotwords_dirty: false,
            second,
        };
        if beam && !stt.base_hotwords.is_empty() {
            stt.set_hotwords(&[])?;
            stt.stream = new_stream(&stt.rec, &stt.hotwords);
            stt.hotwords_dirty = false;
        }
        Ok(stt)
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
        self.stream.accept_waveform(SAMPLE_RATE as i32, samples);
        self.seg_audio.extend_from_slice(samples);
        self.decode_ready()
    }

    fn decode_ready(&mut self) -> Option<String> {
        let mut decoded = false;
        while self.rec.is_ready(&self.stream) {
            self.rec.decode(&self.stream);
            decoded = true;
        }
        if !decoded {
            return None;
        }
        let text = self.rec.get_result(&self.stream).map(|r| normalise(&r.text)).unwrap_or_default();
        if text != self.text {
            self.text = text.clone();
            Some(text)
        } else {
            None
        }
    }

    /// True when the model's own endpoint rule fired (long silence or very long segment).
    pub fn is_endpoint(&self) -> bool {
        self.rec.is_endpoint(&self.stream)
    }

    /// Ends the open segment now: pads it with silence so the encoder sees its full right
    /// context, decodes, returns the final text and starts a fresh segment. With a second pass,
    /// also returns that model's text for the segment (when it ran).
    pub fn finish_segment(&mut self, want_second: bool) -> (String, Option<String>) {
        self.stream.accept_waveform(SAMPLE_RATE as i32, &silence(self.pad_ms));
        self.decode_ready();
        let text = std::mem::take(&mut self.text);
        let second = match &mut self.second {
            Some(sp) if want_second && !text.is_empty() => sp.decode(&self.seg_audio),
            _ => None,
        };
        if self.hotwords_dirty {
            self.stream = new_stream(&self.rec, &self.hotwords);
            self.hotwords_dirty = false;
        } else {
            self.rec.reset(&self.stream);
        }
        self.seg_audio.clear();
        (text, second)
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn preview_job(&self) -> Option<PreviewJob> {
        if self.seg_audio.is_empty() {
            return None;
        }
        Some(PreviewJob {
            rec: Arc::clone(&self.rec),
            audio: self.seg_audio.clone(),
            pad_ms: self.pad_ms,
            hotwords: Arc::clone(&self.hotwords),
        })
    }

    pub fn segment_audio_secs(&self) -> f32 {
        self.seg_audio.len() as f32 / SAMPLE_RATE as f32
    }

    /// Frees the second-pass model if it has been idle this long (it reloads on demand).
    pub fn idle(&mut self, after: Duration) {
        if let Some(sp) = &mut self.second {
            sp.unload_if_idle(after);
        }
    }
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
    last_used: Instant,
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
            last_used: Instant::now(),
        })
    }

    fn decode(&mut self, audio: &[f32]) -> Option<String> {
        let secs = audio.len() as f32 / SAMPLE_RATE as f32;
        if secs > self.max_secs || secs < 0.2 {
            return None;
        }
        if self.rec.is_none() {
            self.rec = OfflineRecognizer::create(&self.config);
        }
        let rec = self.rec.as_ref()?;
        self.last_used = Instant::now();
        let s = rec.create_stream();
        // A little silence on both sides helps the encoder-decoder models end cleanly.
        let mut a = silence(100);
        a.extend_from_slice(audio);
        a.extend(silence(300));
        s.accept_waveform(SAMPLE_RATE as i32, &a);
        rec.decode(&s);
        let text = s.get_result().map(|r| r.text).unwrap_or_default();
        Some(normalise(&text.replace(|c: char| !c.is_alphanumeric() && c != '\'' && c != ' ' && c != '%', " ")))
    }

    fn unload_if_idle(&mut self, after: Duration) {
        if self.rec.is_some() && self.last_used.elapsed() >= after {
            self.rec = None;
        }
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
    c.model_config.provider = Some(ort.provider()?);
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
        m.cached_decoder = find("cached_decode").filter(|p| !p.to_string_lossy().contains("uncached")).and_then(s);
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
        Vocab::from_tokens("<blk> 0\n\u{2581}the 1\n\u{2581} 2\nno 3\nte 4\npad 5\n\u{2581}note 6\n\u{2581}open 7\ns 8\nt 9\ne 10\n\u{2581}s 11\n")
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
}
