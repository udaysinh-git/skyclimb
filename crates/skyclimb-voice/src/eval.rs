//! `skyclimb-voice transcribe`: offline check of the listening pipeline on WAV files.
//!
//! Audio is fed in 20 ms steps as fast as the CPU allows, on a simulated clock. Each delay is
//! reported as audio-clock time plus the measured decode time of the step that produced it,
//! which is what a live microphone sees on this machine. Previews run inline here (on the live
//! path they run on their own thread), and their cost is reported separately.
//!
//! With `SKYCLIMB_VOCAB=FILE` in the environment (a word list as `bench --vocab` takes), each
//! file's text also goes through the "My words" correction pass, and the WER is given both ways.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::listen::{Cut, Heard, ListenOpts, Listener};
use crate::stt::{ModelFiles, SAMPLE_RATE, Stt, SttOpts, normalise};

pub struct EvalOpts {
    pub listen: ListenOpts,
    pub stt: SttOpts,
    pub show_text: bool,
    /// Empty the working set before each file (measures what trimming costs the next decode).
    pub trim_ws: bool,
    /// Score each file as an approval answer (its .txt says what was meant).
    pub approval: bool,
}

pub fn load_wav_16k(path: &Path) -> Result<Vec<f32>, String> {
    let w = sherpa_onnx::Wave::read(&path.to_string_lossy()).ok_or_else(|| format!("cannot read WAV {}", path.display()))?;
    let rate = w.sample_rate();
    let s = w.samples().to_vec();
    if rate as u32 == SAMPLE_RATE {
        return Ok(s);
    }
    let r = sherpa_onnx::LinearResampler::create(rate, SAMPLE_RATE as i32).ok_or("resampler")?;
    Ok(r.resample(&s, true))
}

fn wer(reference: &str, hyp: &str) -> (usize, usize) {
    let clean = |s: &str| normalise(&s.replace(|c: char| !c.is_alphanumeric() && c != '\'' && c != ' ', " "));
    let r: Vec<String> = clean(reference).split(' ').filter(|w| !w.is_empty()).map(String::from).collect();
    let h: Vec<String> = clean(hyp).split(' ').filter(|w| !w.is_empty()).map(String::from).collect();
    let mut prev: Vec<usize> = (0..=h.len()).collect();
    for i in 1..=r.len() {
        let mut cur = vec![i; h.len() + 1];
        for j in 1..=h.len() {
            let sub = prev[j - 1] + usize::from(r[i - 1] != h[j - 1]);
            cur[j] = sub.min(prev[j] + 1).min(cur[j - 1] + 1);
        }
        prev = cur;
    }
    (prev[h.len()], r.len())
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    if v.is_empty() { f64::NAN } else { v[v.len() / 2] }
}

