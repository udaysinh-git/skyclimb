#![deny(unsafe_code)]
//! Local speech. Keep the event receiver drained. Times use the process monotonic clock.
mod hygiene;
pub mod neural;
pub mod shape;
#[allow(unsafe_code)]
mod sys;
#[cfg(test)]
mod tests;
pub use neural::{ModelStats, NeuralOptions, WhileLoading};
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};
pub use sys::{memory, peak_memory, voices};
use windows::core::Result;

#[derive(Debug, Clone)]
pub struct Options {
    pub voice: Option<String>,
    /// Speed multiplier, clamped to 0.5..=2.
    pub rate: f64,
    /// Linear PCM gain, clamped to 0..=1.
    pub volume: f32,
    pub max_chars: usize,
    pub backend: Backend,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            voice: None,
            rate: 1.,
            volume: 1.,
            max_chars: 240,
            backend: Backend::Windows,
        }
    }
}
/// Which engine speaks. `Windows` is the built-in WinRT/SAPI voice and the fallback for `Neural`.
#[derive(Debug, Clone, Default)]
pub enum Backend {
    #[default]
    Windows,
    Neural(NeuralOptions),
}
#[derive(Debug, Serialize)]
pub struct Voice {
    pub name: String,
    pub language: String,
    pub gender: &'static str,
    pub natural: bool,
}
impl Voice {
    fn rank(&self) -> (usize, bool) {
        (
            ["en-IN", "en-GB", "en-US"]
                .iter()
                .position(|x| x.eq_ignore_ascii_case(&self.language))
                .unwrap_or(3),
            !self.natural,
        )
    }
}
pub type Utterance = u64;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Priority {
    Normal,
    Urgent,
}
#[derive(Debug)]
pub enum Event {
    Started {
        id: Utterance,
        at: Instant,
        synthesis: Duration,
        cached: bool,
        backend: &'static str,
    },
    Finished {
        id: Utterance,
        at: Instant,
    },
    /// Includes discarded queue entries. Character position is estimated from drained frames.
    Stopped {
        id: Utterance,
        at: Instant,
        spoken_chars: usize,
    },
    Failed {
        id: Utterance,
        at: Instant,
        error: String,
    },
}
pub const PHRASES: [&str; 5] = ["Done", "Okay", "Stopped", "Which one?", "Shall I go ahead?"];
struct Job {
    id: u64,
    text: String,
}
enum Command {
    Say(Job, Priority),
    Stop(bool),
    Duck(bool),
}
#[derive(Default)]
struct State {
    next: AtomicU64,
    speaking: AtomicBool,
    primed: AtomicBool,
    neural: NeuralState,
}
/// Shared between the neural worker, its synthesis thread and the `Speaker` handle.
#[derive(Default)]
struct NeuralState {
    /// The job the synthesis thread may work on; anything else is cancelled.
    job: AtomicU64,
    loaded: AtomicBool,
    loading: AtomicBool,
    loads: AtomicU64,
    unloads: AtomicU64,
    load_us: AtomicU64,
    rate: AtomicU64,
    synth_us: AtomicU64,
    audio_us: AtomicU64,
}
impl NeuralState {
    fn add(&self, synth: Duration, audio_us: u64) {
        self.synth_us.fetch_add(synth.as_micros() as u64, Ordering::Relaxed);
        self.audio_us.fetch_add(audio_us, Ordering::Relaxed);
    }
}
#[derive(Clone)]
pub struct Speaker {
    tx: Sender<Command>,
    state: Arc<State>,
}
impl Speaker {
    pub fn start(options: Options) -> (Self, Receiver<Event>) {
        Self::launch(options, false)
    }
    /// Same real device, but only zeroed, flagged-silent buffers reach WASAPI.
    pub fn silent(options: Options) -> (Self, Receiver<Event>) {
        Self::launch(options, true)
    }
    /// Diagnostic only. Substitutes one second of zeros for each phrase.
    pub fn silent_probe() -> (Self, Receiver<Event>) {
        spawn(240, sys::Probe::new)
    }
    fn launch(o: Options, silent: bool) -> (Self, Receiver<Event>) {
        let max = o.max_chars;
        match o.backend.clone() {
            Backend::Windows => spawn(max, move || sys::Engine::new(&o, silent)),
            Backend::Neural(n) => {
                let load = neural::loader(&n);
                let rate = o.rate;
                neural::spawn(max, n, rate, move || sys::Fallback::new(&o, silent), load)
            }
        }
    }
    pub fn say(&self, text: impl Into<String>, priority: Priority) -> Utterance {
        let id = self.state.next.fetch_add(1, Ordering::Relaxed) + 1;
        let mut text = text.into();
        if text.len() > 65536 {
            text = String::new()
        }
        let _ = self.tx.send(Command::Say(Job { id, text }, priority));
        id
    }
    pub fn stop(&self) {
        let _ = self.tx.send(Command::Stop(true));
    }
    pub fn stop_current(&self) {
        let _ = self.tx.send(Command::Stop(false));
    }
    pub fn duck(&self, on: bool) {
        let _ = self.tx.send(Command::Duck(on));
    }
    pub fn is_speaking(&self) -> bool {
        self.state.speaking.load(Ordering::Acquire)
    }
    /// True after the idle priming pass. Failed or oversized clips are skipped.
    pub fn cache_ready(&self) -> bool {
        self.state.primed.load(Ordering::Acquire)
    }
    /// Neural backend only: model state and counters. All zero for the Windows backend.
    pub fn model_stats(&self) -> ModelStats {
        let n = &self.state.neural;
        let us = |a: &AtomicU64| Duration::from_micros(a.load(Ordering::Relaxed));
        ModelStats {
            loaded: n.loaded.load(Ordering::Acquire),
            loads: n.loads.load(Ordering::Relaxed),
            unloads: n.unloads.load(Ordering::Relaxed),
            last_load: us(&n.load_us),
            synth_time: us(&n.synth_us),
            audio_time: us(&n.audio_us),
        }
    }
}

