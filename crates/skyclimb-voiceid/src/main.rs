//! `skyclimb-voiceid`: install, enrol, check and measure local speaker verification. Reads WAV
//! files only; it never opens a microphone or plays sound.

mod procstat;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use skyclimb_voiceid::model::{self, ModelSpec};
use skyclimb_voiceid::profile::{self, Acl, Profile};
use skyclimb_voiceid::quality;
use skyclimb_voiceid::{Ctx, Decision, Embedder, EnrolConfig, Enroller, LoadOpts, Policy, SAMPLE_RATE, Verifier, dot, normalise};

use procstat::mb;

const USAGE: &str = "\
skyclimb-voiceid: local speaker verification (sherpa-onnx speaker embeddings)

USAGE:
  skyclimb-voiceid download-model [--model ID] [--dir DIR] [--from FILE] [--yes] [--list]
  skyclimb-voiceid enroll --from-wavs [--profile FILE] [--model ID] <WAV>...
  skyclimb-voiceid verify [--profile FILE] [--model ID] [--other-audio] <WAV>...
  skyclimb-voiceid eval [OPTIONS] <DIR>
  skyclimb-voiceid bench [--model ID | --model-file F] [--stock-ort] [--threads N] [--runs N]

download-model fetches the default model (or --model ID, see --list) from the official
sherpa-onnx release, checks its SHA-256 and installs it under
%LOCALAPPDATA%\\skyclimb\\voice\\models\\<id>.

enroll builds the owner profile from WAV files of the owner (16 kHz or resampled), each one
spoken phrase, and saves it to %LOCALAPPDATA%\\skyclimb\\voice\\voiceid\\profile.json (or
--profile). Each file is checked as the settings window would check a recording.

