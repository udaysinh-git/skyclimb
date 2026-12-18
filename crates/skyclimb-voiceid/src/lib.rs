//! Local speaker verification for skyclimb: is this segment the enrolled owner's voice?
//!
//! A speaker-embedding model (sherpa-onnx `SpeakerEmbeddingExtractor`, see [`model::DEFAULT`])
//! turns a segment into a vector; the score is its cosine similarity to the mean of the
//! owner's enrolment vectors. The policy favours rejecting: a false accept lets other audio
//! approve an action, so a segment is accepted only well above the score where owner and
//! impostor overlap, and anything short or in between is [`Decision::Unsure`], which the
//! caller treats as "fall back to the spoken code".
//!
//! Not covered: replay. A recording of the owner's voice (a voicemail, a video of them) scores
//! like the owner and is accepted.
//!
//! ```no_run
//! use skyclimb_voiceid::{Ctx, Decision, Verifier};
//! let mut v = Verifier::open_default().unwrap();
//! let segment = vec![0f32; 16_000]; // 16 kHz mono, -1..1
//! match v.verify(&segment).decision {
//!     Decision::Accept => println!("owner"),
//!     Decision::Reject => println!("someone else"),
//!     Decision::Unsure => println!("ask for the code"),
//! }
//! ```

pub mod enroll;
pub mod model;
mod onnx_ext;
pub mod profile;
pub mod quality;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};

pub use enroll::{EnrolConfig, Enroller, Problem};
pub use profile::Profile;

pub const SAMPLE_RATE: u32 = 16_000;

/// Scales `v` to unit length (left alone when zero).
pub fn normalise(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        for x in v {
            *x /= n;
        }
    }
}

/// Cosine similarity of two unit vectors.
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[derive(Debug)]
pub enum Error {
    Model(String),
    Profile(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Model(s) => write!(f, "voice ID model: {s}"),
            Error::Profile(s) => write!(f, "voice ID profile: {s}"),
        }
    }
}

impl std::error::Error for Error {}

/// ONNX Runtime settings for the extractor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadOpts {
    /// No CPU memory arena, no memory patterns, no weight pre-packing (the settings
    /// skyclimb-voice and skyclimb-wake use).
    pub lean: bool,
    pub threads: i32,
}

impl Default for LoadOpts {
    fn default() -> Self {
        Self { lean: true, threads: 1 }
    }
}

/// A loaded speaker-embedding model. Dropping it frees the ONNX Runtime session.
pub struct Embedder {
    ex: SpeakerEmbeddingExtractor,
    dim: usize,
}

impl Embedder {
    /// Loads `model.onnx` from an installed model folder (see [`model::ModelSpec::dir`]).
    pub fn load(model_dir: &Path, opts: LoadOpts) -> Result<Self, Error> {
        Self::load_file(&model_dir.join(model::MODEL_FILE), opts)
    }

