#![deny(unsafe_code)]
use serde::Deserialize;
use serde_json::json;
use skyclimb_speak::{neural::manifest, *};
use std::{
    io::{self, BufRead},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "expected voices, say, stdin, bench, install-voice or stamp-voice";
fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 100_000.).round() / 100.
}
fn mb(b: usize) -> f64 {
    (b as f64 / 1048576. * 10.).round() / 10.
}
fn print_event(e: &Event, base: Instant) {
    let j = match e {
        Event::Started {
            id,
            at,
            synthesis,
            cached,
            backend,
        } => {
            json!({"event":"started","id":id,"at_us":at.duration_since(base).as_micros(),"synthesis_ms":ms(*synthesis),"cached":cached,"backend":backend})
        }
        Event::Stopped { id, at, spoken_chars } => {
            json!({"event":"stopped","id":id,"at_us":at.duration_since(base).as_micros(),"spoken_chars":spoken_chars})
        }
        Event::Finished { id, at } => json!({"event":"finished","id":id,"at_us":at.duration_since(base).as_micros()}),
        Event::Failed { id, at, error } => json!({"event":"failed","id":id,"at_us":at.duration_since(base).as_micros(),"error":error}),
    };
    println!("{j}")
}
#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Input {
    Say { text: String, priority: Option<String> },
    Stop,
    StopCurrent,
    Duck { on: bool },
}
fn stdin(s: Speaker, rx: Receiver<Event>, base: Instant) -> Result<()> {
    let (done, completed) = std::sync::mpsc::channel();
    let mut submitted = 0;
    let printer = std::thread::spawn(move || {
        for e in rx {
            print_event(&e, base);
            if !matches!(e, Event::Started { .. }) {
                let _ = done.send(());
            }
        }
    });
    for line in io::stdin().lock().lines() {
        match serde_json::from_str(&line?) {
            Ok(Input::Say { text, priority }) => {
                submitted += 1;
                s.say(
                    text,
                    if priority.as_deref() == Some("urgent") {
                        Priority::Urgent
                    } else {
                        Priority::Normal
                    },
                );
            }
            Ok(Input::Stop) => s.stop(),
            Ok(Input::StopCurrent) => s.stop_current(),
            Ok(Input::Duck { on }) => s.duck(on),
            Err(_) => eprintln!("Invalid command"),
        }
    }
    // A closed pipe means no more commands. Let previously accepted speech finish.
    for _ in 0..submitted {
        completed.recv()?;
    }
    drop(s);
    printer.join().map_err(|_| "event printer failed")?;
    Ok(())
}