pub fn run(model_dir: &Path, wavs: &[String], o: &EvalOpts) -> Result<(), String> {
    let files = ModelFiles::find(model_dir)?;
    let t_load = Instant::now();
    let stt = Stt::new(&files, &o.stt)?;
    eprintln!("model {} loaded in {} ms", model_dir.display(), t_load.elapsed().as_millis());
    let mut l = Listener::new(stt, o.listen);
    let lex = match std::env::var_os("SKYCLIMB_VOCAB") {
        Some(f) => {
            let words = crate::bench::vocab::load_file(Path::new(&f))?;
            eprintln!("my words: {} entries from {}", words.len(), Path::new(&f).display());
            Some(crate::bench::vocab::Lexicon::new(&words))
        }
        None => None,
    };
    let mut tot_err_on = 0;
    println!("file\tdur_s\tfirst_words_ms\tclause_after_speech_end_ms\tmax_step_ms\trtf_live\tpreview_ms_per_s\terrs/words\ttext");
    let (mut tot_err, mut tot_words) = (0, 0);
    let mut all_fp = Vec::new();
    let mut all_st = Vec::new();
    let mut all_rtf = Vec::new();
    // Simulated clock: audio time plus the compute spent so far on this step.
    let base = Instant::now();
    let mut clock_ms = 0.0f64;
    let mb = |x: usize| x as f64 / 1_048_576.0;
    let mut decoded_ws = Vec::new();
    // Approval answers: right, unclear (asked again), wrong.
    let mut approvals = [0u32; 3];
    for wav in wavs {
        let path = Path::new(wav);
        let audio = load_wav_16k(path)?;
        if o.trim_ws {
            // As the pop-up would after a quiet spell: the next decode pays the soft faults.
            let before = crate::sys::mem_info().map_or(0.0, |m| mb(m.working_set));
            crate::sys::trim_working_set();
            let after = crate::sys::mem_info().map_or(0.0, |m| mb(m.working_set));
            eprintln!("  trim: working set {before:.1} MB -> {after:.1} MB");
        }
        let reference = std::fs::read_to_string(path.with_extension("txt")).ok();
        let mut feed = vec![0.0f32; 4800];
        feed.extend_from_slice(&audio);
        feed.extend(std::iter::repeat_n(0.0, 24_000));
        let mut texts: Vec<String> = Vec::new();
        let mut onset: Option<f64> = None;
        let mut first_words: Option<f64> = None;
        let mut stable: Vec<f64> = Vec::new();
        let (mut max_step, mut live_cost, mut preview_cost) = (0.0f64, 0.0f64, 0.0f64);
        let at_ms = |i: Instant| i.duration_since(base).as_secs_f64() * 1000.0;
        for chunk in feed.chunks(320) {
            clock_ms += chunk.len() as f64 / 16.0;
            let at = base + Duration::from_secs_f64(clock_ms / 1000.0);
            let t = Instant::now();
            let heard = l.push(chunk, at);
            let step = t.elapsed().as_secs_f64() * 1000.0;
            live_cost += step;
            max_step = max_step.max(step);
            for h in heard {
                match h {
                    Heard::SpeechStart(i) => {
                        onset.get_or_insert(at_ms(i));
                    }
                    Heard::Partial(p) => {
                        if first_words.is_none() && !p.is_empty() {
                            first_words = Some(clock_ms + step);
                        }
                    }
                    Heard::Clause { text, cut, speech_end, .. } => {
                        if let (Cut::Pause | Cut::Endpoint, Some(e)) = (cut, speech_end) {
                            stable.push(clock_ms + step - at_ms(e));
                        }
                        texts.push(text);
                    }
                    Heard::Error(e) => eprintln!("{e}"),
                    Heard::Final { .. } => {}
                }
            }
            if let Some(job) = l.preview_due(at) {
                let t = Instant::now();
                let p = job.run();
                let c = t.elapsed().as_secs_f64() * 1000.0;
                preview_cost += c;
                let seg = l.seg_id();
                l.set_preview(seg, &p);
                if first_words.is_none() && !l.display_pending().is_empty() {
                    first_words = Some(clock_ms + step + c);
                }
                if o.show_text {
                    eprintln!(
                        "    preview {:.0} ms ({:.1} s audio, {c:.0} ms): {}",
                        clock_ms,
                        job.audio_secs(),
                        p.text
                    );
                }
            }
        }
        if let Some(Heard::Clause { text, .. }) = l.cut(Cut::Flush) {
            texts.push(text);
        }
        if let Some(m) = crate::sys::mem_info() {
            decoded_ws.push(mb(m.working_set));
            eprintln!(
                "  after decode: working set {:.1} MB, private {:.1} MB",
                mb(m.working_set),
                mb(m.private)
            );
        }
        let secs = feed.len() as f64 / 16000.0;
        let rtf = live_cost / 1000.0 / secs;
        all_rtf.push(rtf);
        let hyp = texts.join(" | ");
        if o.approval
            && let Some(r) = reference.as_deref()
        {
            use crate::phrases::{Answer, answer};
            let (want, got) = (answer(r), answer(&texts.join(" ")));
            let k = match (want, got) {
                (w, g) if w == g => 0,
                (_, Answer::Unclear) => 1,
                _ => 2,
            };
            approvals[k] += 1;
            if k > 0 {
                eprintln!(
                    "  approval {}: said {r:?}, heard {:?} -> {got:?}",
                    if k == 1 { "unclear" } else { "WRONG" },
                    texts.join(" ")
                );
            }
        }
        let (e, n) = reference.as_deref().map(|r| wer(r, &hyp.replace('|', " "))).unwrap_or((0, 0));
        tot_err += e;
        tot_words += n;
        if let Some(lex) = &lex {
            // The pass runs on each clause, as in the pop-up.
            let fixed: Vec<String> = texts.iter().map(|t| crate::bench::vocab::correct(t, lex).text).collect();
            let fixed = fixed.join(" | ");
            let (e2, _) = reference.as_deref().map(|r| wer(r, &fixed.replace('|', " "))).unwrap_or((0, 0));
            tot_err_on += e2;
            if fixed != hyp && o.show_text {
                eprintln!("  my words: {fixed}");
            }
        }
        let fp = match (first_words, onset) {
            (Some(p), Some(on)) => p - on,
            _ => f64::NAN,
        };
        if fp.is_finite() {
            all_fp.push(fp);
        }
        all_st.extend(stable.iter().copied());
        println!(
            "{}\t{:.2}\t{:.0}\t{}\t{:.1}\t{:.3}\t{:.0}\t{e}/{n}\t{}",
            path.file_name().unwrap_or_default().to_string_lossy(),
            audio.len() as f64 / 16000.0,
            fp,
            stable.iter().map(|x| format!("{x:.0}")).collect::<Vec<_>>().join(","),
            max_step,
            rtf,
            preview_cost / secs,
            if o.show_text { hyp } else { String::new() }
        );
    }
    if o.approval {
        println!(
            "APPROVALS\tright {}\tunclear {}\twrong {}",
            approvals[0], approvals[1], approvals[2]
        );
    }
    if !decoded_ws.is_empty() {
        eprintln!("working set after decodes p50 {:.1} MB", median(&mut decoded_ws));
    }
    println!(
        "TOTAL\tWER {:.1}% ({tot_err}/{tot_words})\tfirst words after speech start p50 {:.0} ms\tclause stable after speech end p50 {:.0} ms\tlive RTF p50 {:.3}",
        100.0 * tot_err as f64 / tot_words.max(1) as f64,
        median(&mut all_fp),
        median(&mut all_st),
        median(&mut all_rtf)
    );
    if lex.is_some() {
        println!(
            "MY WORDS\tWER {:.1}% ({tot_err_on}/{tot_words}) after the correction pass",
            100.0 * tot_err_on as f64 / tot_words.max(1) as f64
        );
    }
    Ok(())
}