    /// Loads any sherpa-onnx speaker-embedding `.onnx` file. When a `<stem>.weights` file sits
    /// next to it, the weights are mapped from there.
    pub fn load_file(path: &Path, opts: LoadOpts) -> Result<Self, Error> {
        if !path.is_file() {
            return Err(Error::Model(format!("{} not found", path.display())));
        }
        let provider = provider(path, opts.lean).map_err(Error::Model)?;
        let c = SpeakerEmbeddingExtractorConfig {
            model: Some(path.to_string_lossy().into_owned()),
            num_threads: opts.threads.max(1),
            debug: std::env::var_os("SKYCLIMB_VOICEID_DEBUG").is_some(),
            provider: Some(provider),
        };
        let ex =
            SpeakerEmbeddingExtractor::create(&c).ok_or_else(|| Error::Model(format!("sherpa-onnx could not load {}", path.display())))?;
        let dim = usize::try_from(ex.dim()).unwrap_or(0);
        if dim == 0 {
            return Err(Error::Model("model reports no embedding size".into()));
        }
        Ok(Self { ex, dim })
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// The unit-length embedding of 16 kHz mono samples, or None when the model wants more
    /// audio than given.
    pub fn embed(&self, samples: &[f32]) -> Option<Vec<f32>> {
        let stream = self.ex.create_stream()?;
        stream.accept_waveform(SAMPLE_RATE as i32, samples);
        stream.input_finished();
        if !self.ex.is_ready(&stream) {
            return None;
        }
        let mut v = self.ex.compute(&stream)?;
        if v.len() != self.dim || v.iter().any(|x| !x.is_finite()) {
            return None;
        }
        normalise(&mut v);
        Some(v)
    }

    /// [`Embedder::embed`] of the speech part of a clip (leading and trailing quiet removed).
    pub fn embed_speech(&self, samples: &[f32]) -> Option<Vec<f32>> {
        let a = quality::analyse(samples);
        self.embed(&samples[quality::trim(samples, &a)])
    }
}

/// `cpu`, or `cpu:<config file>` (sherpa-onnx reads ONNX Runtime session options from it). The
/// file sits next to the model.
fn provider(model: &Path, lean: bool) -> Result<String, String> {
    let weights = model.with_extension("weights");
    let ext = weights.is_file();
    if !lean && !ext {
        return Ok("cpu".into());
    }
    let mut cfg = String::from("# written by skyclimb-voiceid\n");
    if lean {
        cfg.push_str("EnableCpuMemArena=0\nEnableMemPattern=0\nSessionConfig.session.disable_prepacking=1\n");
    }
    let dir = model.parent().unwrap_or(Path::new("."));
    if ext {
        cfg.push_str(&format!(
            "SessionConfig.session.model_external_initializers_file_folder_path={}\n",
            dir.display()
        ));
    }
    let stem = model.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
    let path = dir.join(format!("{stem}.{}.cfg", if lean { "lean" } else { "stock" }));
    if std::fs::read_to_string(&path).ok().as_deref() != Some(cfg.as_str()) {
        std::fs::write(&path, &cfg).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(format!("cpu:{}", path.display()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The owner, with margin.
    Accept,
    /// Clearly someone else.
    Reject,
    /// Too short, too close to call, or the model could not run. Fall back to the code.
    Unsure,
}

/// Why a decision came out the way it did.
#[derive(Clone, Debug, PartialEq)]
pub enum Basis {
    /// The segment alone was scored.
    Segment,
    /// The segment was scored together with the owner's contiguous speech just before it.
    WithContext { context_ms: u32 },
    /// Less speech than [`Policy::min_speech_ms`].
    TooShort,
    /// The model or profile failed to load; the message says why.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub decision: Decision,
    /// Cosine similarity to the owner, -1..1. None when nothing was scored.
    pub score: Option<f32>,
    /// Speech measured in the segment (energy based), ms.
    pub speech_ms: u32,
    /// The accept threshold that applied.
    pub accept_at: f32,
    pub basis: Basis,
}

/// What else is going on when a segment is verified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ctx {
    /// Other audio is playing (media, a call, a video): use the stricter threshold.
    pub other_audio: bool,
}

/// Decision thresholds. The defaults come from the measurements in INTEGRATION.md.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    /// Accept at or above this score.
    pub accept: f32,
    /// Accept threshold while other audio plays.
    pub accept_other_audio: f32,
    /// Reject below this score; between the two is Unsure.
    pub reject: f32,
    /// Segments with less speech than this are Unsure without scoring.
    pub min_speech_ms: u32,
    /// Below this much speech a segment gets no decision of its own: it is Unsure (a short score
    /// is too noisy to accept or to tell the owner "not you"), and its score only counts with
    /// context.
    pub min_alone_ms: u32,
    /// Context: the earlier speech must end at most this long before the segment starts, and
    /// each earlier piece at most this long before the next.
    pub context_gap_ms: u32,
    /// Context: at most this much earlier speech is used.
    pub context_max_ms: u32,
    /// Context: the segment's own score must reach this, so a clearly different voice cannot
    /// ride on the owner's command.
    pub context_floor: f32,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            accept: 0.60,
            accept_other_audio: 0.65,
            reject: 0.25,
            min_speech_ms: 400,
            min_alone_ms: 700,
            context_gap_ms: 500,
            context_max_ms: 4_000,
            context_floor: 0.55,
        }
    }
}

impl Policy {
    pub fn accept_at(&self, ctx: Ctx) -> f32 {
        if ctx.other_audio { self.accept_other_audio } else { self.accept }
    }

