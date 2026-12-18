//! `skyclimb-voice bench`: which speech backend works better for this speaker.
//!
//! The owner reads short desktop commands into the microphone (or `--wav-dir` supplies WAV files
//! with `.txt` references). Every take stays in memory. Each selected backend then runs in its
//! own child process (`bench-worker`), so its peak memory is its own, and gets the same audio fed
//! at real-time pace in 20 ms steps, so latencies are what the live pop-up would see. The release
//! gate and stop handling are the same as in the pop-up.
//!
//! Nothing is written to disk except the result file (scores and timings; transcripts only with
//! `--save-text`) and, with `--keep-audio DIR`, the takes as WAV files.
//!
//! Each transcript is scored twice: as recognised, and after the "My words" correction pass
//! (`skyclimb-vocab`) that the pop-up runs before ramble and intent. The misrecognised words of
//! each prompt are listed (expected, heard) and counted by kind: names, app names, command
//! words, function words, endings, other.
//!
//! Options of this file (they ride in the forwarded options, so `main.rs` needs no change):
//! - `--vocab FILE`: the word list (settings file, vocab.json, or "Word = heard, heard" lines);
//!   default: the words in the pop-up's settings file.
//! - `--compare`: run the local configurations side by side (Parakeet as shipped, beam search
//!   with the list as hot words, Kroko and Kroko with a Parakeet second pass when installed,
//!   shorter and longer pauses). `--configs a,b,..` picks them: shipped, hotwords, hotwords-split,
//!   kroko, kroko-second, second, pause-250, pause-500, stable-150, stable-400.
//! - `--hotwords-beam N` (default 4) and `--hotwords-score X` (forwarded) for the hot-word runs.

// The vocab crate's sources, compiled in until this crate depends on `skyclimb-vocab`
// (see crates/skyclimb-vocab/INTEGRATION.md).
pub(crate) use skyclimb_vocab as vocab;

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::app::{Ev, SttChoice};
use crate::backend::SpeechBackend;
use crate::intent::{self, Intent};
use crate::listen::Heard;
use crate::release::{Gate, ReleaseOpts, Released};
use crate::score;
use crate::stt::SAMPLE_RATE;
use crate::sys::{Key, RawConsole};
use crate::vad::Vad;

/// The default prompt list; edit `bench_prompts.txt` or pass `--prompts FILE`.
pub const DEFAULT_PROMPTS: &str = include_str!("bench_prompts.txt");

const STEP: usize = 320; // 20 ms
const LEAD_MS: usize = 300; // silence before a WAV take, like `--wav`
const TAIL_MS: usize = 1500; // silence after every take, so pauses and commits can land
const MAX_TAKE_SECS: f32 = 10.0;
const END_SILENCE_MS: u64 = 900;

pub struct BenchOpts {
    pub prompts_file: Option<PathBuf>,
    pub count: Option<usize>,
    /// (backend, Ok or the reason it is skipped)
    pub backends: Vec<(String, Result<(), String>)>,
    pub keep_audio: Option<PathBuf>,
    pub save_text: bool,
    pub wav_dir: Option<PathBuf>,
    /// Result file (default: a time-stamped file in the data directory).
    pub out: Option<PathBuf>,
    /// Options passed on to the workers (model, pause and ElevenLabs settings).
    pub forward: Vec<String>,
}

pub fn parse_prompts(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

struct Take {
    prompt: String,
    label: String,
    audio: Vec<f32>,
}

// ---------------------------------------------------------------------------------------------
// Worker: one backend, clips on stdin, one JSON line per clip on stdout.

#[derive(Default)]
struct ClipOut {
    clauses: Vec<String>,
    first_speech: Option<Instant>,
    first_words: Option<Instant>,
    /// Per release: ms from that clause's speech end.
    release_ms: Vec<f64>,
    held: Vec<String>,
    stops: usize,
    early_checked: usize,
    early_mismatch: usize,
    errors: Vec<String>,
}

impl ClipOut {
    fn released(&mut self, r: Released, now: Instant) {
        if let Some(e) = r.speech_end {
            self.release_ms.push(ms(now.saturating_duration_since(e)));
        }
        if let Some(h) = r.held {
            self.held.push(h.as_str().to_string());
        }
    }

    fn heard(&mut self, h: Heard, gate: &mut Gate) {
        let now = Instant::now();
        match h {
            Heard::SpeechStart(t) => {
                self.first_speech.get_or_insert(t);
            }
            Heard::Partial(p) => {
                if !p.is_empty() {
                    self.first_words.get_or_insert(now);
                }
            }
            Heard::Clause {
                text,
                cut,
                speech_end,
                stable_ms,
                ..
            } => {
                self.first_words.get_or_insert(now);
                self.clauses.push(text.clone());
                let offered = match intent::classify(&text) {
                    Intent::Stop => {
                        // Handled locally in the pop-up, at once.
                        self.stops += 1;
                        if let Some(e) = speech_end {
                            self.release_ms.push(ms(now.saturating_duration_since(e)));
                        }
                        return;
                    }
                    Intent::Correction(rest) => format!("Correction: {rest}"),
                    Intent::Command(t) => t,
                };
                let (released, _) = gate.offer(offered, cut, speech_end, stable_ms, now);
                for r in released {
                    self.released(r, now);
                }
            }
            Heard::Final { released, text } => {
                self.early_checked += 1;
                if !crate::eleven::same_words(&released, &text) {
                    self.early_mismatch += 1;
                }
            }
            Heard::Error(e) => {
                if !self.errors.contains(&e) {
                    self.errors.push(e);
                }
            }
        }
    }
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 10_000.0).round() / 10.0
}

/// Memory and CPU seen while clips run.
#[derive(Default)]
struct Usage {
    max_private: usize,
    /// CPU time and wall time over the part of each clip that holds the take (not the tail).
    cpu_take: Duration,
    wall_take: Duration,
    cpu_all: Duration,
    wall_all: Duration,
}

fn sample_private(u: &mut Usage) {
    if let Some(m) = crate::sys::mem_info() {
        u.max_private = u.max_private.max(m.private);
    }
}

fn run_clip(b: &mut dyn SpeechBackend, rx: &Receiver<Ev>, release: ReleaseOpts, audio: &[f32], fast: bool, u: &mut Usage) -> ClipOut {
    let mut out = ClipOut::default();
    let mut gate = Gate::new(release);
    if let Err(e) = b.start() {
        out.errors.push(e);
        return out;
    }
    let drain = |b: &mut dyn SpeechBackend, out: &mut ClipOut, gate: &mut Gate| {
        while let Ok(ev) = rx.try_recv() {
            if let Ev::Backend(m) = ev {
                for h in b.on_message(m) {
                    out.heard(h, gate);
                }
            }
        }
    };
    let mut feed = audio.to_vec();
    feed.extend(std::iter::repeat_n(0.0, TAIL_MS * SAMPLE_RATE as usize / 1000));
    let take_steps = audio.len().div_ceil(STEP);
    let start = Instant::now();
    let cpu0 = crate::sys::cpu_time().unwrap_or_default();
    for (i, chunk) in feed.chunks(STEP).enumerate() {
        let due = start + Duration::from_millis(20 * (i as u64 + 1));
        let now = Instant::now();
        if due > now && !fast {
            std::thread::sleep(due - now);
        }
        if i == take_steps {
            u.cpu_take += crate::sys::cpu_time().unwrap_or_default().saturating_sub(cpu0);
            u.wall_take += start.elapsed();
        }
        if i % 5 == 0 {
            sample_private(u);
        }
        for h in b.push(chunk, Instant::now()) {
            out.heard(h, &mut gate);
        }
        drain(b, &mut out, &mut gate);
        let now = Instant::now();
        for r in gate.tick(b.silence_ms(), b.speaking(), now) {
            out.released(r, now);
        }
    }
    for h in b.stop() {
        out.heard(h, &mut gate);
    }
    let until = Instant::now() + Duration::from_secs(4);
    while b.pending() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
        drain(b, &mut out, &mut gate);
    }
    drain(b, &mut out, &mut gate);
    let now = Instant::now();
    for r in gate.flush(now) {
        out.released(r, now);
    }
    u.cpu_all += crate::sys::cpu_time().unwrap_or_default().saturating_sub(cpu0);
    u.wall_all += start.elapsed();
    sample_private(u);
    out
}

