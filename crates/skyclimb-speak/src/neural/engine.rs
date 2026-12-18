//! The synthesis engine behind the neural backend: sherpa-onnx offline TTS, plus the trait the
//! worker uses so tests can substitute a fake.
use super::manifest::{Kind, Manifest, VoiceEntry};
use sherpa_onnx::{GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig};
use std::path::{Path, PathBuf};

/// Receives audio as it is generated. Returning false stops generation early.
pub type Sink = Box<dyn FnMut(&[f32]) -> bool + Send>;

pub trait Tts: Send {
    fn sample_rate(&self) -> u32;
    /// Synthesises one chunk. Pieces go to `sink` as soon as the model has them (per sentence for
    /// most models, per frame block for streaming ones); the full audio is returned as well.
    fn generate(&mut self, text: &str, speed: f32, sink: Sink) -> Result<Vec<f32>, String>;
}

/// ONNX Runtime session options for lean memory, the same settings skyclimb-voice uses for
/// recognition: no CPU arena, no memory pattern, no weight pre-packing, and external weights
/// mapped from their file.
pub fn provider(model_dir: Option<&Path>) -> Result<String, String> {
    let mut cfg =
        String::from("# written by skyclimb-speak\nEnableCpuMemArena=0\nEnableMemPattern=0\nSessionConfig.session.disable_prepacking=1\n");
    if let Some(d) = model_dir {
        cfg.push_str(&format!(
            "SessionConfig.session.model_external_initializers_file_folder_path={}\n",
            d.display()
        ));
    }
    let dir = super::manifest::voice_root().join("ort");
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

pub struct Sherpa {
    tts: OfflineTts,
    generation: GenerationConfig,
    rate: u32,
    lexicon: Option<super::g2p::Lexicon>,
}

impl Sherpa {
    pub fn load(dir: &Path, m: &Manifest, voice: &VoiceEntry, threads: i32) -> Result<Self, String> {
        let t = &m.tuning;
        // Our own lexicon front end for models that read phoneme codepoints (see g2p.rs).
        let own = m.roles.contains_key("lexicon")
            && matches!(m.engine, Kind::Vits | Kind::Matcha | Kind::Kokoro | Kind::Kitten)
            && !t.sherpa_lexicon.unwrap_or(false);
        let lexicon = match (own, m.role(dir, "lexicon"), m.role(dir, "tokens")) {
            (true, Some(l), Some(tk)) => Some(super::g2p::Lexicon::load(Path::new(&l), Path::new(&tk))?),
            _ => None,
        };
        let r = |role: &str| if role == "lexicon" && own { None } else { m.role(dir, role) };
        let mut model = OfflineTtsModelConfig {
            num_threads: threads.max(1),
            provider: Some(provider(m.has_external_weights().then_some(dir))?),
            // Diagnostic: sherpa-onnx logs the tokens it feeds the model.
            debug: std::env::var_os("SKYCLIMB_SPEAK_SHERPA_DEBUG").is_some(),
            ..Default::default()
        };
        match m.engine {
            Kind::Vits => {
                let c = &mut model.vits;
                c.model = r("model");
                c.tokens = r("tokens");
                c.lexicon = r("lexicon");
                c.dict_dir = r("dict_dir");
                c.noise_scale = t.noise_scale.unwrap_or(c.noise_scale);
                c.noise_scale_w = t.noise_scale_w.unwrap_or(c.noise_scale_w);
                c.length_scale = t.length_scale.unwrap_or(c.length_scale);
            }
            Kind::Matcha => {
                let c = &mut model.matcha;
                c.acoustic_model = r("acoustic_model");
                c.vocoder = r("vocoder");
                c.tokens = r("tokens");
                c.lexicon = r("lexicon");
                c.dict_dir = r("dict_dir");
                c.noise_scale = t.noise_scale.unwrap_or(c.noise_scale);
                c.length_scale = t.length_scale.unwrap_or(c.length_scale);
            }
            Kind::Kokoro => {
                let c = &mut model.kokoro;
                c.model = r("model");
                c.voices = r("voices");
                c.tokens = r("tokens");
                c.lexicon = r("lexicon");
                c.dict_dir = r("dict_dir");
                c.length_scale = t.length_scale.unwrap_or(c.length_scale);
            }
            Kind::Kitten => {
                let c = &mut model.kitten;
                c.model = r("model");
                c.voices = r("voices");
                c.tokens = r("tokens");
                c.lexicon = r("lexicon");
                c.length_scale = t.length_scale.unwrap_or(c.length_scale);
            }
            Kind::Zipvoice => {
                let c = &mut model.zipvoice;
                c.encoder = r("encoder");
                c.decoder = r("decoder");
                c.vocoder = r("vocoder");
                c.tokens = r("tokens");
                c.lexicon = r("lexicon");
            }
            Kind::Pocket => {
                let c = &mut model.pocket;
                c.lm_flow = r("lm_flow");
                c.lm_main = r("lm_main");
                c.encoder = r("encoder");
                c.decoder = r("decoder");
                c.text_conditioner = r("text_conditioner");
                c.vocab_json = r("vocab_json");
                c.token_scores_json = r("token_scores_json");
                c.voice_embedding_cache_capacity = 1;
            }
            Kind::Supertonic => {
                let c = &mut model.supertonic;
                c.duration_predictor = r("duration_predictor");
                c.text_encoder = r("text_encoder");
                c.vector_estimator = r("vector_estimator");
                c.vocoder = r("vocoder");
                c.tts_json = r("tts_json");
                c.unicode_indexer = r("unicode_indexer");
                c.voice_style = r("voice_style");
            }
            Kind::Phonon => return Err("Phonon voices load through the Phonon engine".into()),
        }
        let config = OfflineTtsConfig {
            model,
            max_num_sentences: 1,
            silence_scale: t.silence_scale.unwrap_or(0.2),
            ..Default::default()
        };
        let tts = OfflineTts::create(&config).ok_or_else(|| format!("sherpa-onnx could not load {}", m.name))?;
        let mut generation = GenerationConfig {
            sid: voice.sid,
            silence_scale: t.silence_scale.unwrap_or(0.2),
            extra: t.extra.clone(),
            ..Default::default()
        };
        if let Some(n) = t.num_steps {
            generation.num_steps = n;
        }
        if let Some(reference) = &voice.reference {
            let p: PathBuf = dir.join(super::manifest::safe_relative(reference)?);
            let w = sherpa_onnx::Wave::read(&p.to_string_lossy()).ok_or_else(|| format!("cannot read {}", p.display()))?;
            generation.reference_audio = Some(w.samples().to_vec());
            generation.reference_sample_rate = w.sample_rate();
        }
        let rate = u32::try_from(tts.sample_rate()).unwrap_or(m.sample_rate);
        Ok(Self {
            tts,
            generation,
            rate,
            lexicon,
        })
    }
}

impl Tts for Sherpa {
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn generate(&mut self, text: &str, speed: f32, mut sink: Sink) -> Result<Vec<f32>, String> {
        if text.contains('\0') {
            return Err("text contains NUL".into());
        }
        let mut g = self.generation.clone();
        g.speed = speed.clamp(0.5, 2.);
        if let Some(l) = &self.lexicon {
            let cps = l.phonemes(text);
            if cps.is_empty() {
                return Ok(Vec::new());
            }
            g.phoneme_codepoints = Some(vec![cps]);
        }
        let audio = self
            .tts
            .generate_with_config(text, &g, Some(move |s: &[f32], _progress: f32| sink(s)))
            .ok_or("generation failed")?;
        Ok(audio.samples().to_vec())
    }
}

/// Drops the silence a model puts before and after a chunk (keeping short margins), so pauses
/// come from the prosody layer alone, and converts to 16-bit PCM. Works on streamed pieces.
pub struct Trim {
    started: bool,
    hold: Vec<i16>,
    lead: usize,
    tail: usize,
}
const LOUD: i16 = 300;
impl Trim {
    pub fn new(rate: u32) -> Self {
        Self {
            started: false,
            hold: Vec::new(),
            lead: rate as usize / 100,
            tail: rate as usize * 40 / 1000,
        }
    }
    pub fn push(&mut self, s: &[f32], out: &mut Vec<i16>) {
        let pcm = s.iter().map(|x| (x.clamp(-1., 1.) * 32767.) as i16);
        let start = self.hold.len();
        self.hold.extend(pcm);
        let loud = |x: &i16| x.unsigned_abs() > LOUD as u16;
        if !self.started {
            match self.hold[start..].iter().position(loud) {
                Some(i) => {
                    self.started = true;
                    let from = (start + i).saturating_sub(self.lead);
                    self.hold.drain(..from);
                }
                None => {
                    let keep = self.hold.len().saturating_sub(self.lead);
                    self.hold.drain(..keep);
                    return;
                }
            }
        }
        if let Some(last) = self.hold.iter().rposition(loud) {
            out.extend(self.hold.drain(..=last));
        }
    }
    pub fn finish(&mut self, out: &mut Vec<i16>) {
        if self.started {
            let n = self.hold.len().min(self.tail);
            out.extend(self.hold.drain(..n));
        }
        self.hold.clear();
        self.started = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trims_edges_keeps_inner_gaps() {
        let mut t = Trim::new(1000);
        let mut out = Vec::new();
        let quiet = vec![0.; 200];
        let loud = vec![0.5; 50];
        t.push(&quiet, &mut out);
        assert!(out.is_empty());
        t.push(&loud, &mut out);
        // 10 ms lead margin at 1 kHz is 10 samples.
        assert_eq!(out.len(), 60);
        t.push(&quiet[..30], &mut out);
        assert_eq!(out.len(), 60);
        t.push(&loud, &mut out);
        assert_eq!(out.len(), 140);
        t.push(&quiet, &mut out);
        t.finish(&mut out);
        // 40 ms tail.
        assert_eq!(out.len(), 180);
        // Silence only: nothing.
        let mut out = Vec::new();
        t.push(&quiet, &mut out);
        t.finish(&mut out);
        assert!(out.is_empty());
    }
}