struct Clip {
    samples: Vec<i16>,
    rate: u32,
    backend: &'static str,
}
trait Synth {
    type Output: Output;
    fn synth(&mut self, text: &str) -> Result<Clip>;
    fn open(&mut self, rate: u32) -> Result<Self::Output>;
    /// Frees the speech engine while idle (neural fallback only).
    fn release(&mut self) {}
}
trait Output {
    /// Returns frames written and frames pending before this write.
    fn write(&mut self, data: &[i16], duck: bool) -> Result<(usize, usize)>;
    fn start(&mut self) -> Result<()>;
    fn stop(&mut self) -> Result<()>;
}
fn spawn<B: Synth>(max: usize, init: impl FnOnce() -> Result<B> + Send + 'static) -> (Speaker, Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let (events, out) = mpsc::channel();
    let state = Arc::<State>::default();
    let shared = state.clone();
    std::thread::spawn(move || {
        let backend = init();
        let mut worker = Worker {
            rx,
            events,
            state: shared,
            queue: VecDeque::new(),
            discard: VecDeque::new(),
            duck: false,
            quit: false,
        };
        match backend {
            Ok(mut b) => worker.run(&mut b, max),
            Err(e) => {
                while let Ok(cmd) = worker.rx.recv() {
                    if let Command::Say(j, _) = cmd {
                        worker.fail(j.id, &e)
                    }
                }
            }
        }
    });
    (Speaker { tx, state }, out)
}