fn mb(b: usize) -> f64 {
    (b as f64 / 1_048_576.0 * 10.0).round() / 10.0
}

fn private_mb() -> Option<f64> {
    crate::sys::mem_info().map(|m| mb(m.private))
}

/// `bench-worker`: reads clips (u32 sample count, then i16 samples, little-endian; count
/// u32::MAX ends) from stdin and prints a JSON line per clip, then a summary line.
pub fn worker(stt: SttChoice, release: ReleaseOpts, fast: bool) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let before = private_mb();
    let t = Instant::now();
    let mut b = crate::app::make_backend(&stt, tx.clone())?;
    let load_ms = ms(t.elapsed());
    let loaded = crate::sys::mem_info().unwrap_or_default();
    let name = b.name();
    let mut usage = Usage::default();
    // Idle listening: two seconds of silence through the whole path.
    let _ = run_clip(b.as_mut(), &rx, release, &[], true, &mut Usage::default());
    let idle = private_mb();
    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    let mut i = 0usize;
    loop {
        let mut n = [0u8; 4];
        if stdin.read_exact(&mut n).is_err() {
            break;
        }
        let n = u32::from_le_bytes(n);
        if n == u32::MAX {
            break;
        }
        let mut raw = vec![0u8; n as usize * 2];
        stdin.read_exact(&mut raw).map_err(|e| e.to_string())?;
        let audio: Vec<f32> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)
            .collect();
        drop(raw);
        let o = run_clip(b.as_mut(), &rx, release, &audio, fast, &mut usage);
        let first = match (o.first_speech, o.first_words) {
            (Some(s), Some(w)) => Some(ms(w.saturating_duration_since(s))),
            _ => None,
        };
        let line = json!({
            "i": i,
            "clauses": o.clauses,
            "first_words_ms": first,
            "release_ms": o.release_ms,
            "held": o.held,
            "stops": o.stops,
            "early_checked": o.early_checked,
            "early_mismatch": o.early_mismatch,
            "errors": o.errors,
        });
        writeln!(stdout, "{line}").map_err(|e| e.to_string())?;
        stdout.flush().map_err(|e| e.to_string())?;
        i += 1;
    }
    // Let a closing socket finish before measuring.
    std::thread::sleep(Duration::from_millis(200));
    let end = crate::sys::mem_info().unwrap_or_default();
    let idle_after = private_mb();
    // Unload (what an idle timeout would do) and reload.
    drop(b);
    std::thread::sleep(Duration::from_millis(300));
    let unloaded = private_mb();
    let t = Instant::now();
    let b2 = crate::app::make_backend(&stt, tx.clone())?;
    let reload_ms = ms(t.elapsed());
    let reloaded = private_mb();
    drop(b2);
    let pct = |c: Duration, w: Duration| (c.as_secs_f64() / w.as_secs_f64().max(1e-9) * 1000.0).round() / 10.0;
    writeln!(
        stdout,
        "{}",
        json!({
            "done": true, "backend": name, "load_ms": load_ms,
            "peak_mb": mb(end.peak_working_set),
            "mem": {
                "private_before_load_mb": before,
                "private_loaded_mb": mb(loaded.private),
                "private_idle_listening_mb": idle,
                "private_max_running_mb": mb(usage.max_private),
                "private_after_run_mb": idle_after,
                "peak_private_incl_load_mb": mb(end.peak_private),
                "peak_working_set_mb": mb(end.peak_working_set),
                "working_set_end_mb": mb(end.working_set),
                "private_unloaded_mb": unloaded,
                "reload_ms": reload_ms,
                "private_reloaded_mb": reloaded,
            },
            "cpu_take_percent": if fast { None } else { Some(pct(usage.cpu_take, usage.wall_take)) },
            "cpu_all_percent": if fast { None } else { Some(pct(usage.cpu_all, usage.wall_all)) },
            "fast": fast,
        })
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Parent: takes, workers, scoring, report.

#[derive(Clone, Default)]
struct Res {
    clauses: Vec<String>,
    first_words_ms: Option<f64>,
    release_ms: Vec<f64>,
    held: Vec<String>,
    stops: usize,
    early_checked: usize,
    early_mismatch: usize,
    errors: Vec<String>,
}

struct BackendRun {
    name: String,
    results: Vec<Res>,
    peak_mb: Option<f64>,
    load_ms: Option<f64>,
    /// The worker's closing line (memory, CPU).
    summary: Value,
    failed: Option<String>,
}

fn f64s(v: &Value) -> Vec<f64> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

fn run_worker(label: &str, backend: &str, forward: &[String], takes: &[Take]) -> BackendRun {
    let mut run = BackendRun {
        name: label.to_string(),
        results: vec![Res::default(); takes.len()],
        peak_mb: None,
        load_ms: None,
        summary: Value::Null,
        failed: None,
    };
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            run.failed = Some(e.to_string());
            return run;
        }
    };
    let child = Command::new(exe)
        .arg("bench-worker")
        .args(forward)
        .args(["--stt", backend])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            run.failed = Some(format!("cannot start worker: {e}"));
            return run;
        }
    };
    // Audio goes over the pipe from a writer thread; stdout is read here meanwhile.
    let mut stdin = child.stdin.take().expect("stdin");
    let clips: Vec<Vec<u8>> = takes
        .iter()
        .map(|t| {
            let mut v = Vec::with_capacity(4 + t.audio.len() * 2);
            v.extend((t.audio.len() as u32).to_le_bytes());
            for s in &t.audio {
                v.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
            }
            v
        })
        .collect();
    let writer = std::thread::spawn(move || {
        for c in clips {
            if stdin.write_all(&c).is_err() {
                return;
            }
        }
        let _ = stdin.write_all(&u32::MAX.to_le_bytes());
    });
    let mut stderr = child.stderr.take().expect("stderr");
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let stdout = child.stdout.take().expect("stdout");
    let total: f64 = takes.iter().map(|t| t.audio.len() as f64 / 16000.0 + TAIL_MS as f64 / 1000.0).sum();
    let pace = if forward.iter().any(|a| a == "--fast") {
        "as fast as it decodes"
    } else {
        "in real time"
    };
    eprint!("  {label}: about {total:.0} s of audio {pace} ");
    let mut done = 0;
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v.get("done").is_some() {
            run.peak_mb = v["peak_mb"].as_f64();
            run.load_ms = v["load_ms"].as_f64();
            run.summary = v.clone();
            continue;
        }
        let Some(i) = v["i"].as_u64().map(|i| i as usize) else { continue };
        if i < run.results.len() {
            run.results[i] = Res {
                clauses: strings(&v["clauses"]),
                first_words_ms: v["first_words_ms"].as_f64(),
                release_ms: f64s(&v["release_ms"]),
                held: strings(&v["held"]),
                stops: v["stops"].as_u64().unwrap_or(0) as usize,
                early_checked: v["early_checked"].as_u64().unwrap_or(0) as usize,
                early_mismatch: v["early_mismatch"].as_u64().unwrap_or(0) as usize,
                errors: strings(&v["errors"]),
            };
        }
        done += 1;
        eprint!(".");
        let _ = std::io::stderr().flush();
    }
    eprintln!(" {done}/{}", takes.len());
    let _ = writer.join();
    let status = child.wait();
    let err = err_reader.join().unwrap_or_default();
    if done < takes.len() {
        let why = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("worker stopped early");
        run.failed = Some(format!(
            "{why} ({})",
            status.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string())
        ));
    }
    run
}

