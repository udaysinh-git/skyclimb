//! `skyclimb-wake`: measure and install the wake-phrase spotter. Reads WAV files only; it never
//! opens a microphone or plays sound.

mod procstat;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use skyclimb_wake::model::GIGASPEECH_3M;
use skyclimb_wake::{Config, Phrase, SAMPLE_RATE, Spotter};

use procstat::mb;

const USAGE: &str = "\
skyclimb-wake: local wake-phrase spotter (sherpa-onnx keyword spotter)

USAGE:
  skyclimb-wake download-model [--dir DIR] [--from ARCHIVE] [--yes]
  skyclimb-wake bench [OPTIONS] [--realtime] [--cycles N] <INPUT>...
  skyclimb-wake eval  [OPTIONS] [--thresholds T1,T2,..] [--jobs N] [--neg DIR]... [--pos-only] [--show-fa] <DIR>
  skyclimb-wake tokens [--model DIR] <PHRASE>...

INPUT is a WAV file (any rate, mono or stereo) or silence:SECS (quiet room noise at about
-70 dBFS) or zero:SECS (digital silence).

eval expects DIR/pos/labels.tsv (file, phrase, start_ms, end_ms per line, file relative to
DIR/pos) and negatives as any *.wav under DIR/neg and each --neg DIR. Positives of each phrase
are run through a spotter for that phrase alone; negatives are joined into one stream with
0.5 s of quiet between clips.

OPTIONS:
  --model DIR          model folder (default %LOCALAPPDATA%\\skyclimb\\voice\\models\\kws-gigaspeech-3.3m-2024-01-01,
                       or SKYCLIMB_WAKE_MODEL)
  --phrase P           wake phrase; repeat for several (default \"okay sky\")
  --threshold T        keyword threshold 0..1 (default 0.15)
  --sensitivity S      0 strict .. 1 eager; sets the threshold
  --boost B            keyword boost (default 1.0)
  --trailing-blanks N  blank frames needed after the phrase (default 1)
  --paths N            active decoding paths (default 16)
  --pause-before MS    fire only when the phrase follows MS of quiet (default 0, off)
  --no-gate            feed every sample to the model
  --stock-ort          ONNX Runtime defaults instead of the lean settings
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("download-model") => download(&args[1..]),
        Some("bench") => bench(&args[1..]),
        Some("eval") => eval(&args[1..]),
        Some("tokens") => tokens(&args[1..]),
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

struct Opts {
    model: PathBuf,
    cfg: Config,
    rest: Vec<String>,
    flags: BTreeMap<String, Vec<String>>,
}

const VALUE_FLAGS: &[&str] = &[
    "--model",
    "--phrase",
    "--threshold",
    "--sensitivity",
    "--boost",
    "--trailing-blanks",
    "--paths",
    "--pause-before",
    "--thresholds",
    "--jobs",
    "--cycles",
    "--neg",
    "--dir",
    "--from",
];

fn parse(args: &[String]) -> Result<Opts, String> {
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
    let one = |k: &str| flags.get(k).and_then(|v| v.last()).cloned();
    let num = |k: &str| -> Result<Option<f32>, String> {
        one(k)
            .map(|v| v.parse::<f32>().map_err(|_| format!("{k}: not a number: {v}")))
            .transpose()
    };
    let model = one("--model")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("SKYCLIMB_WAKE_MODEL").map(PathBuf::from))
        .unwrap_or_else(|| GIGASPEECH_3M.dir());
    let mut cfg = Config::default();
    if let Some(p) = flags.get("--phrase") {
        cfg.phrases = p.iter().map(|s| Phrase::new(s)).collect();
    }
    if let Some(s) = num("--sensitivity")? {
        cfg = cfg.with_sensitivity(s);
    }
    if let Some(t) = num("--threshold")? {
        cfg.threshold = t;
    }
    if let Some(b) = num("--boost")? {
        cfg.boost = b;
    }
    if let Some(n) = num("--trailing-blanks")? {
        cfg.trailing_blanks = n as i32;
    }
    if let Some(n) = num("--paths")? {
        cfg.max_active_paths = n as i32;
    }
    if let Some(n) = num("--pause-before")? {
        cfg.pause_before_ms = n as u32;
    }
    if flags.contains_key("--no-gate") {
        cfg.gate = None;
    }
    if flags.contains_key("--stock-ort") {
        cfg.lean = false;
    }
    Ok(Opts { model, cfg, rest, flags })
}

