//! Phonon 31M through the `ptts` crate: a streaming CPU model that reads characters (no lexicon),
//! with voices given as small embedding files. Same contract as the sherpa engine: audio goes to
//! the sink as the decoder produces it, and a sink that returns false ends generation (dropping
//! the stream stops the model's two worker threads after their current step).
use super::engine::{Sink, Tts};
use super::manifest::{Manifest, VoiceEntry};
use ptts::preprocess::Lang;
use ptts::synth::{DeviceKind, Quant, Session, SpeechOptions, Synth};
use std::path::Path;

pub struct Phonon {
    /// Kept alive for the session, which borrows nothing but needs the model's weights.
    _synth: Synth,
    session: Session,
    rate: u32,
}

impl Phonon {
    pub fn load(dir: &Path, m: &Manifest, voice: &VoiceEntry, threads: i32) -> Result<Self, String> {
        // The model's matrix kernels run on xn's own pool, sized from this (set before the first
        // load; the research measured 2 threads as the best trade on this class of machine).
        xn::set_num_threads(threads.clamp(1, 8) as usize);
        let role = |r: &str| m.role(dir, r).ok_or_else(|| format!("{} has no {r} file", m.name));
        let config = ptts::checkpoint::read_config(role("config")?).map_err(|e| format!("phonon config: {e}"))?;
        let mut synth = Synth::builder(config, role("weights")?, Lang::En)
            .tokenizer_file(role("tokenizer")?)
            .device(DeviceKind::Cpu)
            .quant(Quant::Q80)
            .build()
            .map_err(|e| format!("phonon load: {e}"))?;
        let reference = voice
            .reference
            .as_ref()
            .ok_or_else(|| format!("voice {} has no embedding file", voice.id))?;
        let path = dir.join(super::manifest::safe_relative(reference)?);
        synth
            .add_voice_file(&voice.id, &path)
            .map_err(|e| format!("phonon voice {}: {e}", voice.id))?;
        // Priming the voice once here keeps its cost (a few hundred ms) out of the first reply.
        let session = synth
            .session_default(&SpeechOptions::default().voice(voice.id.clone()))
            .map_err(|e| format!("phonon session: {e}"))?;
        let rate = synth.sample_rate();
        Ok(Self {
            _synth: synth,
            session,
            rate,
        })
    }
}

impl Tts for Phonon {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// Phonon has no speed control: pace comes from the voice and the punctuation the shaping
    /// layer writes, so `speed` is not used.
    fn generate(&mut self, text: &str, _speed: f32, mut sink: Sink) -> Result<Vec<f32>, String> {
        if text.contains('\0') {
            return Err("text contains NUL".into());
        }
        let mut all = Vec::new();
        let stream = self.session.stream(text).map_err(|e| format!("phonon: {e}"))?;
        for chunk in stream {
            let chunk = chunk.map_err(|e| format!("phonon: {e}"))?;
            if !sink(&chunk) {
                // Dropping the stream here closes its channels and joins the workers.
                all.extend_from_slice(&chunk);
                return Ok(all);
            }
            all.extend_from_slice(&chunk);
        }
        Ok(all)
    }
}