fn level_bar(db: f32) -> String {
    let cells = 24usize;
    let filled = (((db + 60.0) / 60.0).clamp(0.0, 1.0) * cells as f32).round() as usize;
    format!("{}{}", "#".repeat(filled), ".".repeat(cells - filled))
}

fn rms_db(s: &[f32]) -> f32 {
    if s.is_empty() {
        return -90.0;
    }
    let e = s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32;
    10.0 * (e + 1e-12).log10()
}

fn status_line(s: &str) {
    eprint!("\r{s:<78}");
    let _ = std::io::stderr().flush();
}

enum TakeEnd {
    Got(Vec<f32>),
    Redo,
    Quit,
}

/// Records one take: until a pause after speech, Enter, or the 10 s cap. `r` starts over.
fn record(console: &RawConsole, rx: &Receiver<Ev>) -> TakeEnd {
    while rx.try_recv().is_ok() {}
    let mut take: Vec<f32> = Vec::new();
    let mut vad = Vad::new();
    let mut heard = false;
    let mut db = -90.0f32;
    loop {
        while let Ok(ev) = rx.try_recv() {
            if let Ev::Audio(s, _) = ev {
                vad.push(&s);
                db = rms_db(&s).max(db - 3.0);
                take.extend_from_slice(&s);
            }
        }
        heard |= vad.speaking();
        let secs = take.len() as f32 / SAMPLE_RATE as f32;
        status_line(&format!(
            "  REC [{}] {:>4.0} dB {} {:>4.1} s   Enter: done, r: redo",
            level_bar(db),
            db,
            if vad.speaking() { "speech" } else { "      " },
            secs
        ));
        match console.key(Duration::from_millis(30)) {
            Some(Key::Enter) => break,
            Some(Key::Char('r')) => {
                eprintln!();
                return TakeEnd::Redo;
            }
            Some(Key::Esc) | Some(Key::Char('q')) => {
                eprintln!();
                return TakeEnd::Quit;
            }
            _ => {}
        }
        if heard && vad.silence_ms().unwrap_or(0) >= END_SILENCE_MS {
            break;
        }
        if secs >= MAX_TAKE_SECS {
            eprint!("\n  10 s limit reached");
            break;
        }
    }
    eprintln!();
    if !heard {
        eprintln!("  No speech detected. Check the level meter moves when you talk, then try again.");
        return TakeEnd::Redo;
    }
    TakeEnd::Got(take)
}

/// Waits for a key while showing the input level.
fn wait_key(console: &RawConsole, rx: &Receiver<Ev>, hint: &str) -> Key {
    let mut db = -90.0f32;
    loop {
        while let Ok(ev) = rx.try_recv() {
            if let Ev::Audio(s, _) = ev {
                db = rms_db(&s).max(db - 3.0);
            }
        }
        status_line(&format!("  mic [{}] {:>4.0} dB   {hint}", level_bar(db), db));
        if let Some(k) = console.key(Duration::from_millis(40)) {
            eprintln!();
            return k;
        }
    }
}

fn record_takes(prompts: &[String]) -> Result<Vec<Take>, String> {
    let console = RawConsole::new()?;
    let (tx, rx): (Sender<Ev>, Receiver<Ev>) = mpsc::channel();
    let cap = crate::audio::start(tx, &crate::settings::MicChoice::Default, 0)?;
    eprintln!("Microphone: {} ({} Hz, {} ch)", cap.device, cap.native_rate, cap.channels);
    let mut takes = Vec::new();
    'prompts: for (i, p) in prompts.iter().enumerate() {
        eprintln!("\n[{}/{}]  Say:  {p}", i + 1, prompts.len());
        loop {
            match wait_key(&console, &rx, "Enter or Space: record, s: skip, q: finish") {
                Key::Char('s') => continue 'prompts,
                Key::Char('q') | Key::Esc => break 'prompts,
                Key::Enter | Key::Char(' ') => {}
                _ => continue,
            }
            match record(&console, &rx) {
                TakeEnd::Quit => break 'prompts,
                TakeEnd::Redo => continue,
                TakeEnd::Got(audio) => {
                    let secs = audio.len() as f32 / SAMPLE_RATE as f32;
                    match wait_key(&console, &rx, &format!("got {secs:.1} s. Enter: keep, r: redo, q: keep and finish")) {
                        Key::Char('r') => continue,
                        Key::Char('q') | Key::Esc => {
                            takes.push(Take {
                                prompt: p.clone(),
                                label: format!("{}", i + 1),
                                audio,
                            });
                            break 'prompts;
                        }
                        _ => {
                            takes.push(Take {
                                prompt: p.clone(),
                                label: format!("{}", i + 1),
                                audio,
                            });
                            continue 'prompts;
                        }
                    }
                }
            }
        }
    }
    drop(cap);
    Ok(takes)
}

fn wav_takes(dir: &Path, count: Option<usize>) -> Result<Vec<Take>, String> {
    let mut wavs: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav")) && p.with_extension("txt").is_file())
        .collect();
    wavs.sort();
    if let Some(n) = count {
        wavs.truncate(n);
    }
    if wavs.is_empty() {
        return Err(format!("no WAV files with a .txt reference next to them in {}", dir.display()));
    }
    let mut takes = Vec::new();
    for w in wavs {
        let prompt = std::fs::read_to_string(w.with_extension("txt")).map_err(|e| e.to_string())?;
        let mut audio = vec![0.0f32; LEAD_MS * SAMPLE_RATE as usize / 1000];
        audio.extend(crate::eval::load_wav_16k(&w)?);
        takes.push(Take {
            prompt: prompt.split_whitespace().collect::<Vec<_>>().join(" "),
            label: w.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            audio,
        });
    }
    Ok(takes)
}

fn write_wav(path: &Path, audio: &[f32]) -> std::io::Result<()> {
    let data = (audio.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + data as usize);
    v.extend(b"RIFF");
    v.extend((36 + data).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(SAMPLE_RATE.to_le_bytes());
    v.extend((SAMPLE_RATE * 2).to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(data.to_le_bytes());
    for s in audio {
        v.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, v)
}

/// UTC timestamp for file names: 20261218-043122Z.
fn stamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}Z", tod / 3600, tod % 3600 / 60, tod % 60)
}

fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn fmt_ms(v: Option<f64>) -> String {
    v.map_or("-".into(), |x| format!("{x:.0}"))
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut t: String = s.chars().take(n - 1).collect();
    t.push('~');
    t
}

/// Scores per clip group: the label up to the first '_' ("cv_03" is in group "cv").
fn groups(takes: &[Take], scored: &[Scored]) -> Value {
    let mut m = serde_json::Map::new();
    if !takes.iter().all(|t| t.label.contains('_')) {
        return Value::Object(m);
    }
    let mut names: Vec<String> = takes.iter().map(|t| t.label.split('_').next().unwrap_or("").to_string()).collect();
    names.sort();
    names.dedup();
    if names.len() < 2 {
        return Value::Object(m);
    }
    for g in names {
        let pick: Vec<&Scored> = takes
            .iter()
            .zip(scored)
            .filter(|(t, _)| t.label.split('_').next() == Some(g.as_str()))
            .map(|(_, s)| s)
            .collect();
        let (e, w) = pick.iter().fold((0, 0), |(e, w), x| (e + x.errors, w + x.words));
        m.insert(
            g,
            json!({
                "takes": pick.len(),
                "wer_percent": (1000.0 * e as f64 / w.max(1) as f64).round() / 10.0,
                "exact": pick.iter().filter(|x| x.exact).count(),
                "critical_errors": pick.iter().map(|x| x.critical.len()).sum::<usize>(),
            }),
        );
    }
    Value::Object(m)
}

struct Scored {
    errors: usize,
    words: usize,
    exact: bool,
    critical: Vec<String>,
    marked: String,
    transcript: String,
    first_ms: Option<f64>,
    release_ms: Option<f64>,
    gate: String,
}

fn score_one(prompt: &str, r: &Res) -> Scored {
    let reference = score::normalise(prompt);
    let transcript = r.clauses.join(" ");
    let hyp = score::normalise(&transcript);
    let (errors, words) = score::wer(&reference, &hyp);
    let exact = score::exact(&reference, &hyp);
    let mut gate = match r.clauses.len() {
        0 => "nothing".to_string(),
        1 => "1 clause".to_string(),
        n => format!("split {n}"),
    };
    if r.stops > 0 {
        gate.push_str(", stop");
    }
    if !r.held.is_empty() {
        let mut h = r.held.clone();
        h.dedup();
        gate.push_str(&format!(", held {}", h.join("+")));
    }
    Scored {
        errors,
        words,
        exact,
        critical: score::critical_failures(&reference, &hyp),
        marked: if exact {
            format!("= {}", hyp.join(" "))
        } else {
            score::marked(&reference, &hyp)
        },
        transcript,
        first_ms: r.first_words_ms,
        release_ms: r.release_ms.last().copied(),
        gate,
    }
}

// ---------------------------------------------------------------------------------------------
// My words, local configurations, misrecognised words.

/// This file's options, taken out of the forwarded list.
struct Extra {
    vocab_file: Option<PathBuf>,
    configs: Vec<String>,
    beam: String,
}

const DEFAULT_CONFIGS: &[&str] = &["shipped", "hotwords", "kroko", "kroko-second", "pause-250", "pause-500"];

fn take_opt(forward: &mut Vec<String>, key: &str) -> Option<String> {
    let i = forward.iter().position(|a| a == key)?;
    let v = forward.get(i + 1).cloned();
    let end = (i + 2).min(forward.len());
    forward.drain(i..end);
    v
}

fn take_extra(forward: &mut Vec<String>) -> Extra {
    let vocab_file = take_opt(forward, "--vocab").map(PathBuf::from);
    let mut configs: Vec<String> = take_opt(forward, "--configs")
        .map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let beam = take_opt(forward, "--hotwords-beam").unwrap_or_else(|| "4".into());
    if let Some(i) = forward.iter().position(|a| a == "--compare") {
        forward.remove(i);
        if configs.is_empty() {
            configs = DEFAULT_CONFIGS.iter().map(|s| s.to_string()).collect();
        }
    }
    Extra { vocab_file, configs, beam }
}

/// The word list: `--vocab FILE`, else the words in the pop-up's settings file.
fn load_words(file: Option<&Path>) -> Result<(Vec<vocab::Word>, String), String> {
    match file {
        Some(f) => Ok((vocab::load_file(f)?, f.display().to_string())),
        None => {
            let s = skyclimb_ui::Settings::load(&skyclimb_ui::settings::default_path()).0;
            let words = s
                .words
                .iter()
                .map(|w| vocab::Word::from_parts(&w.word, &w.sounds_like, w.auto))
                .collect();
            Ok((words, "the pop-up's settings".into()))
        }
    }
}

/// A local configuration to compare: a label and the options it adds.
struct Config {
    label: String,
    args: Vec<String>,
}

/// The named configurations that can run here, and the ones skipped with the reason.
fn resolve_configs(names: &[String], hot_lines: usize, hot_file: &Path, beam: &str) -> (Vec<Config>, Vec<(String, String)>) {
    let parakeet = crate::model::SpeechModel::Parakeet.spec().dir();
    let kroko = crate::model::SpeechModel::Kroko.spec().dir();
    let installed = |d: &Path| crate::stt::ModelFiles::find(d).is_ok();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let (mut ok, mut skipped) = (Vec::new(), Vec::new());
    for n in names {
        let r: Result<Vec<String>, String> = match n.as_str() {
            "shipped" => Ok(Vec::new()),
            "hotwords" if hot_lines == 0 => Err("the word list is empty".into()),
            "hotwords" => Ok(s(&["--beam", beam, "--hotwords", &hot_file.to_string_lossy()])),
            "kroko" if !installed(&kroko) => Err(format!("Kroko is not installed in {}", kroko.display())),
            "kroko" => Ok(s(&["--speech-model", "kroko"])),
            "kroko-second" if !installed(&kroko) || !installed(&parakeet) => Err("needs Kroko and Parakeet installed".into()),
            "kroko-second" => Ok(s(&["--speech-model", "kroko", "--second-pass", &parakeet.to_string_lossy()])),
            // Parakeet already decodes each clause whole; a second pass re-decodes it once more.
            "second" if !installed(&parakeet) => Err("Parakeet is not installed".into()),
            "second" => Ok(s(&["--second-pass", &parakeet.to_string_lossy()])),
            "pause-250" => Ok(s(&["--pause-ms", "250"])),
            "pause-500" => Ok(s(&["--pause-ms", "500"])),
            "stable-150" => Ok(s(&["--stable-ms", "150"])),
            "stable-400" => Ok(s(&["--stable-ms", "400"])),
            other => Err(format!("unknown configuration '{other}'")),
        };
        match r {
            Ok(args) => ok.push(Config { label: n.clone(), args }),
            Err(why) => skipped.push((n.clone(), why)),
        }
    }
    (ok, skipped)
}

/// Words that carry no command: errors on them rarely matter.
const FUNCTION_WORDS: &[&str] = &[
    "a", "an", "the", "to", "of", "in", "on", "at", "for", "and", "or", "is", "it", "this", "that", "me", "my", "i", "you", "your", "can",
    "please", "so", "um", "uh", "like", "with", "from", "by", "be", "are", "was", "do", "not", "no", "yes", "okay", "ok", "how", "what",
    "now", "then", "as", "if", "just", "will", "am", "its", "there", "here", "some", "all",
];