eval expects DIR/<speaker>/*.wav. Folders named imp-* are impostors only. Speakers with more
than --enrol clips are enrolled from their first --enrol clips (the first --enrol-secs of
speech of each) and tested on the rest; every clip of every other speaker is an impostor
trial. Each test clip is cut to each length in --lengths and tried clean, with steady noise
and with babble (three other talkers) at --snr dB.

eval OPTIONS:
  --model ID | --model-file F   model to test (default: the installed default)
  --enrol N          enrolment phrases per speaker (default 5)
  --enrol-secs S     speech used from each enrolment clip (default 3)
  --lengths L,..     test lengths in seconds (default 0.5,1,2,4)
  --conditions C,..  clean,noise,babble (default all)
  --snr DB           noise level for noise and babble (default 10)
  --max-test N       test clips per target speaker (default 15)
  --jobs N           worker threads (default 4)
  --thresholds T,..  accept thresholds for the sweep table (default 0.45,0.50,0.55,0.60,0.65)
  --channel          pass every clip (enrolment too) through one simulated laptop microphone
                     and small room, as when a video plays near the owner's own microphone
  --stock-ort        ONNX Runtime defaults instead of the lean settings
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("download-model") => download(&args[1..]),
        Some("enroll") => enroll(&args[1..]),
        Some("verify") => verify(&args[1..]),
        Some("eval") => eval(&args[1..]),
        Some("bench") => bench(&args[1..]),
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

const VALUE_FLAGS: &[&str] = &[
    "--model",
    "--model-file",
    "--dir",
    "--from",
    "--profile",
    "--enrol",
    "--enrol-secs",
    "--lengths",
    "--conditions",
    "--snr",
    "--max-test",
    "--thresholds",
    "--jobs",
    "--threads",
    "--runs",
];

struct Args {
    rest: Vec<String>,
    flags: BTreeMap<String, Vec<String>>,
}

impl Args {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut flags: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut rest = Vec::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if VALUE_FLAGS.contains(&a.as_str()) {
                let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                flags.entry(a.clone()).or_default().push(v.clone());
            } else if a.starts_with("--") {
                flags.entry(a.clone()).or_default();
            } else {
                rest.push(a.clone());
            }
        }
        Ok(Self { rest, flags })
    }

    fn one(&self, k: &str) -> Option<String> {
        self.flags.get(k).and_then(|v| v.last()).cloned()
    }

    fn has(&self, k: &str) -> bool {
        self.flags.contains_key(k)
    }

    fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> Result<T, String> {
        match self.one(k) {
            Some(v) => v.parse().map_err(|_| format!("{k}: not a number: {v}")),
            None => Ok(default),
        }
    }

    fn list(&self, k: &str, default: &str) -> Vec<String> {
        self.one(k)
            .unwrap_or_else(|| default.to_string())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    fn spec(&self) -> Result<&'static ModelSpec, String> {
        match self.one("--model") {
            Some(id) => model::find(&id).ok_or_else(|| format!("unknown model {id}; see download-model --list")),
            None => Ok(model::DEFAULT),
        }
    }

    /// The `.onnx` to load: --model-file, else the installed --model (or default).
    fn model_file(&self) -> Result<(PathBuf, String), String> {
        if let Some(f) = self.one("--model-file") {
            let p = PathBuf::from(&f);
            let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(f);
            return Ok((p, name));
        }
        let spec = self.spec()?;
        let dir = std::env::var_os("SKYCLIMB_VOICEID_MODEL")
            .filter(|_| self.one("--model").is_none())
            .map(PathBuf::from)
            .unwrap_or_else(|| spec.dir());
        if !spec.is_installed(&dir) {
            return Err(format!("{} is not installed; run `skyclimb-voiceid download-model`", spec.id));
        }
        Ok((dir.join(model::MODEL_FILE), spec.id.to_string()))
    }

    fn opts(&self) -> Result<LoadOpts, String> {
        Ok(LoadOpts {
            lean: !self.has("--stock-ort"),
            threads: self.num("--threads", 1)?,
        })
    }
}

/// Reads a WAV file as 16 kHz mono f32.
fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let w = sherpa_onnx::Wave::read(&path.to_string_lossy()).ok_or_else(|| format!("{}: not a readable WAV", path.display()))?;
    let rate = w.sample_rate();
    let s = w.samples();
    if rate == SAMPLE_RATE as i32 {
        return Ok(s.to_vec());
    }
    let r = sherpa_onnx::LinearResampler::create(rate, SAMPLE_RATE as i32).ok_or("resampler")?;
    Ok(r.resample(s, true))
}

fn download(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    if a.has("--list") {
        for m in model::CANDIDATES {
            let tag = if std::ptr::eq(*m, model::DEFAULT) { " (default)" } else { "" };
            println!("{:36} {:6.1} MB  {}{tag}", m.id, m.bytes as f64 / 1e6, m.file);
        }
        return Ok(());
    }
    let spec = a.spec()?;
    let dir = a.one("--dir").map(PathBuf::from).unwrap_or_else(|| spec.dir());
    match a.one("--from") {
        Some(f) => spec.install_from(Path::new(&f), &dir)?,
        None => spec.download(&dir, a.has("--yes"))?,
    }
    println!("installed {} in {}", spec.id, dir.display());
    Ok(())
}

fn enroll(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    if !a.has("--from-wavs") {
        return Err("enroll needs --from-wavs and WAV files (this tool never records)".into());
    }
    if a.rest.is_empty() {
        return Err("no WAV files given".into());
    }
    let spec = a.spec()?;
    let dir = spec.dir();
    if !spec.is_installed(&dir) {
        return Err(format!("{} is not installed; run `skyclimb-voiceid download-model`", spec.id));
    }
    let embedder = Embedder::load(&dir, a.opts()?).map_err(|e| e.to_string())?;
    let mut en = Enroller::new(embedder, spec, EnrolConfig::default());
    for f in &a.rest {
        let audio = read_wav(Path::new(f))?;
        match en.add(&audio) {
            Ok(s) => println!(
                "ok      {f}: {:.1} s speech, {:.0} dBFS, SNR {:.0} dB",
                s.analysis.speech_ms as f32 / 1000.0,
                s.analysis.speech_dbfs,
                s.analysis.snr_db
            ),
            Err(p) => println!("refused {f}: {p}"),
        }
    }
    for (i, c) in en.consistency().iter().enumerate() {
        println!("phrase {} agrees with the rest at {c:.3}", i + 1);
    }
    let p = en.finish().map_err(|p| p.to_string())?;
    let path = a.one("--profile").map(PathBuf::from).unwrap_or_else(profile::default_path);
    let acl = p.save(&path)?;
    println!(
        "saved {} ({} phrases, {:.1} s speech){}",
        path.display(),
        p.embeddings.len(),
        en.speech_ms() as f32 / 1000.0,
        if acl == Acl::UserOnly {
            ", user-only ACL"
        } else {
            ", ACL not changed"
        }
    );
    Ok(())
}

fn verify(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    let spec = a.spec()?;
    let path = a.one("--profile").map(PathBuf::from).unwrap_or_else(profile::default_path);
    let p = Profile::load(&path)?;
    let mut v = Verifier::new(&spec.dir(), p, spec).map_err(|e| e.to_string())?;
    v.opts = a.opts()?;
    let ctx = Ctx {
        other_audio: a.has("--other-audio"),
    };
    for f in &a.rest {
        let audio = read_wav(Path::new(f))?;
        let t = Instant::now();
        let r = v.verify_with(&audio, ctx);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let score = r.score.map_or("-".into(), |s| format!("{s:.3}"));
        println!(
            "{f}: {:?} score {score} (accept at {:.2}), {:.2} s speech, {:?}, {ms:.0} ms",
            r.decision,
            r.accept_at,
            r.speech_ms as f32 / 1000.0,
            r.basis
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// bench

fn bench(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    let (file, name) = a.model_file()?;
    let opts = a.opts()?;
    let runs: usize = a.num("--runs", 30)?;
    let mut seed = 0x5eed_u64;
    let signal: Vec<f32> = (0..SAMPLE_RATE as usize * 4)
        .map(|i| 0.1 * (i as f32 * 0.03).sin() + noise_sample(&mut seed) * 0.05)
        .collect();
    let m0 = procstat::mem();
    println!("model {name}, lean ORT {}, threads {}", opts.lean, opts.threads);
    println!(
        "process before any load: private {:.1} MB, working set {:.1} MB",
        mb(m0.private),
        mb(m0.working_set)
    );
    for round in ["cold", "warm"] {
        let before = procstat::mem();
        let t = Instant::now();
        let e = Embedder::load_file(&file, opts).map_err(|e| e.to_string())?;
        let load_ms = t.elapsed().as_secs_f64() * 1000.0;
        let loaded = procstat::mem();
        let first = Instant::now();
        e.embed(&signal[..SAMPLE_RATE as usize]).ok_or("no embedding")?;
        let first_ms = first.elapsed().as_secs_f64() * 1000.0;
        let used = procstat::mem();
        let mut lines = Vec::new();
        for secs in [0.5f32, 1.0, 1.5, 2.0, 4.0] {
            let n = (secs * SAMPLE_RATE as f32) as usize;
            let mut times = Vec::with_capacity(runs);
            let cpu0 = procstat::cpu_secs();
            for _ in 0..runs {
                let t = Instant::now();
                e.embed(&signal[..n]).ok_or("no embedding")?;
                times.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            let cpu = (procstat::cpu_secs() - cpu0) * 1000.0 / runs as f64;
            times.sort_by(f64::total_cmp);
            lines.push(format!(
                "  {secs:>3.1} s segment: median {:.1} ms, p90 {:.1} ms, CPU {cpu:.1} ms",
                times[runs / 2],
                times[runs * 9 / 10]
            ));
        }
        let busy = procstat::mem();
        drop(e);
        let after = procstat::mem();
        println!("{round}: load {load_ms:.0} ms, first 1 s segment {first_ms:.0} ms");
        println!(
            "  private MB: before {:.1}, loaded {:+.1}, after first {:+.1}, after {} runs {:+.1}, after unload {:+.1}",
            mb(before.private),
            mb(loaded.private) - mb(before.private),
            mb(used.private) - mb(before.private),
            runs * 5,
            mb(busy.private) - mb(before.private),
            mb(after.private) - mb(before.private)
        );
        println!(
            "  working set MB: loaded {:+.1}, busy {:+.1}, after unload {:+.1}",
            mb(loaded.working_set) - mb(before.working_set),
            mb(busy.working_set) - mb(before.working_set),
            mb(after.working_set) - mb(before.working_set)
        );
        for l in lines {
            println!("{l}");
        }
    }
    println!("peak working set {:.1} MB", mb(procstat::mem().peak_working_set));
    Ok(())
}

fn noise_sample(seed: &mut u64) -> f32 {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    (*seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5
}

// ---------------------------------------------------------------------------------------------
// eval

struct Clip {
    spk: usize,
    /// Speech part only, at most MAX_KEEP samples.
    audio: Vec<f32>,
}

struct Speaker {
    group: String,
    clips: Vec<usize>,
    target: bool,
}

const MAX_KEEP: usize = SAMPLE_RATE as usize * 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cond {
    Clean,
    Noise,
    Babble,
}

impl Cond {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "clean" => Ok(Self::Clean),
            "noise" => Ok(Self::Noise),
            "babble" => Ok(Self::Babble),
            _ => Err(format!("unknown condition {s}")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Noise => "noise",
            Self::Babble => "babble",
        }
    }
}

/// One test embedding: clip, length index, condition index.
struct Trial {
    clip: usize,
    li: usize,
    ci: usize,
    /// The clip was long enough for this length.
    made: bool,
    speech_ms: u32,
    emb: Option<Vec<f32>>,
}

fn group_of(name: &str) -> String {
    let base = name.strip_prefix("imp-").unwrap_or(name);
    let g = base.split('-').next().unwrap_or(base);
    if name.starts_with("imp-") {
        format!("imp-{g}")
    } else {
        g.to_string()
    }
}

fn hash(a: u64, b: u64) -> u64 {
    let mut x = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    x ^= x >> 31;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 29)
}

fn power(x: &[f32]) -> f64 {
    x.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() / x.len().max(1) as f64
}

/// Adds `noise` to `x` at `snr` dB.
fn mix(x: &mut [f32], noise: &[f32], snr: f32) {
    let px = power(x);
    let pn = power(noise);
    if pn <= 0.0 || px <= 0.0 {
        return;
    }
    let g = (px / pn / 10f64.powf(f64::from(snr) / 10.0)).sqrt() as f32;
    for (a, b) in x.iter_mut().zip(noise) {
        *a += g * b;
    }
}

/// Steady broadband noise, tilted towards low frequencies (fan, road, air conditioning).
fn steady_noise(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed | 1;
    let mut lp = 0f32;
    (0..n)
        .map(|_| {
            let w = noise_sample(&mut s);
            lp = 0.9 * lp + 0.1 * w;
            w * 0.3 + lp * 3.0
        })
        .collect()
}

/// One shared "laptop in a small room" channel: high-pass at about 200 Hz, a +6 dB presence
/// peak near 3 kHz, low-pass at about 6 kHz, three early reflections, and a little hiss. Used
/// with --channel on every clip (enrolment and tests), so all voices reach the model through
/// the same microphone and room, which tends to pull impostor scores up.
fn shared_channel(x: &[f32]) -> Vec<f32> {
    let fs = SAMPLE_RATE as f32;
    let biquad = |x: &[f32], b: [f32; 3], a: [f32; 3]| -> Vec<f32> {
        let (mut x1, mut x2, mut y1, mut y2) = (0f32, 0f32, 0f32, 0f32);
        x.iter()
            .map(|&v| {
                let y = (b[0] * v + b[1] * x1 + b[2] * x2 - a[1] * y1 - a[2] * y2) / a[0];
                (x2, x1, y2, y1) = (x1, v, y1, y);
                y
            })
            .collect()
    };
    let rbj = |kind: u8, f0: f32, q: f32, gain_db: f32| -> ([f32; 3], [f32; 3]) {
        let w = 2.0 * std::f32::consts::PI * f0 / fs;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * q);
        match kind {
            0 => ([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + alpha, -2.0 * c, 1.0 - alpha]),
            1 => ([(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0], [1.0 + alpha, -2.0 * c, 1.0 - alpha]),
            _ => {
                let g = 10f32.powf(gain_db / 40.0);
                (
                    [1.0 + alpha * g, -2.0 * c, 1.0 - alpha * g],
                    [1.0 + alpha / g, -2.0 * c, 1.0 - alpha / g],
                )
            }
        }
    };
    let (b, a) = rbj(0, 200.0, 0.707, 0.0);
    let y = biquad(x, b, a);
    let (b, a) = rbj(2, 3000.0, 1.0, 6.0);
    let y = biquad(&y, b, a);
    let (b, a) = rbj(1, 6000.0, 0.707, 0.0);
    let y = biquad(&y, b, a);
    let mut out = y.clone();
    for (delay_ms, g) in [(7.0f32, 0.5f32), (13.0, 0.35), (23.0, 0.25)] {
        let d = (delay_ms * fs / 1000.0) as usize;
        for i in d..out.len() {
            out[i] += g * y[i - d];
        }
    }
    let mut seed = 99u64;
    let p = power(&out).sqrt() as f32;
    for v in &mut out {
        *v += noise_sample(&mut seed) * p * 0.01;
    }
    out
}

struct EvalSet {
    clips: Vec<Clip>,
    speakers: Vec<Speaker>,
}

fn load_set(dir: &Path, enrol: usize, channel: bool) -> Result<EvalSet, String> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    names.sort();
    let mut clips = Vec::new();
    let mut speakers = Vec::new();
    for d in names {
        let name = d.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut files: Vec<PathBuf> = std::fs::read_dir(&d)
            .map_err(|e| format!("{}: {e}", d.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav")))
            .collect();
        files.sort();
        let spk = speakers.len();
        let mut ids = Vec::new();
        for f in files {
            let audio = read_wav(&f)?;
            let a = quality::analyse(&audio);
            let r = quality::trim(&audio, &a);
            let mut speech = audio[r].to_vec();
            speech.truncate(MAX_KEEP);
            if channel {
                speech = shared_channel(&speech);
            }
            ids.push(clips.len());
            clips.push(Clip { spk, audio: speech });
        }
        let target = !name.starts_with("imp-") && ids.len() > enrol;
        speakers.push(Speaker {
            group: group_of(&name),
            clips: ids,
            target,
        });
    }
    Ok(EvalSet { clips, speakers })
}

fn eer(tgt: &[f32], imp: &[f32]) -> (f32, f32) {
    if tgt.is_empty() || imp.is_empty() {
        return (f32::NAN, f32::NAN);
    }
    let mut all: Vec<(f32, bool)> = tgt.iter().map(|&s| (s, true)).chain(imp.iter().map(|&s| (s, false))).collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Threshold just above index i: targets at or below are rejected.
    let (nt, ni) = (tgt.len() as f32, imp.len() as f32);
    let mut fr = 0f32;
    let mut fa = ni;
    let mut best = (f32::MAX, 0f32, 0f32);
    for (s, is_t) in &all {
        if *is_t {
            fr += 1.0;
        } else {
            fa -= 1.0;
        }
        let (frr, far) = (fr / nt, fa / ni);
        let gap = (frr - far).abs();
        if gap < best.0 {
            best = (gap, (frr + far) / 2.0, *s);
        }
    }
    (best.1, best.2)
}

fn rate(v: &[f32], thr: f32) -> f32 {
    v.iter().filter(|&&s| s >= thr).count() as f32 / v.len().max(1) as f32
}

/// The score above which only `far` of impostors lie.
fn thr_at_far(imp: &[f32], far: f32) -> f32 {
    let mut v = imp.to_vec();
    v.sort_by(|a, b| b.total_cmp(a));
    let k = ((v.len() as f32 * far).floor() as usize).min(v.len().saturating_sub(1));
    v.get(k).copied().unwrap_or(f32::NAN)
}

fn pct(x: f32) -> String {
    if x.is_nan() { "  -  ".into() } else { format!("{:5.2}", x * 100.0) }
}

fn eval(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    let dir = PathBuf::from(a.rest.first().ok_or("eval needs a folder")?);
    let (file, name) = a.model_file()?;
    let opts = a.opts()?;
    let enrol: usize = a.num("--enrol", 5)?;
    let enrol_secs: f32 = a.num("--enrol-secs", 3.0)?;
    let snr: f32 = a.num("--snr", 10.0)?;
    let max_test: usize = a.num("--max-test", 15)?;
    let jobs: usize = a.num("--jobs", 4)?;
    let lengths: Vec<f32> = a
        .list("--lengths", "0.5,1,2,4")
        .iter()
        .map(|s| s.parse::<f32>().map_err(|_| format!("bad length {s}")))
        .collect::<Result<_, _>>()?;
    let conds: Vec<Cond> = a
        .list("--conditions", "clean,noise,babble")
        .iter()
        .map(|s| Cond::parse(s))
        .collect::<Result<_, _>>()?;
    let policy = Policy::default();

    let t0 = Instant::now();
    let set = load_set(&dir, enrol, a.has("--channel"))?;
    let targets: Vec<usize> = (0..set.speakers.len()).filter(|&s| set.speakers[s].target).collect();
    eprintln!(
        "loaded {} clips, {} speakers ({} targets) in {:.0} s",
        set.clips.len(),
        set.speakers.len(),
        targets.len(),
        t0.elapsed().as_secs_f64()
    );

    // Enrolment and test clips.
    let enrol_len = (enrol_secs * SAMPLE_RATE as f32) as usize;
    let mut enrol_clips: Vec<(usize, usize)> = Vec::new(); // (speaker, clip)
    let mut test_clips: Vec<usize> = Vec::new();
    for (si, s) in set.speakers.iter().enumerate() {
        if s.target {
            enrol_clips.extend(s.clips[..enrol].iter().map(|&c| (si, c)));
            test_clips.extend(s.clips[enrol..].iter().take(max_test));
        } else {
            test_clips.extend(&s.clips);
        }
    }
    let other_clips: Vec<usize> = (0..set.clips.len()).collect();
    let make = |clip: usize, li: usize, ci: usize| -> Option<Vec<f32>> {
        let c = &set.clips[clip];
        let n = (lengths[li] * SAMPLE_RATE as f32) as usize;
        if c.audio.len() < n {
            return None;
        }
        let off = (hash(clip as u64, li as u64) % (c.audio.len() - n + 1) as u64) as usize;
        let mut x = c.audio[off..off + n].to_vec();
        match conds[ci] {
            Cond::Clean => {}
            Cond::Noise => mix(&mut x, &steady_noise(n, hash(clip as u64, 77)), snr),
            Cond::Babble => {
                let mut b = vec![0f32; n];
                let mut k = 0u64;
                let mut used = 0;
                while used < 3 && k < 200 {
                    let o = other_clips[(hash(clip as u64, 1000 + k) % other_clips.len() as u64) as usize];
                    k += 1;
                    let oc = &set.clips[o];
                    if oc.spk == c.spk || oc.audio.len() < n {
                        continue;
                    }
                    let p = power(&oc.audio[..n]).sqrt() as f32;
                    if p <= 0.0 {
                        continue;
                    }
                    for (d, s) in b.iter_mut().zip(&oc.audio[..n]) {
                        *d += s / p;
                    }
                    used += 1;
                }
                mix(&mut x, &b, snr);
            }
        }
        Some(x)
    };

    // Work list: enrolment embeddings first, then trials.
    let mut trials: Vec<Trial> = Vec::new();
    for &c in &test_clips {
        for li in 0..lengths.len() {
            for ci in 0..conds.len() {
                trials.push(Trial {
                    clip: c,
                    li,
                    ci,
                    made: false,
                    speech_ms: 0,
                    emb: None,
                });
            }
        }
    }
    let enrol_embs: Mutex<Vec<Option<Vec<f32>>>> = Mutex::new(vec![None; enrol_clips.len()]);
    let trials = Mutex::new(trials);
    let n_trials = trials.lock().unwrap().len();
    let next = AtomicUsize::new(0);
    let total = enrol_clips.len() + n_trials;
    let t1 = Instant::now();
    let err: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|sc| {
        for _ in 0..jobs.max(1) {
            sc.spawn(|| {
                let e = match Embedder::load_file(&file, opts) {
                    Ok(e) => e,
                    Err(x) => {
                        *err.lock().unwrap() = Some(x.to_string());
                        return;
                    }
                };
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= total {
                        break;
                    }
                    if i < enrol_clips.len() {
                        let c = &set.clips[enrol_clips[i].1];
                        let x = &c.audio[..c.audio.len().min(enrol_len)];
                        enrol_embs.lock().unwrap()[i] = e.embed(x);
                        continue;
                    }
                    let j = i - enrol_clips.len();
                    let (clip, li, ci) = {
                        let t = &trials.lock().unwrap()[j];
                        (t.clip, t.li, t.ci)
                    };
                    let Some(x) = make(clip, li, ci) else { continue };
                    let an = quality::analyse(&x);
                    let emb = e.embed_speech(&x);
                    let mut t = trials.lock().unwrap();
                    t[j].made = true;
                    t[j].speech_ms = an.speech_ms;
                    t[j].emb = emb;
                    if j.is_multiple_of(2000) {
                        eprintln!("  {j}/{n_trials}");
                    }
                }
            });
        }
    });
    if let Some(e) = err.into_inner().unwrap() {
        return Err(e);
    }
    let secs = t1.elapsed().as_secs_f64();
    let enrol_embs = enrol_embs.into_inner().unwrap();
    let trials = trials.into_inner().unwrap();
    eprintln!("embedded {total} clips in {secs:.0} s ({jobs} threads)");

    // Profiles: centroid and the individual embeddings.
    let mut centroid: BTreeMap<usize, Vec<f32>> = BTreeMap::new();
    let mut members: BTreeMap<usize, Vec<Vec<f32>>> = BTreeMap::new();
    for ((spk, _), e) in enrol_clips.iter().zip(&enrol_embs) {
        if let Some(e) = e {
            members.entry(*spk).or_default().push(e.clone());
        }
    }
    for (spk, es) in &members {
        let mut c = vec![0f32; es[0].len()];
        for e in es {
            for (a, b) in c.iter_mut().zip(e) {
                *a += b;
            }
        }
        normalise(&mut c);
        centroid.insert(*spk, c);
    }

    println!(
        "model {name}; enrol {enrol} x {enrol_secs} s; {} targets; {} test clips; noise and babble at {snr} dB SNR",
        centroid.len(),
        test_clips.len()
    );
    println!(
        "policy: accept >= {:.2} ({:.2} with other audio), reject < {:.2}, not scored under {} ms speech, no decision alone under {} ms",
        policy.accept, policy.accept_other_audio, policy.reject, policy.min_speech_ms, policy.min_alone_ms
    );
    println!();
    println!(
        "{:>4} {:7} {:>6} {:>7} | {:>6} {:>6} {:>7} | {:>6} {:>6} {:>6} | {:>6} {:>6} {:>6} | {:>6} {:>6} {:>6} | {:>6}",
        "len",
        "cond",
        "tgt",
        "imp",
        "EER%",
        "@thr",
        "EERmax%",
        "thr1%",
        "thr.1%",
        "FRR.1%",
        "ownAcc",
        "ownUns",
        "ownRej",
        "impAcc",
        "impUns",
        "impRej",
        "FAR@a"
    );
    let mut group_far: BTreeMap<(usize, usize, &str), (usize, usize, f32)> = BTreeMap::new();
    let sweep: Vec<f32> = a
        .list("--thresholds", "0.45,0.50,0.55,0.60,0.65")
        .iter()
        .map(|s| s.parse::<f32>().map_err(|_| format!("bad threshold {s}")))
        .collect::<Result<_, _>>()?;
    let mut sweep_lines = Vec::new();
    for (li, len) in lengths.iter().enumerate() {
        for (ci, cond) in conds.iter().enumerate() {
            let ctx = Ctx {
                other_audio: *cond != Cond::Clean,
            };
            let mut tgt = Vec::new();
            let mut imp = Vec::new();
            let mut tgt_max = Vec::new();
            let mut imp_max = Vec::new();
            let mut own = [0usize; 3];
            let mut oth = [0usize; 3];
            // Scores of trials with enough speech to be accepted alone.
            let mut tgt_lone = Vec::new();
            let mut imp_lone = Vec::new();
            let slot = |d: Decision| match d {
                Decision::Accept => 0,
                Decision::Unsure => 1,
                Decision::Reject => 2,
            };
            for t in trials.iter().filter(|t| t.made && t.li == li && t.ci == ci) {
                let spk = set.clips[t.clip].spk;
                let Some(e) = &t.emb else {
                    // No embedding (too little audio for the model): Unsure for every target.
                    for &s in centroid.keys() {
                        if s == spk { own[1] += 1 } else { oth[1] += 1 }
                    }
                    continue;
                };
                for (&s, c) in &centroid {
                    let score = dot(e, c);
                    let mx = members[&s].iter().map(|m| dot(e, m)).fold(f32::MIN, f32::max);
                    let d = if t.speech_ms < policy.min_speech_ms {
                        Decision::Unsure
                    } else {
                        policy.decide(score, t.speech_ms, ctx)
                    };
                    let lone = t.speech_ms >= policy.min_alone_ms;
                    if s == spk {
                        tgt.push(score);
                        tgt_max.push(mx);
                        own[slot(d)] += 1;
                        if lone {
                            tgt_lone.push(score);
                        }
                    } else {
                        imp.push(score);
                        imp_max.push(mx);
                        if lone {
                            imp_lone.push(score);
                        }
                        oth[slot(d)] += 1;
                        let g = group_far
                            .entry((li, ci, set.speakers[spk].group.as_str()))
                            .or_insert((0, 0, f32::MIN));
                        g.0 += 1;
                        if d == Decision::Accept {
                            g.1 += 1;
                        }
                        g.2 = g.2.max(score);
                    }
                }
            }
            let (e, thr) = eer(&tgt, &imp);
            let (emax, _) = eer(&tgt_max, &imp_max);
            let t1 = thr_at_far(&imp, 0.01);
            let t01 = thr_at_far(&imp, 0.001);
            let frr01 = 1.0 - rate(&tgt, t01);
            let on = own.iter().sum::<usize>().max(1) as f32;
            let onn = oth.iter().sum::<usize>().max(1) as f32;
            println!(
                "{:>4} {:7} {:>6} {:>7} | {} {:>6.3} {}  | {:>6.3} {:>6.3} {} | {} {} {} | {} {} {} | {}",
                len,
                cond.name(),
                tgt.len(),
                imp.len(),
                pct(e),
                thr,
                pct(emax),
                t1,
                t01,
                pct(frr01),
                pct(own[0] as f32 / on),
                pct(own[1] as f32 / on),
                pct(own[2] as f32 / on),
                pct(oth[0] as f32 / onn),
                pct(oth[1] as f32 / onn),
                pct(oth[2] as f32 / onn),
                pct(rate(&imp, policy.accept_at(ctx)))
            );
            let on_all = own.iter().sum::<usize>().max(1) as f32;
            let imp_all = oth.iter().sum::<usize>().max(1) as f32;
            let mut line = format!("{:>4} {:7}", len, cond.name());
            for &t in &sweep {
                let oa = tgt_lone.iter().filter(|&&s| s >= t).count() as f32 / on_all;
                let fa = imp_lone.iter().filter(|&&s| s >= t).count();
                line.push_str(&format!(" | {:>5.1} {:>3}/{:<6}", oa * 100.0, fa, imp_all as usize));
            }
            sweep_lines.push(line);
        }
    }
    println!();
    println!(
        "threshold sweep (min {} ms speech to accept): owner accepted % | impostor accepts / trials",
        policy.min_alone_ms
    );
    println!("{:12}{}", "", sweep.iter().map(|t| format!(" | at {t:<15.2}")).collect::<String>());
    for l in &sweep_lines {
        println!("{l}");
    }
    println!();
    println!("impostor accepts by source (policy decision), and the highest impostor score:");
    for ((li, ci, g), (n, acc, max)) in &group_far {
        let k = format!("{}s {}", lengths[*li], conds[*ci].name());
        println!("  {k:14} {g:10} {acc:>5} of {n:>6} accepted, max score {max:.3}");
    }

    // Context: a short segment right after 3 s of the owner's own speech.
    if conds.contains(&Cond::Clean) {
        println!();
        context_sim(&set, &file, opts, &centroid, &policy, enrol)?;
    }
    Ok(())
}

/// Simulates [`Verifier::verify_segment`]: the owner speaks 3 s, then a short segment follows
/// within the gap, either the owner again or another voice.
fn context_sim(
    set: &EvalSet,
    file: &Path,
    opts: LoadOpts,
    centroid: &BTreeMap<usize, Vec<f32>>,
    policy: &Policy,
    enrol: usize,
) -> Result<(), String> {
    let e = Embedder::load_file(file, opts).map_err(|e| e.to_string())?;
    let ctx = Ctx::default();
    let ctx_n = SAMPLE_RATE as usize * 3;
    let impostor_clips: Vec<usize> = (0..set.clips.len()).collect();
    const FLOORS: [f32; 4] = [0.40, 0.45, 0.50, 0.55];
    for short_secs in [0.5f32, 0.8] {
        let sn = (short_secs * SAMPLE_RATE as f32) as usize;
        let (mut own_n, mut own_alone, mut own_ctx) = (0, 0, [0usize; 4]);
        let (mut imp_n, mut imp_alone, mut imp_ctx) = (0, 0, [0usize; 4]);
        for (&spk, c) in centroid {
            let mine = &set.speakers[spk].clips[enrol..];
            if mine.len() < 3 {
                continue;
            }
            for k in 0..mine.len().min(10) {
                let cc = &set.clips[mine[k]];
                if cc.audio.len() < ctx_n {
                    continue;
                }
                let context = &cc.audio[..ctx_n];
                let Some(ce) = e.embed_speech(context) else { continue };
                let cs = dot(&ce, c);
                let ca = quality::analyse(context);
                let context_ok = policy.decide(cs, ca.speech_ms, ctx) == Decision::Accept;
                // The owner's short reply, then someone else's.
                let own_clip = mine[(k + 1) % mine.len()];
                let mut others = Vec::new();
                for j in 0..20u64 {
                    let o = impostor_clips[(hash(spk as u64 * 31 + k as u64, j) % impostor_clips.len() as u64) as usize];
                    if set.clips[o].spk != spk && set.clips[o].audio.len() >= sn {
                        others.push(o);
                    }
                    if others.len() == 10 {
                        break;
                    }
                }
                for (is_own, clip) in std::iter::once((true, own_clip)).chain(others.into_iter().map(|o| (false, o))) {
                    let a = &set.clips[clip].audio;
                    if a.len() < sn {
                        continue;
                    }
                    let short = &a[..sn];
                    let sa = quality::analyse(short);
                    let alone_score = if sa.speech_ms >= policy.min_speech_ms {
                        e.embed_speech(short).map(|v| dot(&v, c))
                    } else {
                        None
                    };
                    let alone = match alone_score {
                        Some(s) => policy.decide(s, sa.speech_ms, ctx),
                        None => Decision::Unsure,
                    };
                    let alone_acc = alone == Decision::Accept;
                    // The joined score, when the context rule would look at it at all.
                    let joined = match alone_score {
                        Some(s) if alone == Decision::Unsure && context_ok && s >= FLOORS[0] => {
                            let mut j = context.to_vec();
                            j.extend_from_slice(short);
                            e.embed_speech(&j).map(|v| dot(&v, c))
                        }
                        _ => None,
                    };
                    let (n, a1, acc) = if is_own {
                        (&mut own_n, &mut own_alone, &mut own_ctx)
                    } else {
                        (&mut imp_n, &mut imp_alone, &mut imp_ctx)
                    };
                    *n += 1;
                    *a1 += usize::from(alone_acc);
                    for (fi, f) in FLOORS.iter().enumerate() {
                        let via = matches!((alone_score, joined), (Some(s), Some(j)) if s >= *f && j >= policy.accept);
                        acc[fi] += usize::from(alone_acc || via);
                    }
                }
            }
        }
        let p = |a: usize, n: usize| a as f32 * 100.0 / n.max(1) as f32;
        println!(
            "context, {short_secs} s reply after 3 s of the owner ({own_n} owner, {imp_n} other-voice trials): \
             alone, owner {:.1}% and other voice {:.2}% accepted",
            p(own_alone, own_n),
            p(imp_alone, imp_n),
        );
        for (fi, f) in FLOORS.iter().enumerate() {
            println!(
                "  with context, floor {f:.2}: owner {:.1}%, other voice {:.2}% ({} of {imp_n})",
                p(own_ctx[fi], own_n),
                p(imp_ctx[fi], imp_n),
                imp_ctx[fi]
            );
        }
    }
    Ok(())
}