fn launch(o: Options, silent: bool) -> (Speaker, Receiver<Event>) {
    if silent { Speaker::silent(o) } else { Speaker::start(o) }
}
fn bench(o: Options, silent: bool, probe: bool) -> Result<()> {
    for phrase in [
        "Task complete",
        "Please open the settings menu and select the microphone you normally use",
    ] {
        let (s, rx) = if probe {
            Speaker::silent_probe()
        } else {
            launch(o.clone(), silent)
        };
        for (label, text) in [("cold", phrase), ("warm", phrase), ("cached", "Which one?")] {
            if label != "cold" {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !s.cache_ready() {
                    if Instant::now() > deadline {
                        return Err("cache timeout".into());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let idle = memory()?;
            let t = Instant::now();
            let job = s.say(text, Priority::Normal);
            let first = rx.recv_timeout(Duration::from_secs(20))?;
            let Event::Started {
                id,
                at,
                synthesis,
                cached,
                backend,
            } = first
            else {
                return Err(format!("start failed {first:?}").into());
            };
            if id != job {
                return Err("unexpected id".into());
            }
            std::thread::sleep(Duration::from_millis(65));
            let active = memory()?;
            let stop = Instant::now();
            s.stop();
            let end = rx.recv_timeout(Duration::from_secs(5))?;
            let Event::Stopped { at: end, .. } = end else {
                return Err(format!("stop failed {end:?}").into());
            };
            println!(
                "{} words {label} {backend} hit={cached} first={:.2}ms synth={:.2}ms stop={:.2}ms idle_ws_private={idle:?} active_ws_private={active:?}",
                text.split_whitespace().count(),
                ms(at - t),
                ms(synthesis),
                ms(end - stop)
            );
        }
        drop(s);
        for _ in rx {}
    }
    Ok(())
}

/// Tracks the highest working set and private bytes seen while it runs.
struct Sampler {
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<(usize, usize)>,
}
impl Sampler {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let handle = std::thread::spawn(move || {
            let mut peak = (0, 0);
            while !s.load(Ordering::Acquire) {
                if let Ok((ws, private)) = memory() {
                    peak = (peak.0.max(ws), peak.1.max(private));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            peak
        });
        Self { stop, handle }
    }
    fn finish(self) -> (usize, usize) {
        self.stop.store(true, Ordering::Release);
        self.handle.join().unwrap_or((0, 0))
    }
}

fn wait_started(rx: &Receiver<Event>, job: Utterance) -> Result<(Instant, bool, &'static str)> {
    loop {
        match rx.recv_timeout(Duration::from_secs(120))? {
            Event::Started {
                id, at, cached, backend, ..
            } if id == job => return Ok((at, cached, backend)),
            Event::Failed { error, .. } => return Err(error.into()),
            Event::Stopped { id, .. } if id == job => return Err("stopped before start".into()),
            _ => {}
        }
    }
}
fn wait_end(rx: &Receiver<Event>, job: Utterance) -> Result<Event> {
    loop {
        let e = rx.recv_timeout(Duration::from_secs(300))?;
        match &e {
            Event::Finished { id, .. } | Event::Stopped { id, .. } if *id == job => return Ok(e),
            Event::Failed { error, .. } => return Err(error.clone().into()),
            _ => {}
        }
    }
}

const SHORT: &str = "I've moved the window to the left half of your screen.";
const LONG: &str = "Your meeting with Dr. Mehta is at 4:30 pm on the 21st, in room B-12. I couldn't find a Save button in this window, so I stopped. Do you want me to try the File menu instead? Step two: click the Export button in the top right, then choose PDF.";

/// Neural benchmark on the silent device path: load, first audio (cold, warm, cached), real-time
/// factor, stop latency, and memory while speaking and after unload.
fn bench_neural(o: Options, n: NeuralOptions, silent: bool) -> Result<()> {
    if !silent {
        return Err("bench --backend neural needs --silent".into());
    }
    let base = memory()?;
    let mut n = n;
    n.while_loading = WhileLoading::Wait;
    n.cache_dir = None;
    let idle_unload = n.idle_unload;
    let o = Options {
        backend: Backend::Neural(n),
        max_chars: 1000,
        ..o
    };
    let (s, rx) = launch(o, true);
    std::thread::sleep(Duration::from_millis(300));
    let started_mem = memory()?;
    let sampler = Sampler::start();
    let say = |text: &str| -> Result<(Duration, bool, &'static str, Utterance)> {
        let t = Instant::now();
        let job = s.say(text, Priority::Normal);
        let (at, cached, backend) = wait_started(&rx, job)?;
        Ok((at - t, cached, backend, job))
    };
    let (cold, _, backend, job) = say(SHORT)?;
    wait_end(&rx, job)?;
    let load = s.model_stats().last_load;
    let loaded_mem = memory()?;
    let (warm, _, _, job) = say(SHORT)?;
    wait_end(&rx, job)?;
    let before = s.model_stats();
    let (long_first, _, _, job) = say(LONG)?;
    wait_end(&rx, job)?;
    let after = s.model_stats();
    let synth = after.synth_time - before.synth_time;
    let audio = after.audio_time - before.audio_time;
    let deadline = Instant::now() + Duration::from_secs(180);
    while !s.cache_ready() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let cached = if s.cache_ready() {
        let (t, hit, _, job) = say("Done.")?;
        wait_end(&rx, job)?;
        Some((ms(t), hit))
    } else {
        None
    };
    let (_, _, _, job) = say(LONG)?;
    std::thread::sleep(Duration::from_millis(400));
    let t = Instant::now();
    s.stop();
    let Event::Stopped { at, .. } = wait_end(&rx, job)? else {
        return Err("stop did not stop".into());
    };
    let stop = at - t;
    let (peak_ws, peak_private) = sampler.finish();
    let deadline = Instant::now() + idle_unload + Duration::from_secs(10);
    while s.model_stats().loaded {
        if Instant::now() > deadline {
            return Err("model did not unload".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    let unloaded = memory()?;
    let os_peak = peak_memory()?;
    drop(s);
    for _ in rx {}
    let pair = |m: (usize, usize)| json!({"working_set_mb": mb(m.0), "private_mb": mb(m.1)});
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "backend": backend,
            "load_ms": ms(load),
            "first_audio_ms": {"cold_including_load": ms(cold), "warm": ms(warm), "warm_long_reply": ms(long_first), "cached": cached.map(|c| c.0), "cached_hit": cached.map(|c| c.1)},
            "rtf": (synth.as_secs_f64() / audio.as_secs_f64().max(1e-9) * 1000.).round() / 1000.,
            "stop_ms": ms(stop),
            "memory": {
                "before_speaker": pair(base),
                "speaker_idle_not_loaded": pair(started_mem),
                "after_load": pair(loaded_mem),
                "peak_while_speaking": pair((peak_ws, peak_private)),
                "os_peak": pair(os_peak),
                "after_idle_unload": pair(unloaded),
            },
        }))?
    );
    Ok(())
}

fn install_voice(from: Option<PathBuf>, root: Option<PathBuf>) -> Result<()> {
    let from = from.ok_or("install-voice needs --from DIR")?;
    let dest = manifest::install(&from, &root.unwrap_or_else(manifest::voice_root))?;
    let m = manifest::Manifest::read(&dest)?;
    println!(
        "{}",
        json!({"installed": dest, "name": m.name, "engine": m.engine, "voices": m.voices.len(), "megabytes": (m.total_bytes() as f64 / 1e6).round()})
    );
    Ok(())
}

fn main() -> Result<()> {
    let base = Instant::now();
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or(USAGE)?;
    let mut o = Options::default();
    let mut silent = false;
    let mut text = None;
    let mut neural: Option<NeuralOptions> = None;
    let mut backend = "windows".to_string();
    let mut voice = None;
    let mut model = None;
    let mut out = None;
    let mut from = None;
    let mut root = None;
    let mut threads = None;
    let mut idle = None;
    let mut while_loading = None;
    let mut max_chunk = None;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("missing value for {name}"));
        match arg.as_str() {
            "--silent" => silent = true,
            "--voice" => voice = Some(value("--voice")?),
            "--rate" => {
                o.rate = value("--rate")?.parse()?;
                if !o.rate.is_finite() {
                    return Err("invalid rate".into());
                }
            }
            "--backend" => backend = value("--backend")?,
            "--model" => model = Some(PathBuf::from(value("--model")?)),
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--from" => from = Some(PathBuf::from(value("--from")?)),
            "--root" => root = Some(PathBuf::from(value("--root")?)),
            "--threads" => threads = Some(value("--threads")?.parse::<i32>()?),
            "--idle-unload" => idle = Some(Duration::from_secs_f64(value("--idle-unload")?.parse()?)),
            "--while-loading" => while_loading = Some(value("--while-loading")?),
            "--max-chunk" => max_chunk = Some(value("--max-chunk")?.parse::<usize>()?),
            _ if matches!(command.as_str(), "say" | "stamp-voice") && text.is_none() => text = Some(arg),
            _ => return Err(format!("unexpected argument {arg}").into()),
        }
    }
    match backend.as_str() {
        "windows" => o.voice = voice,
        "neural" => {
            let mut n = NeuralOptions::new(model.ok_or("--backend neural needs --model DIR")?);
            n.voice = voice;
            if let Some(t) = threads {
                n.threads = t;
            }
            if let Some(i) = idle {
                n.idle_unload = i;
            }
            if let Some(c) = max_chunk {
                n.prosody.max_chunk = c;
            }
            match while_loading.as_deref() {
                None | Some("windows") => {}
                Some("wait") => n.while_loading = WhileLoading::Wait,
                Some(w) => return Err(format!("--while-loading {w}: expected windows or wait").into()),
            }
            o.backend = Backend::Neural(n.clone());
            neural = Some(n);
        }
        b => return Err(format!("unknown backend {b}").into()),
    }
    match command.as_str() {
        "voices" => {
            let mut list: Vec<serde_json::Value> = voices()?
                .into_iter()
                .map(|v| {
                    let mut j = serde_json::to_value(v).unwrap_or_default();
                    j["backend"] = json!("windows");
                    j
                })
                .collect();
            for v in neural::installed_voices(&root.unwrap_or_else(manifest::voice_root)) {
                list.push(serde_json::to_value(v)?);
            }
            println!("{}", serde_json::to_string_pretty(&list)?)
        }
        "install-voice" => install_voice(from, root)?,
        "stamp-voice" => {
            let dir = PathBuf::from(text.ok_or("stamp-voice needs a model folder")?);
            let m = manifest::stamp(&dir)?;
            println!(
                "{}",
                json!({"stamped": dir, "files": m.files.len(), "megabytes": (m.total_bytes() as f64 / 1e6).round()})
            );
        }
        "bench" => {
            if let Some(n) = neural {
                return bench_neural(o, n, silent);
            }
            if let Err(e) = bench(o.clone(), silent, false) {
                if silent {
                    eprintln!("Speech benchmark failed. Running zero-PCM diagnostic without synthesis.");
                    bench(o, true, true)?;
                }
                return Err(e);
            }
        }
        "stdin" => {
            let (s, rx) = launch(o, silent);
            stdin(s, rx, base)?
        }
        "say" => {
            let text = text.ok_or("missing text")?;
            if let Some(path) = out {
                let n = neural.ok_or("--out needs --backend neural")?;
                let r = skyclimb_speak::neural::render(&n, o.rate, o.max_chars.max(2000), &text)?;
                std::fs::write(&path, skyclimb_speak::neural::wav_bytes(&r.samples, r.sample_rate))?;
                let secs = r.samples.len() as f64 / r.sample_rate as f64;
                println!(
                    "{}",
                    json!({"out": path, "sample_rate": r.sample_rate, "seconds": (secs * 1000.).round() / 1000.,
                        "load_ms": ms(r.load), "synth_ms": ms(r.synth), "first_audio_ms": ms(r.first_audio),
                        "rtf": (r.synth.as_secs_f64() / secs.max(1e-9) * 1000.).round() / 1000.,
                        "chunks": r.chunks.iter().map(|c| json!({"text": c.text, "speed": c.speed, "pause_ms": c.pause_ms})).collect::<Vec<_>>()})
                );
                return Ok(());
            }
            let (s, rx) = launch(o, silent);
            s.say(text, Priority::Normal);
            loop {
                let e = rx.recv()?;
                print_event(&e, base);
                match e {
                    Event::Failed { error, .. } => return Err(error.into()),
                    Event::Started { .. } => continue,
                    _ => break,
                }
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
