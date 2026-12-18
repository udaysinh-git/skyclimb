//! Transcribes WAV files with a local NeMo transducer (Parakeet TDT) to check what a neural voice
//! actually said. Reads files only; never opens an audio device.
//!
//! Build with `cargo build -p skyclimb-speak --examples`, then: asr_check MODEL_DIR a.wav [b.wav ...]
use sherpa_onnx::{LinearResampler, OfflineRecognizer, OfflineRecognizerConfig, Wave};
use std::path::Path;

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let dir = args.next().ok_or("usage: asr_check MODEL_DIR WAV...")?;
    let dir = Path::new(&dir);
    let f = |n: &str| Some(dir.join(n).to_string_lossy().into_owned());
    let mut c = OfflineRecognizerConfig::default();
    c.model_config.transducer.encoder = f("encoder.int8.onnx");
    c.model_config.transducer.decoder = f("decoder.int8.onnx");
    c.model_config.transducer.joiner = f("joiner.int8.onnx");
    c.model_config.tokens = f("tokens.txt");
    c.model_config.model_type = Some("nemo_transducer".into());
    c.model_config.num_threads = 2;
    let ext = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .any(|e| e.file_name().to_string_lossy().ends_with(".weights"));
    c.model_config.provider = Some(skyclimb_speak::neural::engine::provider(ext.then_some(dir))?);
    c.decoding_method = Some("greedy_search".into());
    let rec = OfflineRecognizer::create(&c).ok_or("cannot load recogniser")?;
    for wav in args {
        let w = Wave::read(&wav).ok_or_else(|| format!("cannot read {wav}"))?;
        let samples = if w.sample_rate() == 16000 {
            w.samples().to_vec()
        } else {
            LinearResampler::create(w.sample_rate(), 16000)
                .ok_or("resampler")?
                .resample(w.samples(), true)
        };
        let s = rec.create_stream();
        s.accept_waveform(16000, &samples);
        rec.decode(&s);
        let text = s.get_result().map(|r| r.text).unwrap_or_default();
        println!(
            "{}",
            serde_json::json!({"wav": wav, "seconds": w.num_samples() as f64 / w.sample_rate() as f64, "text": text.trim()})
        );
    }
    Ok(())
}