/// App names as the scorer writes them (one word, lower case).
const APP_WORDS: &[&str] = &[
    "chrome",
    "edge",
    "firefox",
    "notepad",
    "word",
    "excel",
    "powerpoint",
    "outlook",
    "teams",
    "spotify",
    "whatsapp",
    "slack",
    "settings",
    "calculator",
    "explorer",
    "vs",
    "code",
    "vscode",
    "terminal",
    "paint",
    "photos",
    "youtube",
    "gmail",
    "discord",
    "telegram",
    "onenote",
    "github",
    "bluetooth",
    "notion",
    "figma",
    "zoom",
    "pdf",
];

/// One misrecognised word: what was said, what came out (empty when dropped or when the word
/// was extra), and its kind.
#[derive(Clone, Debug, PartialEq)]
struct Misheard {
    expected: String,
    heard: String,
    kind: &'static str,
}

const KINDS: &[&str] = &["names", "app names", "command words", "function words", "endings", "other"];

/// Same word with a different ending ("song" / "songs", "minimise" / "minimised").
fn ending_only(a: &str, b: &str) -> bool {
    let common = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    common >= 3 && a.len() - common <= 3 && b.len() - common <= 3 && a != b
}

fn kind_of(expected: &str, heard: Option<&str>, names: &HashSet<String>, apps: &HashSet<String>) -> &'static str {
    if names.contains(expected) {
        "names"
    } else if apps.contains(expected) || APP_WORDS.contains(&expected) {
        "app names"
    } else if heard.is_some_and(|h| ending_only(expected, h)) {
        "endings"
    } else if FUNCTION_WORDS.contains(&expected) {
        "function words"
    } else if vocab::is_command_word(expected) {
        "command words"
    } else {
        "other"
    }
}

/// Names in a prompt: entries of the list that are not apps, and words written with a capital
/// after the first word that are not app names.
fn names_in(prompt: &str, words: &[vocab::Word]) -> (HashSet<String>, HashSet<String>) {
    let mut names = HashSet::new();
    let mut apps = HashSet::new();
    for w in words {
        let set = if w.kind == vocab::Kind::App { &mut apps } else { &mut names };
        set.insert(vocab::words::letters(&w.word));
        for part in w.word.split_whitespace() {
            set.insert(vocab::words::letters(part));
        }
    }
    for w in prompt.split_whitespace().skip(1) {
        if w.chars().next().is_some_and(char::is_uppercase) {
            for n in score::normalise(w) {
                if !APP_WORDS.contains(&n.as_str()) && !apps.contains(&n) {
                    names.insert(n);
                }
            }
        }
    }
    (names, apps)
}

/// The misrecognised words of one take.
fn misheard(prompt: &str, hyp: &str, words: &[vocab::Word]) -> Vec<Misheard> {
    let (names, apps) = names_in(prompt, words);
    let mut out: Vec<Misheard> = Vec::new();
    for op in score::align(&score::normalise(prompt), &score::normalise(hyp)) {
        let m = match op {
            score::Op::Same(_) => continue,
            score::Op::Sub(r, h) => Misheard {
                kind: kind_of(&r, Some(&h), &names, &apps),
                expected: r,
                heard: h,
            },
            score::Op::Del(r) => Misheard {
                kind: kind_of(&r, None, &names, &apps),
                expected: r,
                heard: String::new(),
            },
            score::Op::Ins(h) => {
                // A word split in two ("udaysinh" -> "uday singh") leaves an extra word next to
                // the substitution; it counts with it.
                let kind = match out.last() {
                    Some(prev) if !prev.expected.is_empty() && matches!(prev.kind, "names" | "app names") => prev.kind,
                    _ if FUNCTION_WORDS.contains(&h.as_str()) => "function words",
                    _ => "other",
                };
                Misheard {
                    expected: String::new(),
                    heard: h,
                    kind,
                }
            }
        };
        out.push(m);
    }
    // The extra word may also come first ("uday" extra, "udaysinh" -> "singh").
    for i in (0..out.len().saturating_sub(1)).rev() {
        let next = &out[i + 1];
        if out[i].expected.is_empty() && !next.expected.is_empty() && !next.heard.is_empty() && matches!(next.kind, "names" | "app names") {
            out[i].kind = next.kind;
        }
    }
    out
}

