//! Neural voice backend: any model the sherpa-onnx offline TTS API runs (Kokoro, Piper and
//! other VITS voices, Matcha, KittenTTS, ZipVoice, Pocket TTS, Supertonic), chosen by a model
//! folder with a `model.json` manifest and a voice id.
//!
//! Two threads. The worker (shared with the Windows backend's command handling) owns the audio
//! device, the phrase cache and the Windows fallback voice. The synthesis thread owns the model:
//! it loads it on first use, generates chunk after chunk while the worker plays what is ready,
//! renders the fixed phrases when idle, and unloads the model after `idle_unload` without use.
//! Stop cuts the device at once and cancels generation at the next model callback.
pub mod engine;
pub mod g2p;
pub mod manifest;
mod onnx_ext;
pub mod phonon;

use crate::{
    Clip, Event, Output, PHRASES, State, Synth, Worker, hygiene,
    shape::{self, Chunk, Prosody},
};
use engine::{Sink, Trim, Tts};
use manifest::Manifest;
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

/// What the first reply does while the model is still loading. A cached phrase always plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhileLoading {
    /// Speak this reply with the Windows voice; the model keeps loading in the background.
    Windows,
    /// Wait for the model (first audio arrives after load time plus the first chunk).
    Wait,
}

#[derive(Debug, Clone)]
pub struct NeuralOptions {
    /// Folder holding model.json, or the name of a voice installed under `voice_root()`.
    pub model: PathBuf,
    /// Voice id, name or speaker number; None uses the manifest's default voice.
    pub voice: Option<String>,
    /// ONNX Runtime threads for synthesis.
    pub threads: i32,
    /// Unload the model after this long without speech.
    pub idle_unload: Duration,
    pub while_loading: WhileLoading,
    /// Load as soon as the speaker starts instead of on the first reply (still in the background).
    pub load_at_start: bool,
    /// Where rendered fixed phrases are kept between runs; None keeps them in memory only.
    pub cache_dir: Option<PathBuf>,
    /// Memory cap for cached phrase audio, in bytes.
    pub cache_cap: usize,
    /// Fixed phrases rendered ahead of time in addition to `PHRASES`.
    pub phrases: Vec<String>,
    pub prosody: Prosody,
}
impl NeuralOptions {
    pub fn new(model: impl Into<PathBuf>) -> Self {
        Self {
            model: model.into(),
            voice: None,
            threads: 2,
            idle_unload: Duration::from_secs(60),
            while_loading: WhileLoading::Windows,
            load_at_start: false,
            cache_dir: Some(manifest::voice_root().join("cache")),
            cache_cap: 1024 * 1024,
            phrases: vec!["Stopped.".into(), "Done.".into()],
            prosody: Prosody::default(),
        }
    }
}

/// Model memory and timing counters, for benchmarks and diagnostics.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModelStats {
    pub loaded: bool,
    pub loads: u64,
    pub unloads: u64,
    pub last_load: Duration,
    pub synth_time: Duration,
    pub audio_time: Duration,
}

pub(crate) type Loader = Box<dyn FnMut() -> Result<Box<dyn Tts>, String> + Send>;

/// Builds the loader for a real model folder. Sizes are checked on every load, hashes only at
/// install time.
pub(crate) fn loader(n: &NeuralOptions) -> Loader {
    let dir = manifest::resolve(&n.model);
    let voice = n.voice.clone();
    let threads = n.threads;
    Box::new(move || {
        let m = Manifest::read(&dir)?;
        m.verify(&dir, false)?;
        let v = m.voice(voice.as_deref())?.clone();
        if m.engine == manifest::Kind::Phonon {
            return Ok(Box::new(phonon::Phonon::load(&dir, &m, &v, threads)?) as Box<dyn Tts>);
        }
        Ok(Box::new(engine::Sherpa::load(&dir, &m, &v, threads)?) as Box<dyn Tts>)
    })
}

/// Bumped when shaping changes, so cached phrase audio from an older build is not reused.
const SHAPE_VERSION: &str = "1";

/// Identifies phrase audio on disk: manifest, voice, rate and shaping version.
fn cache_tag(n: &NeuralOptions, rate: f64) -> Option<String> {
    use sha2::{Digest, Sha256};
    let dir = manifest::resolve(&n.model);
    let text = std::fs::read(dir.join(manifest::FILE)).ok()?;
    let mut h = Sha256::new();
    h.update(&text);
    h.update(format!("|{:?}|{rate}|{SHAPE_VERSION}", n.voice).as_bytes());
    Some(h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect())
}