#[derive(Default)]
struct Cache {
    clips: HashMap<&'static str, Arc<Clip>>,
    bytes: usize,
}
impl Cache {
    fn insert(&mut self, key: &'static str, clip: Arc<Clip>) {
        let size = clip.samples.len() * 2;
        if PHRASES.contains(&key) && !self.clips.contains_key(key) && self.bytes + size <= 1024 * 1024 {
            self.bytes += size;
            self.clips.insert(key, clip);
        }
    }
}
struct Worker {
    rx: Receiver<Command>,
    events: Sender<Event>,
    state: Arc<State>,
    queue: VecDeque<Job>,
    discard: VecDeque<Job>,
    duck: bool,
    quit: bool,
}
impl Worker {
    fn stopped(&self, id: u64, spoken_chars: usize) {
        let _ = self.events.send(Event::Stopped {
            id,
            at: Instant::now(),
            spoken_chars,
        });
    }
    fn fail(&self, id: u64, e: &windows::core::Error) {
        let _ = self.events.send(Event::Failed {
            id,
            at: Instant::now(),
            error: e.to_string(),
        });
    }
    // Process one command at a time so stop_current has a well-defined target.
    fn command(&mut self, c: Command, active: bool) -> bool {
        match c {
            Command::Duck(on) => self.duck = on,
            Command::Say(j, Priority::Normal) => self.queue.push_back(j),
            Command::Say(j, Priority::Urgent) => {
                self.queue.push_front(j);
                return active;
            }
            Command::Stop(all) => {
                // Reset the device before issuing potentially many cancellation events.
                if all {
                    self.discard = std::mem::take(&mut self.queue);
                } else if !active && let Some(j) = self.queue.pop_front() {
                    self.stopped(j.id, 0);
                }
                return active;
            }
        }
        false
    }
    fn interrupted(&mut self, wait: Duration) -> bool {
        let mut delay = wait;
        loop {
            match self.rx.recv_timeout(delay) {
                Ok(c) => {
                    if self.command(c, true) {
                        return true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return false,
                Err(_) => {
                    self.quit = true;
                    return true;
                }
            }
            delay = Duration::ZERO;
        }
    }
    fn run<B: Synth>(&mut self, b: &mut B, max: usize) {
        let mut cache = Cache::default();
        let mut device = None;
        let mut phrases = PHRASES.into_iter().peekable();
        while !self.quit {
            while let Some(job) = self.discard.pop_front() {
                self.stopped(job.id, 0);
            }
            if self.queue.is_empty() {
                if phrases.peek().is_some() {
                    match self.rx.recv_timeout(Duration::from_millis(5)) {
                        Ok(c) => {
                            self.command(c, false);
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(_) => {
                            if let Some(key) = phrases.next()
                                && !cache.clips.contains_key(key)
                                && let Ok(c) = b.synth(key)
                            {
                                if device.is_none() {
                                    device = b.open(c.rate).ok().map(|d| (c.rate, d))
                                }
                                cache.insert(key, Arc::new(c));
                            }
                            if phrases.peek().is_none() {
                                self.state.primed.store(true, Ordering::Release)
                            }
                            continue;
                        }
                    }
                } else if let Ok(c) = self.rx.recv() {
                    self.command(c, false);
                } else {
                    break;
                }
            }
            let Some(job) = self.queue.pop_front() else { continue };
            let id = job.id;
            let text = hygiene::clean(&job.text, max);
            if text.is_empty() || self.interrupted(Duration::ZERO) {
                self.stopped(id, 0);
                continue;
            }
            let now = Instant::now();
            let hit = cache.clips.get(text.as_str()).cloned();
            let cached = hit.is_some();
            let clip = if let Some(c) = hit {
                c
            } else {
                match b.synth(&text) {
                    Ok(c) => {
                        let c = Arc::new(c);
                        if let Some(key) = PHRASES.iter().find(|k| **k == text) {
                            cache.insert(key, c.clone())
                        }
                        c
                    }
                    Err(e) => {
                        self.fail(id, &e);
                        continue;
                    }
                }
            };
            let synthesis = if cached { Duration::ZERO } else { now.elapsed() };
            if !matches!(device,Some((r,_)) if r==clip.rate) {
                match b.open(clip.rate) {
                    Ok(d) => device = Some((clip.rate, d)),
                    Err(e) => {
                        self.fail(id, &e);
                        continue;
                    }
                }
            }
            let Some((_, d)) = &mut device else { continue };
            let result = self.play(d, id, &clip, text.chars().count(), synthesis, cached);
            let stopped = d.stop();
            self.state.speaking.store(false, Ordering::Release);
            match result.and_then(|r| stopped.map(|_| r)) {
                Ok(Some(n)) => self.stopped(id, n),
                Ok(None) => {
                    let _ = self.events.send(Event::Finished { id, at: Instant::now() });
                }
                Err(e) => {
                    device = None;
                    self.fail(id, &e)
                }
            }
        }
    }
    fn play(&mut self, d: &mut impl Output, id: u64, c: &Clip, chars: usize, synthesis: Duration, cached: bool) -> Result<Option<usize>> {
        let mut sent = 0;
        let mut played = 0;
        let mut wait = Duration::ZERO;
        loop {
            if self.interrupted(wait) {
                return Ok(Some(played * chars / c.samples.len()));
            }
            let (n, pending) = d.write(&c.samples[sent..], self.duck)?;
            played = sent.saturating_sub(pending);
            if played == c.samples.len() {
                return Ok(None);
            }
            if sent == 0 && n > 0 {
                self.state.speaking.store(true, Ordering::Release);
                let at = Instant::now();
                d.start()?;
                let _ = self.events.send(Event::Started {
                    id,
                    at,
                    synthesis,
                    cached,
                    backend: c.backend,
                });
            }
            sent += n;
            wait = Duration::from_millis(4);
        }
    }
}