fn misheard_line(m: &[Misheard]) -> String {
    m.iter()
        .map(|x| match (x.expected.is_empty(), x.heard.is_empty()) {
            (false, false) => format!("{} -> {}", x.expected, x.heard),
            (false, true) => format!("{} -> (dropped)", x.expected),
            _ => format!("(extra) {}", x.heard),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn count_kinds(all: &[Vec<Misheard>]) -> Vec<usize> {
    KINDS
        .iter()
        .map(|k| all.iter().flatten().filter(|m| m.kind == *k).count())
        .collect()
}

/// The clauses after the correction pass.
fn corrected(r: &Res, lex: &vocab::Lexicon) -> Res {
    let mut c = r.clone();
    c.clauses = r.clauses.iter().map(|t| vocab::correct(t, lex).text).collect();
    c
}

pub fn run(mut o: BenchOpts) -> Result<(), String> {
    let extra = take_extra(&mut o.forward);
    let (words, words_from) = load_words(extra.vocab_file.as_deref())?;
    let lex = vocab::Lexicon::new(&words);
    let mut usable: Vec<String> = Vec::new();
    for (b, ok) in &o.backends {
        match ok {
            Ok(()) => usable.push(b.clone()),
            Err(why) => eprintln!("Skipping {b}: {why}"),
        }
    }
    if usable.is_empty() {
        return Err("no usable backend".into());
    }
    let (takes, source) = match &o.wav_dir {
        Some(dir) => (wav_takes(dir, o.count)?, "wav-dir"),
        None => {
            let text = match &o.prompts_file {
                Some(f) => std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?,
                None => DEFAULT_PROMPTS.to_string(),
            };
            let mut prompts = parse_prompts(&text);
            if let Some(n) = o.count {
                prompts.truncate(n);
            }
            if prompts.is_empty() {
                return Err("no prompts".into());
            }
            eprintln!(
                "skyclimb-voice bench: {} prompts, backends: {}.\nRead each prompt aloud in your normal voice after pressing Enter. Recording stops at a pause\n(or Enter, or after 10 s). Takes are kept in memory only{}.",
                prompts.len(),
                usable.join(", "),
                match &o.keep_audio {
                    Some(d) => format!(" and saved to {} as WAV", d.display()),
                    None => "; nothing of your voice is written to disk".into(),
                }
            );
            (record_takes(&prompts)?, "mic")
        }
    };
    if takes.is_empty() {
        return Err("no takes recorded".into());
    }
    if let (Some(dir), "mic") = (&o.keep_audio, source) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for t in &takes {
            let base = dir.join(format!("take{:02}", t.label.parse::<u32>().unwrap_or(0)));
            write_wav(&base.with_extension("wav"), &t.audio).map_err(|e| e.to_string())?;
            std::fs::write(base.with_extension("txt"), &t.prompt).map_err(|e| e.to_string())?;
        }
        eprintln!(
            "Saved {} takes to {} (re-run them with --wav-dir {}).",
            takes.len(),
            dir.display(),
            dir.display()
        );
    }

    // What runs: each backend as given, or the local configurations side by side.
    let hot_file = std::env::temp_dir().join(format!("skyclimb-bench-hotwords-{}.txt", std::process::id()));
    let hot_lines = vocab::hotword_lines(&words, 200);
    let mut jobs: Vec<(String, String, Vec<String>)> = Vec::new();
    if extra.configs.is_empty() {
        for b in &usable {
            jobs.push((b.clone(), b.clone(), o.forward.clone()));
        }
    } else {
        if !usable.iter().any(|b| b == "local") {
            return Err("--compare needs the local backend (--stt local)".into());
        }
        if !hot_lines.is_empty() {
            std::fs::write(&hot_file, hot_lines.join("\n")).map_err(|e| format!("{}: {e}", hot_file.display()))?;
        }
        let (configs, skipped) = resolve_configs(&extra.configs, hot_lines.len(), &hot_file, &extra.beam);
        for (n, why) in skipped {
            eprintln!("Skipping configuration {n}: {why}");
        }
        for c in configs {
            let mut args = c.args;
            args.extend(o.forward.iter().cloned());
            jobs.push((c.label, "local".into(), args));
        }
    }
    eprintln!(
        "\nMy words: {} entries from {words_from}{}.",
        lex.len(),
        if hot_lines.is_empty() {
            String::new()
        } else {
            format!(", {} hot-word lines", hot_lines.len())
        }
    );
    eprintln!("Running {} on the same {} takes:", jobs.len(), takes.len());
    let runs: Vec<BackendRun> = jobs.iter().map(|(label, b, args)| run_worker(label, b, args, &takes)).collect();
    let _ = std::fs::remove_file(&hot_file);
    for r in &runs {
        if let Some(f) = &r.failed {
            eprintln!("  {} failed: {f}", r.name);
        }
    }

    // Per-prompt table.
    let scored: Vec<Vec<Scored>> = runs
        .iter()
        .map(|r| takes.iter().zip(&r.results).map(|(t, res)| score_one(&t.prompt, res)).collect())
        .collect();
    // The same after the My words pass.
    let scored_on: Vec<Vec<Scored>> = runs
        .iter()
        .map(|r| {
            takes
                .iter()
                .zip(&r.results)
                .map(|(t, res)| score_one(&t.prompt, &corrected(res, &lex)))
                .collect()
        })
        .collect();
    let miss_off: Vec<Vec<Vec<Misheard>>> = scored
        .iter()
        .map(|s| {
            takes
                .iter()
                .zip(s)
                .map(|(t, x)| misheard(&t.prompt, &x.transcript, &words))
                .collect()
        })
        .collect();
    let miss_on: Vec<Vec<Vec<Misheard>>> = scored_on
        .iter()
        .map(|s| {
            takes
                .iter()
                .zip(s)
                .map(|(t, x)| misheard(&t.prompt, &x.transcript, &words))
                .collect()
        })
        .collect();
    let name_w = runs.iter().map(|r| r.name.len()).max().unwrap_or(5).max(8);
    let text_w = 54;
    println!(
        "\nPer prompt ([x] wrong or extra word, (-x) missing word, = exact; first = speech start to first words, release = speech end to clause released)\n"
    );
    for (i, t) in takes.iter().enumerate() {
        println!("{:>3}  {:<name_w$}  {}", t.label, "expected", t.prompt);
        for (r, s) in runs.iter().zip(&scored) {
            let s = &s[i];
            println!(
                "     {:<name_w$}  {:<text_w$} first {:>5} ms  release {:>5} ms  {}",
                r.name,
                truncate(&s.marked, text_w),
                fmt_ms(s.first_ms),
                fmt_ms(s.release_ms),
                s.gate
            );
            if !s.critical.is_empty() {
                println!("     {:<name_w$}  ! critical: {}", "", s.critical.join("; "));
            }
            if let Some(e) = r.results[i].errors.first() {
                println!("     {:<name_w$}  ! {}", "", truncate(e, 90));
            }
        }
        for (k, r) in runs.iter().enumerate() {
            let (off, on) = (&miss_off[k][i], &miss_on[k][i]);
            if !off.is_empty() {
                println!("     {:<name_w$}  misheard: {}", r.name, misheard_line(off));
            }
            if scored_on[k][i].transcript != scored[k][i].transcript {
                println!(
                    "     {:<name_w$}  my words: {}{}",
                    r.name,
                    truncate(&scored_on[k][i].marked, text_w),
                    if on.is_empty() {
                        "  (all right now)".to_string()
                    } else {
                        format!("  still: {}", misheard_line(on))
                    }
                );
            }
        }
    }

    // Summary.
    struct Sum {
        wer: f64,
        exact: usize,
        critical: usize,
        critical_prompts: Vec<String>,
        first: Vec<f64>,
        release: Vec<f64>,
        split: usize,
        held: usize,
        early: (usize, usize),
    }
    let sums: Vec<Sum> = scored
        .iter()
        .zip(&runs)
        .map(|(s, r)| {
            let (e, w) = s.iter().fold((0, 0), |(e, w), x| (e + x.errors, w + x.words));
            Sum {
                wer: 100.0 * e as f64 / w.max(1) as f64,
                exact: s.iter().filter(|x| x.exact).count(),
                critical: s.iter().map(|x| x.critical.len()).sum(),
                critical_prompts: s
                    .iter()
                    .zip(&takes)
                    .filter(|(x, _)| !x.critical.is_empty())
                    .map(|(_, t)| t.label.clone())
                    .collect(),
                first: s.iter().filter_map(|x| x.first_ms).collect(),
                release: s.iter().filter_map(|x| x.release_ms).collect(),
                split: r.results.iter().filter(|x| x.clauses.len() > 1).count(),
                held: r.results.iter().filter(|x| !x.held.is_empty()).count(),
                early: r
                    .results
                    .iter()
                    .fold((0, 0), |(c, m), x| (c + x.early_checked, m + x.early_mismatch)),
            }
        })
        .collect();
    let n = takes.len();
    let col = 18;
    println!("\nSummary over {n} takes\n");
    print!("{:<34}", "");
    for r in &runs {
        print!("{:>col$}", r.name);
    }
    println!();
    let row = |label: &str, f: &dyn Fn(usize) -> String| {
        print!("{label:<38}");
        for i in 0..runs.len() {
            print!("{:>col$}", f(i));
        }
        println!();
    };
    let p50w = |v: &[f64]| format!("{} / {}", fmt_ms(score::median(v)), fmt_ms(score::worst(v)));
    row("word error rate", &|i| format!("{:.1}%", sums[i].wer));
    row("exact command match", &|i| format!("{}/{n}", sums[i].exact));
    row("critical-word errors", &|i| sums[i].critical.to_string());
    // The My words pass.
    let wer_of = |s: &[Scored]| {
        let (e, w) = s.iter().fold((0, 0), |(e, w), x| (e + x.errors, w + x.words));
        100.0 * e as f64 / w.max(1) as f64
    };
    let wer_on: Vec<f64> = scored_on.iter().map(|s| wer_of(s)).collect();
    let kinds_off: Vec<Vec<usize>> = miss_off.iter().map(|m| count_kinds(m)).collect();
    let kinds_on: Vec<Vec<usize>> = miss_on.iter().map(|m| count_kinds(m)).collect();
    let fixed_broken: Vec<(usize, usize)> = scored
        .iter()
        .zip(&scored_on)
        .map(|(a, b)| {
            a.iter().zip(b).fold((0, 0), |(f, br), (x, y)| {
                (f + x.errors.saturating_sub(y.errors), br + y.errors.saturating_sub(x.errors))
            })
        })
        .collect();
    row("WER after My words", &|i| format!("{:.1}%", wer_on[i]));
    row("exact after My words", &|i| {
        format!("{}/{n}", scored_on[i].iter().filter(|x| x.exact).count())
    });
    row("word errors fixed / made by it", &|i| {
        format!("{} / {}", fixed_broken[i].0, fixed_broken[i].1)
    });
    for (k, kind) in KINDS.iter().enumerate() {
        // As heard / after the My words pass.
        row(&format!("{kind} wrong (heard / after)"), &|i| {
            format!("{} / {}", kinds_off[i][k], kinds_on[i][k])
        });
    }
    row("first words p50 / worst (ms)", &|i| p50w(&sums[i].first));
    row("clause released p50 / worst (ms)", &|i| p50w(&sums[i].release));
    row("takes split / held by the gate", &|i| {
        format!("{} / {}", sums[i].split, sums[i].held)
    });
    row("peak memory", &|i| runs[i].peak_mb.map_or("-".into(), |m| format!("{m:.0} MB")));
    let mem = |i: usize, k: &str| runs[i].summary["mem"][k].as_f64().map_or("-".into(), |m| format!("{m:.0} MB"));
    row("private: idle listening", &|i| mem(i, "private_idle_listening_mb"));
    row("private: max while running", &|i| mem(i, "private_max_running_mb"));
    row("private: peak incl. load", &|i| mem(i, "peak_private_incl_load_mb"));
    row("private: after unload", &|i| mem(i, "private_unloaded_mb"));
    row("reload (ms)", &|i| {
        runs[i].summary["mem"]["reload_ms"]
            .as_f64()
            .map_or("-".into(), |m| format!("{m:.0}"))
    });
    row("CPU while speaking", &|i| {
        runs[i].summary["cpu_take_percent"]
            .as_f64()
            .map_or("-".into(), |c| format!("{c:.1}%"))
    });
    for (g, _) in groups(&takes, &scored[0]).as_object().cloned().unwrap_or_default() {
        row(&format!("[{g}] WER / exact / critical"), &|i| {
            let v = &groups(&takes, &scored[i])[&g];
            format!(
                "{:.1}% {}/{} {}",
                v["wer_percent"].as_f64().unwrap_or(0.0),
                v["exact"],
                v["takes"],
                v["critical_errors"]
            )
        });
    }
    if sums.iter().any(|s| s.early.0 > 0) {
        row("early release = final text", &|i| {
            let (c, m) = sums[i].early;
            if c == 0 { "-".into() } else { format!("{}/{c}", c - m) }
        });
    }
    for (s, r) in sums.iter().zip(&runs) {
        if !s.critical_prompts.is_empty() {
            println!("{} got critical words wrong on: {}", r.name, s.critical_prompts.join(", "));
        }
    }

    // Verdict.
    let ok: Vec<usize> = (0..runs.len()).filter(|&i| runs[i].failed.is_none()).collect();
    if ok.len() >= 2 {
        let (a, b) = (ok[0], ok[1]);
        let acc = |i: usize| (sums[i].critical, (sums[i].wer * 10.0).round() as i64);
        let acc_line = match acc(a).cmp(&acc(b)) {
            std::cmp::Ordering::Less => format!(
                "{} is more accurate ({} critical errors vs {}, WER {:.1}% vs {:.1}%)",
                runs[a].name, sums[a].critical, sums[b].critical, sums[a].wer, sums[b].wer
            ),
            std::cmp::Ordering::Greater => format!(
                "{} is more accurate ({} critical errors vs {}, WER {:.1}% vs {:.1}%)",
                runs[b].name, sums[b].critical, sums[a].critical, sums[b].wer, sums[a].wer
            ),
            std::cmp::Ordering::Equal => format!(
                "accuracy is level ({} critical errors each, WER {:.1}%)",
                sums[a].critical, sums[a].wer
            ),
        };
        let rel = |i: usize| score::median(&sums[i].release).unwrap_or(f64::INFINITY);
        let fw = |i: usize| score::median(&sums[i].first).unwrap_or(f64::INFINITY);
        let (fast, slow) = if rel(a) <= rel(b) { (a, b) } else { (b, a) };
        let speed_line = format!(
            "{} releases clauses sooner (p50 {:.0} vs {:.0} ms after you stop) and shows first words at {:.0} vs {:.0} ms",
            runs[fast].name,
            rel(fast),
            rel(slow),
            fw(fast),
            fw(slow)
        );
        println!("\nAccuracy: {acc_line}.\nSpeed:    {speed_line}.");
    }
    if !ok.is_empty() {
        // Best: fewest names wrong after the pass, then critical errors, then WER.
        let names_k = KINDS.iter().position(|k| *k == "names").unwrap_or(0);
        let key = |i: usize| (kinds_on[i][names_k], sums[i].critical, (wer_on[i] * 10.0).round() as i64);
        let best = ok.iter().copied().min_by_key(|&i| key(i)).unwrap_or(ok[0]);
        let worst_kind = KINDS
            .iter()
            .enumerate()
            .max_by_key(|(k, _)| kinds_on[best][*k])
            .map(|(k, name)| format!("{name} ({})", kinds_on[best][k]))
            .unwrap_or_default();
        println!(
            "Verdict:  best here is {} (WER {:.1}% as heard, {:.1}% after My words; names wrong {} -> {}). Most remaining errors: {worst_kind}.",
            runs[best].name, sums[best].wer, wer_on[best], kinds_off[best][names_k], kinds_on[best][names_k]
        );
        let (f, b) = fixed_broken[best];
        println!(
            "          My words fixed {f} word errors and made {b} on {}{}.",
            runs[best].name,
            if lex.is_empty() {
                " (the list is empty: add words or pass --vocab FILE)"
            } else {
                ""
            }
        );
        if let (Some(s), Some(h)) = (
            runs.iter().position(|r| r.name == "shipped"),
            runs.iter().position(|r| r.name == "hotwords"),
        ) && runs[s].failed.is_none()
            && runs[h].failed.is_none()
        {
            let cpu = |i: usize| runs[i].summary["cpu_take_percent"].as_f64();
            let cpu_part = match (cpu(s), cpu(h)) {
                (Some(a), Some(b)) => format!(", CPU while speaking {a:.0}% -> {b:.0}%"),
                _ => " (CPU is measured without --fast)".into(),
            };
            println!(
                "          Hot words: WER {:.1}% -> {:.1}%, names wrong {} -> {} (before My words){cpu_part}.",
                sums[s].wer, sums[h].wer, kinds_off[s][names_k], kinds_off[h][names_k],
            );
        }
    }

    // Result file.
    let path = match &o.out {
        Some(p) => p.clone(),
        None => {
            let dir = crate::paths::data_dir().join("bench");
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            dir.join(format!("{}.json", stamp()))
        }
    };
    let mut backends = serde_json::Map::new();
    for (b, why) in &o.backends {
        if let Err(w) = why {
            backends.insert(b.clone(), json!({ "available": false, "note": w }));
        }
    }
    for (i, r) in runs.iter().enumerate() {
        let s = &sums[i];
        backends.insert(
            r.name.clone(),
            json!({
                "available": true,
                "failed": r.failed,
                "peak_mb": r.peak_mb,
                "load_ms": r.load_ms,
                "worker": r.summary,
                "groups": groups(&takes, &scored[i]),
                "wer_percent": (s.wer * 10.0).round() / 10.0,
                "exact": s.exact,
                "critical_errors": s.critical,
                "critical_prompts": s.critical_prompts,
                "first_words_ms": { "p50": score::median(&s.first).map(r1), "worst": score::worst(&s.first) },
                "release_ms": { "p50": score::median(&s.release).map(r1), "worst": score::worst(&s.release) },
                "split": s.split,
                "held": s.held,
                "early_checked": s.early.0,
                "early_mismatch": s.early.1,
                "my_words": {
                    "entries": lex.len(),
                    "wer_percent": (wer_on[i] * 10.0).round() / 10.0,
                    "exact": scored_on[i].iter().filter(|x| x.exact).count(),
                    "errors_fixed": fixed_broken[i].0,
                    "errors_made": fixed_broken[i].1,
                },
                "wrong_by_kind": KINDS.iter().enumerate().map(|(k, name)| (name.to_string(), json!({ "as_heard": kinds_off[i][k], "after_my_words": kinds_on[i][k] }))).collect::<serde_json::Map<String, Value>>(),
            }),
        );
    }
    let prompts: Vec<Value> = takes
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let mut per = serde_json::Map::new();
            for (k, (r, s)) in runs.iter().zip(&scored).enumerate() {
                let s = &s[i];
                let mut v = json!({
                    "marked": if o.save_text { Some(s.marked.clone()) } else { None },
                    "word_errors_after_my_words": scored_on[k][i].errors,
                    "word_errors": s.errors,
                    "words": s.words,
                    "exact": s.exact,
                    "critical": s.critical,
                    "first_words_ms": s.first_ms,
                    "release_ms": s.release_ms,
                    "all_release_ms": r.results[i].release_ms,
                    "gate": s.gate,
                });
                if o.save_text {
                    v["transcript"] = json!(s.transcript);
                    v["clauses"] = json!(r.results[i].clauses);
                    v["after_my_words"] = json!(scored_on[k][i].transcript);
                    v["misheard"] = json!(misheard_line(&miss_off[k][i]));
                }
                per.insert(r.name.clone(), v);
            }
            let critical: Vec<String> = score::critical_words(&score::normalise(&t.prompt))
                .into_iter()
                .map(|(k, w)| format!("{k}:{w}"))
                .collect();
            json!({ "label": t.label, "prompt": t.prompt, "critical_words": critical, "audio_secs": (t.audio.len() as f64 / 16000.0 * 100.0).round() / 100.0, "results": per })
        })
        .collect();
    let doc = json!({
        "version": 1,
        "created_unix": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "source": source,
        "takes": takes.len(),
        "transcripts_included": o.save_text,
        "options": o.forward,
        "backends": backends,
        "prompts": prompts,
    });
    std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap_or_default()).map_err(|e| e.to_string())?;
    println!(
        "\nResults: {}\n({})",
        path.display(),
        if o.save_text {
            "scores, timings and transcripts"
        } else {
            "scores and timings only; transcripts are not saved unless you pass --save-text"
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_prompts_parse() {
        let p = parse_prompts(DEFAULT_PROMPTS);
        assert!(p.len() >= 20, "{}", p.len());
        assert!(p.iter().all(|x| !x.starts_with('#')));
        // The local segmenter drops joining words, which would score as errors.
        for x in &p {
            let w: Vec<&str> = x.split_whitespace().collect();
            assert!(!w.contains(&"then") && !w.contains(&"next"), "{x}");
        }
    }

    #[test]
    fn scoring_a_take() {
        let r = Res {
            clauses: vec!["Set the volume to 40%.".into()],
            first_words_ms: Some(80.0),
            release_ms: vec![410.0],
            ..Default::default()
        };
        let s = score_one("set the volume to forty percent", &r);
        assert!(s.exact && s.critical.is_empty() && s.errors == 0);
        assert_eq!(s.gate, "1 clause");
        let r = Res {
            clauses: vec!["close this window".into(), "now".into()],
            held: vec!["incomplete".into()],
            ..Default::default()
        };
        let s = score_one("don't close this window", &r);
        assert!(!s.exact);
        assert_eq!(s.errors, 3);
        assert_eq!(s.critical, vec!["negation 'not' missing"]);
        assert_eq!(s.gate, "split 2, held incomplete");
        assert_eq!(s.marked, "(-do) (-not) close this window [now]");
    }

    #[test]
    fn misheard_words_by_kind() {
        let words = vec![vocab::Word::new("UdaySinh").with_kind(vocab::Kind::Name)];
        let m = misheard("search up UdaySinh on GitHub", "search up uday singh on get hub", &words);
        let kinds: Vec<&str> = m.iter().map(|x| x.kind).collect();
        assert_eq!(kinds, vec!["names", "names", "app names", "app names"]);
        assert_eq!(m.len(), 4);
        assert!(misheard_line(&m).contains("github -> "), "{}", misheard_line(&m));
        let m = misheard("open Spotify and play my liked songs", "open spotify and play my like songs", &[]);
        assert_eq!(
            m,
            vec![Misheard {
                expected: "liked".into(),
                heard: "like".into(),
                kind: "endings"
            }]
        );
        let m = misheard("close this tab and go back", "close the tab and back", &[]);
        let kinds: Vec<&str> = m.iter().map(|x| x.kind).collect();
        assert_eq!(kinds, vec!["function words", "command words"]);
        let m = misheard("message Rahul saying hi", "message rahul saying hi", &[]);
        assert!(m.is_empty());
    }

    #[test]
    fn the_pass_fixes_names_in_clauses() {
        let lex = vocab::Lexicon::new(&[vocab::Word::new("UdaySinh")]);
        let r = Res {
            clauses: vec!["search up uday singh".into(), "on github".into()],
            ..Default::default()
        };
        let c = corrected(&r, &lex);
        assert_eq!(c.clauses, vec!["search up UdaySinh", "on github"]);
        assert!(score_one("search up UdaySinh on GitHub", &c).exact);
    }

    #[test]
    fn own_options_come_out_of_the_forwarded_list() {
        let mut f: Vec<String> = [
            "--fast",
            "--vocab",
            "w.txt",
            "--compare",
            "--pause-ms",
            "300",
            "--hotwords-beam",
            "8",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let e = take_extra(&mut f);
        assert_eq!(f, vec!["--fast", "--pause-ms", "300"]);
        assert_eq!(e.vocab_file, Some(PathBuf::from("w.txt")));
        assert_eq!(e.configs.len(), DEFAULT_CONFIGS.len());
        assert_eq!(e.beam, "8");
        let mut f: Vec<String> = vec!["--configs".into(), "shipped, kroko".into()];
        assert_eq!(take_extra(&mut f).configs, vec!["shipped", "kroko"]);
    }

    #[test]
    fn stamp_shape() {
        let s = stamp();
        assert_eq!(s.len(), 16);
        assert!(s.ends_with('Z') && s.as_bytes()[8] == b'-');
    }
}