struct Disk {
    dir: PathBuf,
    tag: String,
}
impl Disk {
    fn path(&self, key: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        let h: String = Sha256::digest(key.as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect();
        self.dir.join(format!("{}-{h}.wav", self.tag))
    }
    fn load(&self, key: &str) -> Option<Clip> {
        let bytes = std::fs::read(self.path(key)).ok()?;
        let mut c = crate::sys::wave(&bytes)?;
        c.backend = "neural";
        Some(c)
    }
    fn save(&self, key: &str, clip: &Clip) {
        let p = self.path(key);
        let tmp = p.with_extension("part");
        if std::fs::create_dir_all(&self.dir).is_ok() && std::fs::write(&tmp, wav_bytes(&clip.samples, clip.rate)).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// 16-bit mono PCM WAV.
pub fn wav_bytes(samples: &[i16], rate: u32) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&[1, 0, 1, 0]);
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&[2, 0, 16, 0]);
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

enum Req {
    Speak { job: u64, chunks: Vec<Chunk> },
    Load,
    Phrases(Vec<(String, String)>),
}
enum Out {
    Pcm {
        job: u64,
        rate: u32,
        chunk: usize,
        samples: Vec<i16>,
    },
    Done {
        job: u64,
    },
    Failed {
        job: u64,
        error: String,
    },
    Phrase {
        key: String,
        clip: Clip,
    },
}

/// Generates `chunks` in order and passes trimmed PCM plus the pauses between chunks to `emit`
/// (chunk index, samples). Stops early once `go` turns false.
fn speak_chunks(
    tts: &mut dyn Tts,
    chunks: &[Chunk],
    rate: f32,
    go: Arc<dyn Fn() -> bool + Send + Sync>,
    emit: Arc<dyn Fn(usize, Vec<i16>) + Send + Sync>,
) -> Result<usize, String> {
    let sr = tts.sample_rate();
    let mut total = 0;
    for (k, c) in chunks.iter().enumerate() {
        if !go() {
            break;
        }
        let trim = Arc::new(Mutex::new(Trim::new(sr)));
        let fed = Arc::new(AtomicUsize::new(0));
        let emitted = Arc::new(AtomicUsize::new(0));
        let sink: Sink = {
            let (trim, fed, emitted, go, emit) = (trim.clone(), fed.clone(), emitted.clone(), go.clone(), emit.clone());
            Box::new(move |s: &[f32]| {
                if !go() {
                    return false;
                }
                fed.fetch_add(s.len(), Ordering::Relaxed);
                let mut out = Vec::new();
                if let Ok(mut t) = trim.lock() {
                    t.push(s, &mut out);
                }
                if !out.is_empty() {
                    emitted.fetch_add(out.len(), Ordering::Relaxed);
                    emit(k, out);
                }
                true
            })
        };
        let full = tts.generate(&c.text, c.speed * rate, sink)?;
        if !go() {
            break;
        }
        let mut out = Vec::new();
        if let Ok(mut t) = trim.lock() {
            // Models that never call back (or call back with less) hand over the rest here.
            let fed = fed.load(Ordering::Relaxed);
            if full.len() > fed {
                t.push(&full[fed..], &mut out);
            }
            t.finish(&mut out);
        }
        if k + 1 < chunks.len() {
            out.extend(std::iter::repeat_n(0i16, (c.pause_ms as usize * sr as usize) / 1000));
        }
        total += emitted.load(Ordering::Relaxed) + out.len();
        if !out.is_empty() {
            emit(k, out);
        }
    }
    Ok(total)
}

struct SynthThread {
    load: Loader,
    rx: Receiver<Req>,
    tx: Sender<Out>,
    st: Arc<State>,
    idle: Duration,
    rate: f32,
    prosody: Prosody,
    disk: Option<Disk>,
}
impl SynthThread {
    fn ensure(&mut self, tts: &mut Option<Box<dyn Tts>>) -> Result<(), String> {
        if tts.is_some() {
            return Ok(());
        }
        let n = &self.st.neural;
        n.loading.store(true, Ordering::Release);
        let t = Instant::now();
        let r = (self.load)();
        n.loading.store(false, Ordering::Release);
        let loaded = r?;
        n.load_us.store(t.elapsed().as_micros() as u64, Ordering::Relaxed);
        n.loads.fetch_add(1, Ordering::Relaxed);
        n.rate.store(loaded.sample_rate() as u64, Ordering::Relaxed);
        n.loaded.store(true, Ordering::Release);
        *tts = Some(loaded);
        Ok(())
    }
    fn run(mut self) {
        let mut tts: Option<Box<dyn Tts>> = None;
        let mut last = Instant::now();
        let mut phrases: VecDeque<(String, String)> = VecDeque::new();
        let gap = Duration::from_millis(200);
        loop {
            let wait = match (&tts, phrases.is_empty()) {
                (None, _) => None,
                (Some(_), false) => Some(gap.saturating_sub(last.elapsed())),
                (Some(_), true) => Some(self.idle.saturating_sub(last.elapsed())),
            };
            let req = match wait {
                Some(w) => self.rx.recv_timeout(w),
                None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match req {
                Ok(Req::Load) => {
                    let _ = self.ensure(&mut tts);
                    last = Instant::now();
                }
                Ok(Req::Phrases(p)) => phrases.extend(p),
                Ok(Req::Speak { job, chunks }) => {
                    let st = self.st.clone();
                    if st.neural.job.load(Ordering::Acquire) == job
                        && let Err(error) = self.ensure(&mut tts)
                    {
                        let _ = self.tx.send(Out::Failed { job, error });
                        continue;
                    }
                    if let Some(t) = tts.as_mut().filter(|_| st.neural.job.load(Ordering::Acquire) == job) {
                        let go = {
                            let st = st.clone();
                            Arc::new(move || st.neural.job.load(Ordering::Acquire) == job)
                        };
                        let tx = Mutex::new(self.tx.clone());
                        let rate = t.sample_rate();
                        let emit = Arc::new(move |chunk, samples| {
                            if let Ok(tx) = tx.lock() {
                                let _ = tx.send(Out::Pcm { job, rate, chunk, samples });
                            }
                        });
                        let started = Instant::now();
                        match speak_chunks(t.as_mut(), &chunks, self.rate, go, emit) {
                            Ok(n) => {
                                st.neural.add(started.elapsed(), n as u64 * 1_000_000 / rate.max(1) as u64);
                                let _ = self.tx.send(Out::Done { job });
                            }
                            Err(error) => {
                                let _ = self.tx.send(Out::Failed { job, error });
                            }
                        }
                    } else {
                        let _ = self.tx.send(Out::Done { job });
                    }
                    last = Instant::now();
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let (Some(t), Some((key, text))) = (tts.as_mut(), phrases.front().cloned())
                        && last.elapsed() < self.idle
                    {
                        phrases.pop_front();
                        if let Some(clip) = self.render_phrase(t.as_mut(), &text) {
                            if let Some(d) = &self.disk {
                                d.save(&key, &clip);
                            }
                            let _ = self.tx.send(Out::Phrase { key, clip });
                        }
                    } else if tts.is_some() && last.elapsed() >= self.idle {
                        tts = None;
                        self.st.neural.loaded.store(false, Ordering::Release);
                        self.st.neural.unloads.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    fn render_phrase(&self, t: &mut dyn Tts, text: &str) -> Option<Clip> {
        let chunks = shape::shape(text, 240, &self.prosody);
        let buf = Arc::new(Mutex::new(Vec::new()));
        let b = buf.clone();
        let emit = Arc::new(move |_, s: Vec<i16>| {
            if let Ok(mut b) = b.lock() {
                b.extend(s)
            }
        });
        speak_chunks(t, &chunks, self.rate, Arc::new(|| true), emit).ok()?;
        let samples = std::mem::take(&mut *buf.lock().ok()?);
        (!samples.is_empty()).then(|| Clip {
            samples,
            rate: t.sample_rate(),
            backend: "neural",
        })
    }
}

struct Phrases {
    clips: HashMap<String, Arc<Clip>>,
    bytes: usize,
    cap: usize,
    want: Vec<(String, String)>,
}
impl Phrases {
    fn insert(&mut self, key: String, clip: Clip) {
        let size = clip.samples.len() * 2;
        if self.want.iter().any(|(k, _)| *k == key) && !self.clips.contains_key(&key) && self.bytes + size <= self.cap {
            self.bytes += size;
            self.clips.insert(key, Arc::new(clip));
        }
    }
    fn complete(&self) -> bool {
        self.want.iter().all(|(k, _)| self.clips.contains_key(k))
    }
}

struct Neural {
    req: Sender<Req>,
    out: Receiver<Out>,
    cache: Phrases,
    while_loading: WhileLoading,
    idle: Duration,
    max: usize,
    prosody: Prosody,
    fallback_used: Option<Instant>,
}

impl Neural {
    fn absorb(&mut self, o: Out, st: &State) {
        if let Out::Phrase { key, clip } = o {
            self.cache.insert(key, clip);
            if self.cache.complete() {
                st.primed.store(true, Ordering::Release);
            }
        }
    }
    fn drain(&mut self, st: &State) {
        while let Ok(o) = self.out.try_recv() {
            self.absorb(o, st);
        }
    }
}

pub(crate) fn spawn<B: Synth + 'static>(
    max: usize,
    n: NeuralOptions,
    rate: f64,
    init: impl FnOnce() -> windows::core::Result<B> + Send + 'static,
    load: Loader,
) -> (crate::Speaker, Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let (events, out) = mpsc::channel();
    let state = Arc::<State>::default();
    let shared = state.clone();
    std::thread::spawn(move || {
        crate::sys::raise_thread_priority();
        let mut worker = Worker {
            rx,
            events,
            state: shared.clone(),
            queue: VecDeque::new(),
            discard: VecDeque::new(),
            duck: false,
            quit: false,
        };
        let disk = n.cache_dir.clone().and_then(|dir| cache_tag(&n, rate).map(|tag| Disk { dir, tag }));
        let mut want: Vec<(String, String)> = Vec::new();
        for p in PHRASES.iter().map(|s| s.to_string()).chain(n.phrases.iter().cloned()) {
            let key = shape::phrase_key(&p);
            if !want.iter().any(|(k, _)| *k == key) {
                let text = if p.ends_with(['.', '?', '!']) { p } else { format!("{p}.") };
                want.push((key, text));
            }
        }
        let mut cache = Phrases {
            clips: HashMap::new(),
            bytes: 0,
            cap: n.cache_cap,
            want: want.clone(),
        };
        if let Some(d) = &disk {
            for (k, _) in &want {
                if let Some(c) = d.load(k) {
                    cache.insert(k.clone(), c);
                }
            }
        }
        if cache.complete() {
            shared.primed.store(true, Ordering::Release);
        }
        let (req, req_rx) = mpsc::channel();
        let (out_tx, out_rx) = mpsc::channel();
        let missing: Vec<(String, String)> = want.into_iter().filter(|(k, _)| !cache.clips.contains_key(k)).collect();
        if !missing.is_empty() {
            let _ = req.send(Req::Phrases(missing));
        }
        if n.load_at_start {
            let _ = req.send(Req::Load);
        }
        let synth = SynthThread {
            load,
            rx: req_rx,
            tx: out_tx,
            st: shared.clone(),
            idle: n.idle_unload,
            rate: rate.clamp(0.5, 2.) as f32,
            prosody: n.prosody,
            disk,
        };
        let synth = std::thread::spawn(move || synth.run());
        let mut nn = Neural {
            req,
            out: out_rx,
            cache,
            while_loading: n.while_loading,
            idle: n.idle_unload,
            max,
            prosody: n.prosody,
            fallback_used: None,
        };
        match init() {
            Ok(mut b) => worker.run_neural(&mut b, &mut nn),
            Err(e) => {
                while let Ok(cmd) = worker.rx.recv() {
                    if let crate::Command::Say(j, _) = cmd {
                        worker.fail(j.id, &e)
                    }
                }
            }
        }
        drop(nn);
        let _ = synth.join();
    });
    (crate::Speaker { tx, state }, out)
}

impl Worker {
    fn fail_msg(&self, id: u64, error: String) {
        let _ = self.events.send(Event::Failed {
            id,
            at: Instant::now(),
            error,
        });
    }

    fn run_neural<B: Synth>(&mut self, b: &mut B, nn: &mut Neural) {
        let mut device: Option<(u32, B::Output)> = None;
        while !self.quit {
            while let Some(job) = self.discard.pop_front() {
                self.stopped(job.id, 0);
            }
            nn.drain(&self.state);
            if self.queue.is_empty() {
                let wait = (!self.state.primed.load(Ordering::Acquire) || nn.fallback_used.is_some()).then_some(Duration::from_millis(250));
                let c = match wait {
                    Some(w) => self.rx.recv_timeout(w),
                    None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match c {
                    Ok(c) => {
                        self.command(c, false);
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if nn.fallback_used.is_some_and(|t| t.elapsed() >= nn.idle) {
                            b.release();
                            nn.fallback_used = None;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                continue;
            }
            let Some(job) = self.queue.pop_front() else { continue };
            let id = job.id;
            let chunks = shape::shape(&job.text, nn.max, &nn.prosody);
            if chunks.is_empty() || self.interrupted(Duration::ZERO) {
                self.stopped(id, 0);
                continue;
            }
            let chars: usize = chunks.iter().map(|c| c.text.chars().count()).sum();
            let now = Instant::now();
            let hit = nn.cache.clips.get(&shape::phrase_key(&job.text)).cloned();
            let loaded = self.state.neural.loaded.load(Ordering::Acquire);
            let result: Result<Option<usize>, String> = if let Some(clip) = hit {
                self.play_clip(b, &mut device, id, &clip, chars, Duration::ZERO, true)
            } else if !loaded && nn.while_loading == WhileLoading::Windows {
                let _ = nn.req.send(Req::Load);
                let plain = shape::strip_marks(&hygiene::clean(&shape::protect(&job.text), nn.max));
                nn.fallback_used = Some(Instant::now());
                match b.synth(&plain) {
                    Ok(c) => self.play_clip(b, &mut device, id, &Arc::new(c), chars, now.elapsed(), false),
                    Err(e) => Err(e.to_string()),
                }
            } else {
                self.stream(b, &mut device, nn, id, &chunks)
            };
            self.state.neural.job.store(0, Ordering::Release);
            let stopped = device.as_mut().map(|(_, d)| d.stop()).unwrap_or(Ok(()));
            self.state.speaking.store(false, Ordering::Release);
            match result.and_then(|r| stopped.map(|_| r).map_err(|e| e.to_string())) {
                Ok(Some(n)) => self.stopped(id, n),
                Ok(None) => {
                    let _ = self.events.send(Event::Finished { id, at: Instant::now() });
                }
                Err(e) => {
                    device = None;
                    self.fail_msg(id, e)
                }
            }
        }
    }

    fn ensure_device<B: Synth>(b: &mut B, device: &mut Option<(u32, B::Output)>, rate: u32) -> Result<(), String> {
        if !matches!(device, Some((r, _)) if *r == rate) {
            *device = Some((rate, b.open(rate).map_err(|e| e.to_string())?));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn play_clip<B: Synth>(
        &mut self,
        b: &mut B,
        device: &mut Option<(u32, B::Output)>,
        id: u64,
        clip: &Arc<Clip>,
        chars: usize,
        synthesis: Duration,
        cached: bool,
    ) -> Result<Option<usize>, String> {
        Self::ensure_device(b, device, clip.rate)?;
        let Some((_, d)) = device else { return Ok(Some(0)) };
        self.play(d, id, clip, chars, synthesis, cached).map_err(|e| e.to_string())
    }

    /// Plays audio as the synthesis thread produces it.
    fn stream<B: Synth>(
        &mut self,
        b: &mut B,
        device: &mut Option<(u32, B::Output)>,
        nn: &mut Neural,
        id: u64,
        chunks: &[Chunk],
    ) -> Result<Option<usize>, String> {
        let t0 = Instant::now();
        self.state.neural.job.store(id, Ordering::Release);
        nn.req
            .send(Req::Speak {
                job: id,
                chunks: chunks.to_vec(),
            })
            .map_err(|_| "synthesis thread stopped".to_string())?;
        let chars: Vec<usize> = chunks.iter().map(|c| c.text.chars().count()).collect();
        let mut buf: VecDeque<i16> = VecDeque::new();
        let (mut done, mut started) = (false, false);
        let (mut rate, mut received, mut written) = (0, 0usize, 0usize);
        let mut bounds: Vec<(usize, usize)> = Vec::new();
        let spoken = |played: usize, bounds: &[(usize, usize)]| -> usize {
            let Some(i) = bounds.iter().rposition(|(s, _)| *s <= played) else {
                return 0;
            };
            let (start, k) = bounds[i];
            let before: usize = chars[..k].iter().sum();
            let part = match bounds.get(i + 1) {
                Some((end, _)) if *end > start => chars[k] * (played - start) / (end - start),
                _ => 0,
            };
            before + part
        };
        loop {
            while let Ok(o) = nn.out.try_recv() {
                match o {
                    Out::Pcm {
                        job,
                        rate: r,
                        chunk,
                        samples,
                    } if job == id => {
                        rate = r;
                        if bounds.last().is_none_or(|b| b.1 != chunk) {
                            bounds.push((received, chunk));
                        }
                        received += samples.len();
                        buf.extend(samples);
                    }
                    Out::Done { job } if job == id => done = true,
                    Out::Failed { job, error } if job == id => return Err(error),
                    other => nn.absorb(other, &self.state),
                }
            }
            if !started && buf.is_empty() {
                if done {
                    return Ok(Some(0));
                }
                if self.interrupted(Duration::from_millis(2)) {
                    return Ok(Some(0));
                }
                continue;
            }
            if !started {
                Self::ensure_device(b, device, rate)?;
            }
            let Some((_, d)) = device.as_mut() else { return Ok(Some(0)) };
            let (n, pending) = d.write(buf.make_contiguous(), self.duck).map_err(|e| e.to_string())?;
            buf.drain(..n);
            let played = written.saturating_sub(pending);
            if !started && n > 0 {
                started = true;
                self.state.speaking.store(true, Ordering::Release);
                let at = Instant::now();
                d.start().map_err(|e| e.to_string())?;
                let _ = self.events.send(Event::Started {
                    id,
                    at,
                    synthesis: t0.elapsed(),
                    cached: false,
                    backend: "neural",
                });
            }
            if done && buf.is_empty() && n == 0 && played == written {
                return Ok(None);
            }
            written += n;
            if self.interrupted(Duration::from_millis(4)) {
                let total: usize = chars.iter().sum();
                let s = spoken(played, &bounds);
                return Ok(Some(s.min(total)));
            }
        }
    }
}

/// Result of an offline render.
pub struct Rendered {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub load: Duration,
    pub synth: Duration,
    /// Time from the start of synthesis to the first PCM of the first chunk.
    pub first_audio: Duration,
    pub chunks: Vec<Chunk>,
}

/// Loads the model, shapes `text` and renders it to PCM without touching any audio device.
pub fn render(n: &NeuralOptions, rate: f64, max_chars: usize, text: &str) -> Result<Rendered, String> {
    let t = Instant::now();
    let mut tts = loader(n)()?;
    let load = t.elapsed();
    render_with(tts.as_mut(), rate, max_chars, text, &n.prosody).map(|mut r| {
        r.load = load;
        r
    })
}

pub(crate) fn render_with(tts: &mut dyn Tts, rate: f64, max_chars: usize, text: &str, p: &Prosody) -> Result<Rendered, String> {
    let chunks = shape::shape(text, max_chars, p);
    let buf = Arc::new(Mutex::new((Vec::new(), None::<Duration>)));
    let t = Instant::now();
    let b = buf.clone();
    let emit = Arc::new(move |_, s: Vec<i16>| {
        if let Ok(mut b) = b.lock() {
            b.1.get_or_insert(t.elapsed());
            b.0.extend(s)
        }
    });
    speak_chunks(tts, &chunks, rate.clamp(0.5, 2.) as f32, Arc::new(|| true), emit)?;
    let synth = t.elapsed();
    let (samples, first) = std::mem::take(&mut *buf.lock().map_err(|_| "poisoned")?);
    Ok(Rendered {
        samples,
        sample_rate: tts.sample_rate(),
        load: Duration::ZERO,
        synth,
        first_audio: first.unwrap_or(synth),
        chunks,
    })
}

/// Installed neural voices, for listing.
#[derive(Debug, serde::Serialize)]
pub struct NeuralVoice {
    pub backend: &'static str,
    pub model: String,
    pub path: String,
    pub engine: manifest::Kind,
    pub id: String,
    pub sid: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gender: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    pub sample_rate: u32,
    pub licence: String,
    pub megabytes: f64,
}

pub fn installed_voices(root: &Path) -> Vec<NeuralVoice> {
    manifest::installed(root)
        .into_iter()
        .flat_map(|(path, m)| {
            m.voices
                .iter()
                .map(|v| NeuralVoice {
                    backend: "neural",
                    model: m.name.clone(),
                    path: path.to_string_lossy().into_owned(),
                    engine: m.engine,
                    id: v.id.clone(),
                    sid: v.sid,
                    name: v.name.clone(),
                    gender: v.gender.clone(),
                    accent: v.accent.clone(),
                    sample_rate: m.sample_rate,
                    licence: m.licence.clone(),
                    megabytes: (m.total_bytes() as f64 / 1e6 * 10.).round() / 10.,
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
mod tests;