fn download(args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    let dir = o.flags.get("--dir").and_then(|v| v.last()).map(PathBuf::from).unwrap_or(o.model);
    match o.flags.get("--from").and_then(|v| v.last()) {
        Some(a) => GIGASPEECH_3M.install_from(Path::new(a), &dir)?,
        None => GIGASPEECH_3M.download(&dir, o.flags.contains_key("--yes"))?,
    }
    println!("model ready in {}", dir.display());
    Ok(())
}

fn tokens(args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    for p in &o.rest {
        match Spotter::check_phrase(&o.model, p) {
            Ok(t) => println!("{p}\t{}", t.join(" ")),
            Err(e) => println!("{p}\terror: {e}"),
        }
    }
    Ok(())
}

/// Reads a WAV file as 16 kHz mono f32. PCM 16-bit, 24-bit, 32-bit and float 32.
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

/// Deterministic quiet-room noise, about -70 dBFS.
fn quiet(n: usize, seed: &mut u64) -> Vec<f32> {
    (0..n)
        .map(|_| {
            *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((*seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.0011
        })
        .collect()
}

fn input(spec: &str) -> Result<(String, Vec<f32>), String> {
    let secs = |s: &str| s.parse::<f32>().map_err(|_| format!("bad seconds in {spec}"));
    if let Some(s) = spec.strip_prefix("silence:") {
        let n = (secs(s)? * SAMPLE_RATE as f32) as usize;
        return Ok((spec.into(), quiet(n, &mut 7)));
    }
    if let Some(s) = spec.strip_prefix("zero:") {
        let n = (secs(s)? * SAMPLE_RATE as f32) as usize;
        return Ok((spec.into(), vec![0.0; n]));
    }
    Ok((spec.into(), read_wav(Path::new(spec))?))
}

fn print_mem(label: &str, m: procstat::Mem, base: procstat::Mem) {
    println!(
        "{label:<22} working set {:6.1} MB ({:+6.1})   private {:6.1} MB ({:+6.1})",
        mb(m.working_set),
        mb(m.working_set) - mb(base.working_set),
        mb(m.private),
        mb(m.private) - mb(base.private)
    );
}

fn bench(args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    if o.rest.is_empty() {
        return Err("bench needs at least one input".into());
    }
    let realtime = o.flags.contains_key("--realtime");
    let inputs: Vec<(String, Vec<f32>)> = o.rest.iter().map(|s| input(s)).collect::<Result<_, _>>()?;
    let phrases: Vec<&str> = o.cfg.phrases.iter().map(|p| p.text.as_str()).collect();
    println!(
        "model {}\nphrases {:?} threshold {} gate {} ort {}",
        o.model.display(),
        phrases,
        o.cfg.threshold,
        if o.cfg.gate.is_some() { "on" } else { "off" },
        if o.cfg.lean { "lean" } else { "stock" }
    );
    let base = procstat::mem();
    print_mem("before load", base, base);
    // Load and drop first, as entering and leaving Asleep would, to see what stays behind.
    let cycles: u32 = o
        .flags
        .get("--cycles")
        .and_then(|v| v.last())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for i in 0..cycles {
        let t0 = Instant::now();
        let c0 = procstat::cpu_secs();
        let sp = Spotter::new(&o.model, o.cfg.clone()).map_err(|e| e.to_string())?;
        let (wall, cpu) = (t0.elapsed().as_secs_f64() * 1000.0, (procstat::cpu_secs() - c0) * 1000.0);
        let loaded = procstat::mem();
        drop(sp);
        println!("cycle {:>3}: load {wall:5.0} ms wall {cpu:5.0} ms CPU", i + 1);
        print_mem("  loaded", loaded, base);
        print_mem("  dropped", procstat::mem(), base);
    }
    let t0 = Instant::now();
    let c0 = procstat::cpu_secs();
    let mut sp = Spotter::new(&o.model, o.cfg.clone()).map_err(|e| e.to_string())?;
    println!(
        "load {:.0} ms wall, {:.0} ms CPU",
        t0.elapsed().as_secs_f64() * 1000.0,
        (procstat::cpu_secs() - c0) * 1000.0
    );
    print_mem("loaded", procstat::mem(), base);
    for (name, audio) in &inputs {
        sp.reset();
        let secs = audio.len() as f64 / f64::from(SAMPLE_RATE);
        let chunk = (SAMPLE_RATE / 50) as usize; // 20 ms, as a capture callback delivers
        let c0 = procstat::cpu_secs();
        let t0 = Instant::now();
        let mut hits = Vec::new();
        let mut open_frames = 0u64;
        let mut frames = 0u64;
        for (i, c) in audio.chunks(chunk).enumerate() {
            if realtime {
                let due = t0 + Duration::from_millis(20 * i as u64);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
            if let Some(d) = sp.accept(c) {
                hits.push(d);
            }
            while let Some(d) = sp.poll() {
                hits.push(d);
            }
            frames += 1;
            open_frames += u64::from(sp.gate_open());
        }
        let cpu = procstat::cpu_secs() - c0;
        let wall = t0.elapsed().as_secs_f64();
        let pct = 100.0 * cpu / if realtime { wall } else { secs };
        println!(
            "\n{name}: {secs:.1} s audio, {wall:.1} s wall, CPU {:.2} s = {pct:.2}% of one core{}; gate open {:.0}% of the time",
            cpu,
            if realtime { " (real time)" } else { " per audio second" },
            100.0 * open_frames as f64 / frames.max(1) as f64
        );
        for d in &hits {
            println!(
                "  {:>8} ms  {:<14} start ~{} ms  score {:.2}",
                d.t_ms, d.phrase, d.start_ms, d.score
            );
        }
        print_mem("  after", procstat::mem(), base);
    }
    let m = procstat::mem();
    println!();
    print_mem("idle, loaded", m, base);
    println!("peak working set       {:6.1} MB", mb(m.peak_working_set));
    drop(sp);
    print_mem("after drop", procstat::mem(), base);
    Ok(())
}

struct Pos {
    file: String,
    phrase: String,
    start_ms: u64,
    end_ms: u64,
    audio: Vec<i16>,
}

fn to_i16(a: &[f32]) -> Vec<i16> {
    a.iter().map(|x| (x.clamp(-1.0, 1.0) * 32767.0) as i16).collect()
}

fn wavs_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    v.sort();
    for p in v {
        if p.is_dir() {
            wavs_under(&p, out);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav")) {
            out.push(p);
        }
    }
}

struct JobResult {
    phrase: String,
    threshold: f32,
    /// Per condition (last `_` part of the clip name): (clips, hits).
    conditions: BTreeMap<String, (usize, usize)>,
    delays: Vec<i64>,
    start_err: Vec<i64>,
    /// False accepts: (negative file, ms into it).
    fa: Vec<(String, u64)>,
}

/// The set a negative file belongs to: the folder it sits in.
fn neg_group(file: &str) -> String {
    Path::new(file)
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn condition(file: &str) -> String {
    let stem = Path::new(file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    stem.rsplit('_').next().unwrap_or("").to_string()
}

fn percentile(v: &mut [i64], p: f64) -> i64 {
    if v.is_empty() {
        return 0;
    }
    v.sort();
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn eval(args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    let dir = PathBuf::from(o.rest.first().ok_or("eval needs a folder")?);
    let pos_dir = dir.join("pos");
    let labels =
        std::fs::read_to_string(pos_dir.join("labels.tsv")).map_err(|e| format!("{}: {e}", pos_dir.join("labels.tsv").display()))?;
    let mut pos = Vec::new();
    for line in labels.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 4 {
            return Err(format!("labels.tsv: bad line: {line}"));
        }
        let audio = read_wav(&pos_dir.join(f[0]))?;
        pos.push(Pos {
            file: f[0].into(),
            phrase: f[1].into(),
            start_ms: f[2].parse().map_err(|_| format!("bad start in {line}"))?,
            end_ms: f[3].parse().map_err(|_| format!("bad end in {line}"))?,
            audio: to_i16(&audio),
        });
    }
    let mut neg_files = Vec::new();
    if !o.flags.contains_key("--pos-only") {
        wavs_under(&dir.join("neg"), &mut neg_files);
        for d in o.flags.get("--neg").into_iter().flatten() {
            wavs_under(Path::new(d), &mut neg_files);
        }
    }
    // One long stream: clip, 0.5 s quiet, clip, ...
    let mut neg: Vec<i16> = Vec::new();
    let mut neg_index: Vec<(u64, String)> = Vec::new();
    let mut seed = 11u64;
    for f in &neg_files {
        neg_index.push((neg.len() as u64, f.display().to_string()));
        neg.extend(to_i16(&read_wav(f)?));
        neg.extend(to_i16(&quiet(SAMPLE_RATE as usize / 2, &mut seed)));
    }
    let neg_hours = neg.len() as f64 / f64::from(SAMPLE_RATE) / 3600.0;
    let mut phrases: Vec<String> = match o.flags.get("--phrase") {
        Some(p) => p.clone(),
        None => pos.iter().map(|p| p.phrase.clone()).collect(),
    };
    phrases.sort();
    phrases.dedup();
    let thresholds: Vec<f32> = match o.flags.get("--thresholds").and_then(|v| v.last()) {
        Some(s) => s
            .split(',')
            .map(|t| t.trim().parse::<f32>().map_err(|_| format!("bad threshold {t}")))
            .collect::<Result<_, _>>()?,
        None => vec![o.cfg.threshold],
    };
    let jobs: usize = o
        .flags
        .get("--jobs")
        .and_then(|v| v.last())
        .and_then(|v| v.parse().ok())
        .unwrap_or(8)
        .max(1);
    println!(
        "{} positive clips, {} negative files = {:.2} h of negative audio; phrases {:?}; thresholds {:?}; gate {}; pause-before {} ms",
        pos.len(),
        neg_files.len(),
        neg_hours,
        phrases,
        thresholds,
        if o.cfg.gate.is_some() { "on" } else { "off" },
        o.cfg.pause_before_ms
    );
    // Hours of negative audio per set (folder).
    let mut group_secs: BTreeMap<String, f64> = BTreeMap::new();
    for (i, (at, f)) in neg_index.iter().enumerate() {
        let end = neg_index.get(i + 1).map_or(neg.len() as u64, |n| n.0);
        *group_secs.entry(neg_group(f)).or_default() += (end - at) as f64 / f64::from(SAMPLE_RATE);
    }
    for (g, s) in &group_secs {
        println!("  negatives {g}: {:.2} h", s / 3600.0);
    }
    let mut work: Vec<(String, f32)> = Vec::new();
    for p in &phrases {
        for t in &thresholds {
            work.push((p.clone(), *t));
        }
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..jobs.min(work.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((phrase, threshold)) = work.get(i) else { break };
                    let r = run_job(&o, phrase, *threshold, &pos, &neg, &neg_index);
                    if let Err(e) = &r {
                        eprintln!("job {phrase} @{threshold} failed: {e}");
                    } else {
                        eprintln!("done {phrase} @{threshold}");
                    }
                    results.lock().unwrap().push(r);
                }
            });
        }
    });
    let mut results: Vec<JobResult> = results.into_inner().unwrap().into_iter().flatten().collect();
    results.sort_by_key(|r| (r.phrase.clone(), (r.threshold * 1000.0) as i64));
    let groups: Vec<String> = group_secs.keys().cloned().collect();
    print!(
        "\n{:<12} {:>5} {:>5} {:>6} {:>6} {:>6} {:>5} {:>6} {:>11}",
        "phrase", "thr", "pos", "FR %", "FA", "FA/h", "d50", "d90", "start10..90"
    );
    for g in &groups {
        print!(" {:>12}", format!("FA/h {g}"));
    }
    let conds: Vec<String> = {
        let mut c: Vec<String> = results.iter().flat_map(|r| r.conditions.keys().cloned()).collect();
        c.sort();
        c.dedup();
        c
    };
    for c in &conds {
        print!(" {:>9}", format!("FR {c}"));
    }
    println!();
    for r in &mut results {
        let (n, h) = r.conditions.values().fold((0, 0), |a, v| (a.0 + v.0, a.1 + v.1));
        let fr = 100.0 * (n - h) as f64 / n.max(1) as f64;
        let (d50, d90) = (percentile(&mut r.delays, 0.5), percentile(&mut r.delays, 0.9));
        let (s10, s90) = (percentile(&mut r.start_err, 0.1), percentile(&mut r.start_err, 0.9));
        print!(
            "{:<12} {:>5.2} {:>5} {:>6.1} {:>6} {:>6.2} {:>5} {:>6} {:>11}",
            r.phrase,
            r.threshold,
            n,
            fr,
            r.fa.len(),
            r.fa.len() as f64 / neg_hours.max(1e-9),
            d50,
            d90,
            format!("{s10}..{s90}")
        );
        for g in &groups {
            let k = r.fa.iter().filter(|(f, _)| &neg_group(f) == g).count();
            print!(" {:>12.2}", k as f64 * 3600.0 / group_secs[g].max(1e-9));
        }
        for c in &conds {
            let (cn, ch) = r.conditions.get(c).copied().unwrap_or((0, 0));
            print!(" {:>9.1}", 100.0 * (cn - ch) as f64 / cn.max(1) as f64);
        }
        println!();
    }
    if o.flags.contains_key("--show-fa") {
        for r in &results {
            for (f, t) in &r.fa {
                println!("FA {} @{:.2}: {f} at {t} ms", r.phrase, r.threshold);
            }
        }
    }
    println!(
        "\nFR = missed positives; FA/h = false accepts per hour of negative audio; d50/d90 = detection time minus end of \
         phrase (ms); start10..90 = estimated minus true phrase start (ms)"
    );
    Ok(())
}