    /// The decision for a score of a segment with `speech_ms` of speech.
    pub fn decide(&self, score: f32, speech_ms: u32, ctx: Ctx) -> Decision {
        if speech_ms < self.min_alone_ms {
            Decision::Unsure
        } else if score >= self.accept_at(ctx) {
            Decision::Accept
        } else if score < self.reject {
            Decision::Reject
        } else {
            Decision::Unsure
        }
    }
}

/// Speech the user produced earlier in this turn, kept for context.
struct Heard {
    start_ms: u64,
    end_ms: u64,
    samples: Vec<f32>,
}

/// The contiguous speech just before `start_ms`: pieces joined back from the newest while each
/// gap is at most [`Policy::context_gap_ms`], up to [`Policy::context_max_ms`].
fn context_before(heard: &VecDeque<Heard>, policy: &Policy, start_ms: u64) -> Vec<f32> {
    let max = policy.context_max_ms as usize * SAMPLE_RATE as usize / 1000;
    let mut pieces: Vec<&[f32]> = Vec::new();
    let mut have = 0usize;
    let mut next_start = start_ms;
    for h in heard.iter().rev() {
        if h.end_ms > next_start {
            // Overlaps the segment itself (the caller passed it to `hear` already): skip.
            continue;
        }
        if next_start - h.end_ms > u64::from(policy.context_gap_ms) {
            break;
        }
        let take = (max - have).min(h.samples.len());
        pieces.push(&h.samples[h.samples.len() - take..]);
        have += take;
        next_start = h.start_ms;
        if have >= max {
            break;
        }
    }
    pieces.iter().rev().flat_map(|p| p.iter().copied()).collect()
}

/// After this long unused, [`Verifier::unload_if_idle`] frees the model.
pub const DEFAULT_IDLE: Duration = Duration::from_secs(60);

/// Verifies segments against one owner profile. The model loads on the first segment and is
/// freed by [`Verifier::unload`] or [`Verifier::unload_if_idle`].
pub struct Verifier {
    model_dir: PathBuf,
    centroid: Vec<f32>,
    pub policy: Policy,
    pub opts: LoadOpts,
    pub idle: Duration,
    embedder: Option<Embedder>,
    last_used: Option<Instant>,
    heard: VecDeque<Heard>,
}

impl Verifier {
    /// The default model folder and the profile at [`profile::default_path`].
    pub fn open_default() -> Result<Self, Error> {
        let p = Profile::load(&profile::default_path()).map_err(Error::Profile)?;
        Self::new(&model::DEFAULT.dir(), p, model::DEFAULT)
    }

    /// Checks the profile belongs to `spec` and the model is installed in `model_dir`. Does not
    /// load the model.
    pub fn new(model_dir: &Path, profile: Profile, spec: &model::ModelSpec) -> Result<Self, Error> {
        profile.check(spec).map_err(Error::Profile)?;
        if !spec.is_installed(model_dir) {
            return Err(Error::Model(format!("{} is not installed in {}", spec.id, model_dir.display())));
        }
        Ok(Self {
            model_dir: model_dir.to_path_buf(),
            centroid: profile.centroid(),
            policy: Policy::default(),
            opts: LoadOpts::default(),
            idle: DEFAULT_IDLE,
            embedder: None,
            last_used: None,
            heard: VecDeque::new(),
        })
    }

    pub fn is_loaded(&self) -> bool {
        self.embedder.is_some()
    }

    /// Loads the model now (for example when an approval prompt opens) so the first decision
    /// does not pay for it.
    pub fn preload(&mut self) -> Result<(), Error> {
        if self.embedder.is_none() {
            self.embedder = Some(Embedder::load(&self.model_dir, self.opts)?);
        }
        self.last_used = Some(Instant::now());
        Ok(())
    }

    /// Frees the model. The next verify loads it again.
    pub fn unload(&mut self) {
        self.embedder = None;
    }

    /// Frees the model if it has not been used for [`Verifier::idle`]. Returns true if it did.
    pub fn unload_if_idle(&mut self) -> bool {
        let idle = self.last_used.is_some_and(|t| t.elapsed() >= self.idle);
        if idle && self.embedder.is_some() {
            self.embedder = None;
            return true;
        }
        false
    }

    /// Forgets the speech heard in this turn. Call when a turn ends.
    pub fn reset(&mut self) {
        self.heard.clear();
    }

