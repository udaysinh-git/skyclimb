//! Renders the same sentences through sherpa-onnx's own lexicon and through this crate's lexicon
//! front end (phoneme codepoints), and compares the audio. Writes WAVs only.
//!
//! Build with `cargo build -p skyclimb-speak --examples`, then: g2p_compare MODEL_DIR OUT_DIR [sentence ...]
use skyclimb_speak::neural::{
    engine::{Sherpa, Tts},
    manifest::Manifest,
    wav_bytes,
};
use std::path::Path;

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let dir = args.next().ok_or("usage: g2p_compare MODEL_DIR OUT_DIR [sentence ...]")?;
    let out = args.next().ok_or("missing OUT_DIR")?;
    let mut sentences: Vec<String> = args.collect();
    if sentences.is_empty() {
        sentences = vec![
            "I've moved the window to the left half of your screen.".into(),
            "Do you want me to try the File menu instead?".into(),
            "Send this email to Priya, or to Doctor Mehta?".into(),
        ];
    }
    let dir = Path::new(&dir);
    let m = Manifest::read(dir)?;
    let v = m.voice(None)?.clone();
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    if let (Some(l), Some(t)) = (m.role(dir, "lexicon"), m.role(dir, "tokens")) {
        let lex = skyclimb_speak::neural::g2p::Lexicon::load(Path::new(&l), Path::new(&t))?;
        for s in &sentences {
            let p: String = lex.phonemes(s).iter().filter_map(|c| char::from_u32(*c as u32)).collect();
            println!("{}", serde_json::json!({"own_phonemes": p}));
        }
    }
    let mut theirs = m.clone();
    theirs.tuning.sherpa_lexicon = Some(true);
    for (label, man) in [("sherpa", &theirs), ("own", &m)] {
        let t = std::time::Instant::now();
        let mut tts = Sherpa::load(dir, man, &v, 2)?;
        let load = t.elapsed();
        for (i, s) in sentences.iter().enumerate() {
            let a = tts.generate(s, 1., Box::new(|_| true))?;
            let pcm: Vec<i16> = a.iter().map(|x| (x.clamp(-1., 1.) * 32767.) as i16).collect();
            let path = Path::new(&out).join(format!("{}-{label}-{i}.wav", m.name));
            std::fs::write(&path, wav_bytes(&pcm, tts.sample_rate())).map_err(|e| e.to_string())?;
            let energy = (a.iter().map(|x| x * x).sum::<f32>() / a.len().max(1) as f32).sqrt();
            println!(
                "{}",
                serde_json::json!({"frontend": label, "load_ms": load.as_millis(), "sentence": i, "samples": a.len(), "rms": energy, "wav": path})
            );
        }
        let (ws, private) = skyclimb_speak::memory().map_err(|e| e.to_string())?;
        println!(
            "{}",
            serde_json::json!({"frontend": label, "ws_mb": ws / 1048576, "private_mb": private / 1048576})
        );
    }
    Ok(())
}