fn run_job(o: &Opts, phrase: &str, threshold: f32, pos: &[Pos], neg: &[i16], neg_index: &[(u64, String)]) -> Result<JobResult, String> {
    let mut cfg = o.cfg.clone();
    cfg.phrases = vec![Phrase::new(phrase)];
    cfg.threshold = threshold;
    let mut sp = Spotter::new(&o.model, cfg).map_err(|e| e.to_string())?;
    let mut r = JobResult {
        phrase: phrase.into(),
        threshold,
        conditions: BTreeMap::new(),
        delays: Vec::new(),
        start_err: Vec::new(),
        fa: Vec::new(),
    };
    let chunk = 320;
    for p in pos.iter().filter(|p| p.phrase == phrase) {
        sp.reset();
        let cond = r.conditions.entry(condition(&p.file)).or_default();
        cond.0 += 1;
        let mut hit = None;
        for c in p.audio.chunks(chunk) {
            let mut got = sp.accept_i16(c);
            while let Some(d) = got.take().or_else(|| sp.poll()) {
                if hit.is_none() && d.t_ms + 200 >= p.start_ms && d.t_ms <= p.end_ms + 2000 {
                    hit = Some(d);
                }
            }
        }
        if let Some(d) = hit {
            cond.1 += 1;
            r.delays.push(d.t_ms as i64 - p.end_ms as i64);
            r.start_err.push(d.start_ms as i64 - p.start_ms as i64);
        } else if std::env::var_os("SKYCLIMB_WAKE_SHOW_MISSES").is_some() {
            eprintln!("miss {phrase} @{threshold}: {}", p.file);
        }
    }
    sp.reset();
    let mut at = 0u64;
    for c in neg.chunks(chunk) {
        let mut got = sp.accept_i16(c);
        while let Some(d) = got.take().or_else(|| sp.poll()) {
            let sample = d.t_ms * 16;
            let i = neg_index.partition_point(|(s, _)| *s <= sample).saturating_sub(1);
            let (s, f) = &neg_index[i];
            r.fa.push((f.clone(), (sample - s) / 16));
        }
        at += c.len() as u64;
    }
    debug_assert_eq!(at, neg.len() as u64);
    Ok(r)
}