    /// The raw score of a clip against the owner (speech part only), loading the model if needed.
    pub fn score(&mut self, samples: &[f32]) -> Result<Option<f32>, Error> {
        self.preload()?;
        let e = self.embedder.as_ref().expect("loaded above");
        Ok(e.embed_speech(samples).map(|v| dot(&v, &self.centroid)))
    }

    /// Verifies a segment on its own, with no other audio playing.
    pub fn verify(&mut self, samples: &[f32]) -> Verdict {
        self.verify_with(samples, Ctx::default())
    }

    /// Verifies a segment on its own.
    pub fn verify_with(&mut self, samples: &[f32], ctx: Ctx) -> Verdict {
        let a = quality::analyse(samples);
        let accept_at = self.policy.accept_at(ctx);
        let verdict = |decision, score, basis| Verdict {
            decision,
            score,
            speech_ms: a.speech_ms,
            accept_at,
            basis,
        };
        if a.speech_ms < self.policy.min_speech_ms {
            return verdict(Decision::Unsure, None, Basis::TooShort);
        }
        match self.score(samples) {
            Ok(Some(s)) => verdict(self.policy.decide(s, a.speech_ms, ctx), Some(s), Basis::Segment),
            Ok(None) => verdict(Decision::Unsure, None, Basis::TooShort),
            Err(e) => verdict(Decision::Unsure, None, Basis::Failed(e.to_string())),
        }
    }

    /// Records user speech heard in this turn (a recogniser segment), on the caller's audio clock
    /// in ms. Only the last [`Policy::context_max_ms`] plus a margin is kept.
    pub fn hear(&mut self, start_ms: u64, samples: &[f32]) {
        let end_ms = start_ms + samples.len() as u64 * 1000 / u64::from(SAMPLE_RATE);
        self.heard.push_back(Heard {
            start_ms,
            end_ms,
            samples: samples.to_vec(),
        });
        let keep_from = end_ms.saturating_sub(u64::from(self.policy.context_max_ms) * 2);
        while self.heard.front().is_some_and(|h| h.end_ms < keep_from) {
            self.heard.pop_front();
        }
    }

    fn context_before(&self, start_ms: u64) -> Vec<f32> {
        context_before(&self.heard, &self.policy, start_ms)
    }

    /// Verifies a segment that starts at `start_ms`, leaning on the owner's contiguous speech
    /// just before it (see [`Verifier::hear`]) when the segment alone is Unsure. Context can turn
    /// Unsure into Accept only when: the earlier speech alone is accepted, the segment's own
    /// score reaches [`Policy::context_floor`] (so it must have at least
    /// [`Policy::min_speech_ms`] of speech to be scored), and the two together reach the accept
    /// threshold. It never overrides a Reject.
    pub fn verify_segment(&mut self, start_ms: u64, samples: &[f32], ctx: Ctx) -> Verdict {
        let alone = self.verify_with(samples, ctx);
        if alone.decision != Decision::Unsure || matches!(alone.basis, Basis::Failed(_)) {
            return alone;
        }
        // A segment too short to score never leans on context, and one that sounds unlike the
        // owner does not either.
        if alone.score.is_none_or(|s| s < self.policy.context_floor) {
            return alone;
        }
        let context = self.context_before(start_ms);
        let context_ms = (context.len() * 1000 / SAMPLE_RATE as usize) as u32;
        let ca = quality::analyse(&context);
        if ca.speech_ms < self.policy.min_alone_ms {
            return alone;
        }
        let Ok(Some(cs)) = self.score(&context) else {
            return alone;
        };
        if self.policy.decide(cs, ca.speech_ms, ctx) != Decision::Accept {
            return alone;
        }
        let mut joined = context;
        joined.extend_from_slice(samples);
        let Ok(Some(js)) = self.score(&joined) else {
            return alone;
        };
        if js >= alone.accept_at {
            Verdict {
                decision: Decision::Accept,
                score: Some(js),
                basis: Basis::WithContext { context_ms },
                ..alone
            }
        } else {
            alone
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_favours_unsure() {
        let p = Policy::default();
        let c = Ctx::default();
        assert_eq!(p.decide(0.9, 2000, c), Decision::Accept);
        assert_eq!(p.decide(0.9, p.min_alone_ms - 10, c), Decision::Unsure);
        assert_eq!(p.decide(-0.5, p.min_alone_ms - 10, c), Decision::Unsure);
        assert_eq!(p.decide(p.accept - 0.01, 2000, c), Decision::Unsure);
        assert_eq!(p.decide(p.reject - 0.01, 2000, c), Decision::Reject);
        let playing = Ctx { other_audio: true };
        assert!(p.accept_at(playing) > p.accept_at(c));
        assert_eq!(p.decide(p.accept, 2000, playing), Decision::Unsure);
    }

    fn heard(start_ms: u64, ms: u64, value: f32) -> Heard {
        Heard {
            start_ms,
            end_ms: start_ms + ms,
            samples: vec![value; (ms * 16) as usize],
        }
    }

    #[test]
    fn context_is_contiguous_speech_only() {
        let p = Policy::default();
        // 1 s at 0..1000, 1 s at 1300..2300, then the segment at 2600.
        let h: VecDeque<Heard> = [heard(0, 1000, 1.0), heard(1300, 1000, 2.0)].into();
        let c = context_before(&h, &p, 2600);
        assert_eq!(c.len(), 32_000);
        assert_eq!(c[0], 1.0);
        assert_eq!(c[31_999], 2.0);
        // A gap longer than context_gap_ms before the segment: no context at all.
        assert!(context_before(&h, &p, 2300 + u64::from(p.context_gap_ms) + 1).is_empty());
        // A long gap between the pieces: only the newer one.
        let h: VecDeque<Heard> = [heard(0, 1000, 1.0), heard(3000, 1000, 2.0)].into();
        assert_eq!(context_before(&h, &p, 4100).len(), 16_000);
        // The segment itself, already heard, is skipped; the cap holds.
        let h: VecDeque<Heard> = [heard(0, 6000, 1.0), heard(6100, 500, 3.0)].into();
        let c = context_before(&h, &p, 6100);
        assert_eq!(c.len(), p.context_max_ms as usize * 16);
        assert!(c.iter().all(|&x| x == 1.0));
    }

    #[test]
    fn verifier_with_installed_model() {
        let Some(dir) = model::find_installed() else {
            eprintln!("model not installed; skipped");
            return;
        };
        let e = Embedder::load(&dir, LoadOpts::default()).unwrap();
        let mut seed = 7u64;
        let mut noise = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        };
        let sig: Vec<f32> = (0..32_000).map(|i| 0.2 * (i as f32 * 0.05).sin() + 0.05 * noise()).collect();
        let emb = e.embed(&sig).unwrap();
        assert_eq!(emb.len(), e.dim());
        let p = Profile::new(model::DEFAULT, vec![emb], vec![2000]);
        let mut v = Verifier::new(&dir, p, model::DEFAULT).unwrap();
        assert!(!v.is_loaded());
        let r = v.verify(&vec![0.0; 16_000]);
        assert_eq!((r.decision, r.basis), (Decision::Unsure, Basis::TooShort));
        assert!(!v.is_loaded(), "silence must not load the model");
        let r = v.verify(&sig);
        assert!(r.score.unwrap() > 0.99, "{r:?}");
        assert!(v.is_loaded());
        // A 0.5 s piece of the same sound is Unsure alone, Accept right after 2 s of it, and
        // Unsure again when the gap is too long.
        let short = &sig[..8_000];
        assert_eq!(v.verify(short).decision, Decision::Unsure);
        v.hear(10_000, &sig);
        let r = v.verify_segment(12_000 + 200, short, Ctx::default());
        assert_eq!(r.decision, Decision::Accept, "{r:?}");
        assert!(matches!(r.basis, Basis::WithContext { context_ms: 2000 }), "{r:?}");
        let r = v.verify_segment(12_000 + 2_000, short, Ctx::default());
        assert_eq!(r.decision, Decision::Unsure, "{r:?}");
        v.reset();
        let r = v.verify_segment(12_000 + 200, short, Ctx::default());
        assert_eq!(r.decision, Decision::Unsure, "{r:?}");
        v.idle = Duration::ZERO;
        assert!(v.unload_if_idle());
        assert!(!v.is_loaded());
    }

    #[test]
    fn normalise_and_dot() {
        let mut a = vec![3.0, 4.0];
        normalise(&mut a);
        assert!((dot(&a, &a) - 1.0).abs() < 1e-6);
        let mut z = vec![0.0, 0.0];
        normalise(&mut z);
        assert_eq!(z, vec![0.0, 0.0]);
    }
}
