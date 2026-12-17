//! The core thread: owns the speech backend, the release gate, the Claude Code bridge and the
//! clause bookkeeping, and pushes what to show to the pop-up (or the console).

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::backend::{BackendMsg, LocalBackend, SpeechBackend};
use crate::brain::{Brain, BrainConfig, BrainEvent, PERCEIVE};
use crate::eleven::{ElevenBackend, ElevenOpts};
use crate::intent::{self, Intent};
use crate::listen::{Cut, Heard, ListenOpts};
use crate::release::{Gate, ReleaseOpts, Released};
use crate::segment::Segmenter;
use crate::stt::{ModelFiles, SttOpts};
use crate::sys::{PopupHandle, UiState};
use crate::timing;

pub enum Ev {
    /// 16 kHz mono samples and the instant the last one was captured.
    Audio(Vec<f32>, Instant),
    Toggle,
    Cancel,
    Quit,
    /// One typed instruction (`--text`).
    Line(String, Instant),
    /// stdin closed or the WAV file has been played.
    InputDone,
    Brain(BrainEvent, Instant),
    Backend(BackendMsg),
}

#[derive(Clone, Debug)]
pub enum Input {
    Mic,
    Wav(PathBuf),
    Text,
}

#[derive(Clone, Debug)]
pub enum SttChoice {
    Local {
        model_dir: PathBuf,
        stt: SttOpts,
        listen: ListenOpts,
    },
    Eleven(ElevenOpts),
}

/// Builds the selected speech backend (loads the model, or checks the cloud key).
pub fn make_backend(stt: &SttChoice, tx: Sender<Ev>) -> Result<Box<dyn SpeechBackend>, String> {
    match stt.clone() {
        SttChoice::Local { model_dir, stt, listen } => ModelFiles::find(&model_dir)
            .and_then(|f| LocalBackend::new(&f, &stt, listen, tx))
            .map(|b| Box::new(b) as Box<dyn SpeechBackend>),
        SttChoice::Eleven(eo) => ElevenBackend::new(eo, tx).map(|b| Box::new(b) as Box<dyn SpeechBackend>),
    }
}

pub struct CoreOpts {
    pub input: Input,
    pub stt: SttChoice,
    pub release: ReleaseOpts,
    pub brain: Option<BrainConfig>,
    /// `listen` mode: print partials and clauses with timings to the console.
    pub console_transcripts: bool,
    /// Snapshot through the session when listening starts.
    pub perceive: bool,
    /// Allow window titles in recogniser keyterms.
    pub keyterm_titles: bool,
    /// Start listening as soon as the model is loaded (mic `listen` mode).
    pub autostart: bool,
}

struct Clause {
    id: u64,
    text: String,
    stable: Instant,
    speech_end: Option<Instant>,
    sent: Option<Instant>,
    took: Option<Instant>,
    first_tool: bool,
    done: bool,
}

#[derive(Default)]
struct Counters {
    recognised: u64,
    released: u64,
    held: u64,
    stops: u64,
    corrections: u64,
    premature: u64,
}

struct Core {
    o: CoreOpts,
    tx: Sender<Ev>,
    popup: Option<PopupHandle>,
    ui: UiState,
    ui_printed: UiState,
    last_activity: Instant,
    backend: Option<Box<dyn SpeechBackend>>,
    gate: Gate,
    listening: bool,
    capture: Option<crate::audio::Capture>,
    brain: Option<Brain>,
    brain_spawned: Option<Instant>,
    brain_ready: bool,
    primed: bool,
    perceiving: bool,
    input_started: bool,
    input_done: Option<Instant>,
    clauses: Vec<Clause>,
    next_id: u64,
    utt_start: Option<Instant>,
    first_words_logged: bool,
    last_release: Option<Instant>,
    n: Counters,
}

fn ms_between(a: Instant, b: Instant) -> f64 {
    (b.saturating_duration_since(a).as_secs_f64() * 10_000.0).round() / 10.0
}

pub fn run(o: CoreOpts, tx: Sender<Ev>, rx: Receiver<Ev>, popup: Option<PopupHandle>, hint: String) {
    let release = o.release;
    let mut c = Core {
        o,
        tx: tx.clone(),
        popup,
        ui: UiState {
            hint,
            ..Default::default()
        },
        ui_printed: UiState::default(),
        last_activity: Instant::now(),
        backend: None,
        gate: Gate::new(release),
        listening: false,
        capture: None,
        brain: None,
        brain_spawned: None,
        brain_ready: false,
        primed: false,
        perceiving: false,
        input_started: false,
        input_done: None,
        clauses: Vec::new(),
        next_id: 1,
        utt_start: None,
        first_words_logged: false,
        last_release: None,
        n: Counters::default(),
    };
    timing::event(
        "startup",
        Instant::now(),
        json!({ "input": format!("{:?}", c.o.input), "stt": match &c.o.stt { SttChoice::Local { .. } => "local", SttChoice::Eleven(_) => "elevenlabs" } }),
    );

    // Claude Code first: it warms up while the speech model loads.
    match c.o.brain.clone() {
        Some(cfg) => {
            let t = Instant::now();
            match Brain::spawn(&cfg, tx.clone()) {
                Ok(b) => {
                    c.brain = Some(b);
                    c.brain_spawned = Some(t);
                    timing::event("brain_spawned", Instant::now(), json!({ "model": cfg.model }));
                    c.set_status("Starting Claude Code");
                }
                Err(e) => c.set_status(&format!("Claude Code did not start: {e}")),
            }
        }
        None => c.primed = true,
    }

    if !matches!(c.o.input, Input::Text) {
        let t = Instant::now();
        c.set_status("Loading the speech model");
        c.flush_ui();
        let made = make_backend(&c.o.stt, tx.clone());
        match made {
            Ok(b) => {
                timing::event(
                    "model_loaded",
                    Instant::now(),
                    json!({ "backend": b.name(), "load_ms": ms_between(t, Instant::now()) }),
                );
                c.backend = Some(b);
                if c.brain.is_none() {
                    c.set_status("Ready");
                }
            }
            Err(e) => {
                c.set_status(&format!("Speech backend failed: {e}"));
                eprintln!("speech backend failed: {e}");
            }
        }
    }
    c.maybe_start_input();
    if c.o.autostart {
        c.toggle();
    }
    c.flush_ui();

    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Ev::Quit) => break,
            Ok(ev) => c.handle(ev),
            Err(RecvTimeoutError::Timeout) => c.tick(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if c.should_exit() {
            break;
        }
        c.flush_ui();
    }
    let s = &c.n;
    timing::event(
        "summary",
        Instant::now(),
        json!({ "recognised": s.recognised, "released": s.released, "held_by_gate": s.held, "stop_interruptions": s.stops, "corrections": s.corrections, "premature_releases": s.premature }),
    );
    if c.o.console_transcripts {
        eprintln!(
            "\nclauses recognised {}, released {}, held by the gate {}, stops {}, corrections {}, premature releases {}",
            s.recognised, s.released, s.held, s.stops, s.corrections, s.premature
        );
    }
    c.capture = None;
    c.brain = None;
    if let Some(p) = &c.popup {
        p.close();
    }
}

impl Core {
    fn set_status(&mut self, s: &str) {
        self.ui.status = s.to_string();
        self.last_activity = Instant::now();
    }

    fn busy(&self) -> bool {
        self.perceiving || self.clauses.iter().any(|c| c.sent.is_some() && !c.done)
    }

    fn flush_ui(&mut self) {
        self.ui.busy = self.busy();
        self.ui.listening = self.listening;
        let recent = self.last_activity.elapsed() < Duration::from_secs(6);
        self.ui.visible = self.listening || self.ui.busy || recent || self.o.console_transcripts;
        if let Some(p) = &self.popup {
            let mut s = self.ui.clone();
            if self.listening
                && let Some(k) = s.hint.strip_suffix(" to talk")
            {
                s.hint = format!("{k} to stop");
            }
            p.update(move |u| *u = s);
        }
        if self.popup.is_none() || self.o.console_transcripts {
            if self.ui.status != self.ui_printed.status && !self.ui.status.is_empty() {
                eprintln!("[status]  {}", self.ui.status);
            }
            if !self.o.console_transcripts
                && timing::debug_transcripts()
                && self.ui.partial != self.ui_printed.partial
                && !self.ui.partial.is_empty()
            {
                eprintln!("[heard]   {}", self.ui.partial);
            }
        }
        self.ui_printed = self.ui.clone();
    }

    fn should_exit(&self) -> bool {
        let Some(done) = self.input_done else { return false };
        if matches!(self.o.input, Input::Mic) {
            return false;
        }
        let idle = !self.busy() && !self.gate.has_held();
        (idle && done.elapsed() > Duration::from_millis(1500)) || done.elapsed() > Duration::from_secs(90)
    }

    /// WAV and text input start once Claude Code has answered the priming turn, so measured
    /// turns are warm ones.
    fn maybe_start_input(&mut self) {
        if self.input_started || !self.primed {
            return;
        }
        match self.o.input.clone() {
            Input::Mic => {
                self.input_started = true;
                if self.backend.is_some() {
                    self.set_status("Ready");
                }
            }
            Input::Wav(path) => {
                let Some(b) = self.backend.as_mut() else { return };
                self.input_started = true;
                if let Err(e) = b.start() {
                    self.set_status(&e);
                    return;
                }
                self.listening = true;
                timing::event("listen_start", Instant::now(), json!({ "source": "wav" }));
                self.perceive();
                let tx = self.tx.clone();
                let _ = std::thread::Builder::new().name("wav".into()).spawn(move || play_wav(&path, &tx));
            }
            Input::Text => {
                self.input_started = true;
                self.set_status("Ready: type an instruction per line");
                let tx = self.tx.clone();
                let _ = std::thread::Builder::new().name("stdin".into()).spawn(move || {
                    let stdin = std::io::stdin();
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match std::io::BufRead::read_line(&mut stdin.lock(), &mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let t = line.trim();
                                if !t.is_empty() && tx.send(Ev::Line(t.to_string(), Instant::now())).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    let _ = tx.send(Ev::InputDone);
                });
            }
        }
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Audio(samples, at) => self.on_audio(&samples, at),
            Ev::Toggle => self.toggle(),
            Ev::Cancel => {
                timing::event("cancel_key", Instant::now(), json!({}));
                self.n.stops += 1;
                self.cancel("Cancelled");
            }
            Ev::Line(text, at) => self.on_line(&text, at),
            Ev::InputDone => {
                let heard = self.backend.as_mut().map(|b| b.stop()).unwrap_or_default();
                for h in heard {
                    self.on_heard(h);
                }
                self.release_all(Instant::now());
                if self.listening && !matches!(self.o.input, Input::Mic) {
                    self.listening = false;
                    timing::event("listen_stop", Instant::now(), json!({}));
                }
                self.input_done = Some(Instant::now());
            }
            Ev::Brain(e, at) => self.on_brain(e, at),
            Ev::Backend(m) => {
                let heard = self.backend.as_mut().map(|b| b.on_message(m)).unwrap_or_default();
                for h in heard {
                    self.on_heard(h);
                }
            }
            Ev::Quit => {}
        }
    }

    fn tick(&mut self) {
        if !self.listening {
            return;
        }
        if let Some(b) = self.backend.as_ref() {
            let r = self.gate.tick(b.silence_ms(), b.speaking(), Instant::now());
            for x in r {
                self.release(x);
            }
        }
    }

    fn toggle(&mut self) {
        if !matches!(self.o.input, Input::Mic) {
            return;
        }
        if self.listening {
            self.capture = None;
            self.listening = false;
            let heard = self.backend.as_mut().map(|b| b.stop()).unwrap_or_default();
            for h in heard {
                self.on_heard(h);
            }
            self.release_all(Instant::now());
            self.ui.partial.clear();
            timing::event("listen_stop", Instant::now(), json!({}));
            self.set_status(if self.busy() { "Working" } else { "Not listening" });
            return;
        }
        let Some(b) = self.backend.as_mut() else {
            self.set_status("Speech model is not loaded yet");
            return;
        };
        if let Err(e) = b.start() {
            self.set_status(&e);
            return;
        }
        match crate::audio::start(self.tx.clone()) {
            Ok(cap) => {
                timing::event(
                    "listen_start",
                    Instant::now(),
                    json!({ "source": "mic", "device_rate": cap.native_rate, "channels": cap.channels }),
                );
                self.set_status(&format!("Listening on {}", cap.device));
                self.capture = Some(cap);
                self.listening = true;
                self.utt_start = None;
                self.first_words_logged = false;
                self.perceive();
            }
            Err(e) => self.set_status(&format!("Microphone failed: {e}")),
        }
    }

    /// Speculate on perception: while the user is still saying the first words, have the
    /// session read the screen. The outline then sits in context when the first clause lands.
    fn perceive(&mut self) {
        if !self.o.perceive || !self.primed || self.busy() {
            return;
        }
        if let Some(b) = self.brain.as_mut()
            && b.send(PERCEIVE).is_ok()
        {
            self.perceiving = true;
            timing::event("perceive_sent", Instant::now(), json!({}));
        }
    }

    fn on_audio(&mut self, samples: &[f32], at: Instant) {
        if !self.listening {
            return;
        }
        let Some(b) = self.backend.as_mut() else { return };
        let heard = b.push(samples, at);
        for h in heard {
            self.on_heard(h);
        }
        if let Some(b) = self.backend.as_ref() {
            let r = self.gate.tick(b.silence_ms(), b.speaking(), Instant::now());
            for x in r {
                self.release(x);
            }
        }
    }

    fn show_words(&mut self, pending: String) {
        if !pending.is_empty() && !self.first_words_logged {
            self.first_words_logged = true;
            let now = Instant::now();
            let since = self.utt_start.map(|s| ms_between(s, now));
            timing::event("first_partial", now, json!({ "since_speech_start_ms": since, "text": pending }));
            if self.o.console_transcripts {
                eprintln!(
                    "[first words +{} ms after speech start] {pending}",
                    since.map_or("?".into(), |v| format!("{v:.0}"))
                );
            }
        } else if self.o.console_transcripts && !pending.is_empty() && pending != self.ui.partial {
            eprintln!("[partial] {pending}");
        }
        self.ui.partial = pending;
    }

    fn on_heard(&mut self, h: Heard) {
        let now = Instant::now();
        match h {
            Heard::SpeechStart(t) => {
                if self.utt_start.is_none() {
                    self.utt_start = Some(t);
                    self.first_words_logged = false;
                    timing::event("speech_start", t, json!({}));
                }
            }
            Heard::Partial(p) => self.show_words(p),
            Heard::Error(e) => {
                timing::event("backend_error", now, json!({ "detail": e }));
                self.set_status(&e);
            }
            Heard::Final { released, text } => {
                let same = crate::eleven::same_words(&released, &text);
                timing::event("final_text", now, json!({ "matches_released": same, "text": text }));
                if self.o.console_transcripts && !same {
                    eprintln!("[final]   {text}    (differs from what was released early)");
                }
            }
            Heard::Clause {
                text,
                cut,
                speech_end,
                stable_ms,
            } => {
                self.n.recognised += 1;
                let since_end = speech_end.map(|e| ms_between(e, now));
                timing::event(
                    "clause_stable",
                    now,
                    json!({
                        "cut": cut.as_str(),
                        "words": text.split_whitespace().count(),
                        "since_speech_start_ms": self.utt_start.map(|s| ms_between(s, now)),
                        "since_speech_end_ms": since_end,
                        "stable_ms": stable_ms,
                        "text": text,
                    }),
                );
                if self.o.console_transcripts {
                    eprintln!(
                        "[clause]  {text}    (cut by {}, {} ms after the last word)",
                        cut.as_str(),
                        since_end.map_or("-".into(), |v| format!("{v:.0}"))
                    );
                }
                if cut == Cut::Joiner {
                    self.utt_start = Some(now);
                    self.first_words_logged = true;
                } else {
                    self.utt_start = None;
                    self.first_words_logged = false;
                    self.ui.partial.clear();
                }
                self.on_clause(text, cut, speech_end, stable_ms);
            }
        }
    }

    fn on_line(&mut self, line: &str, at: Instant) {
        timing::event("speech_start", at, json!({ "source": "text" }));
        let mut seg = Segmenter::new();
        let norm = crate::stt::normalise(line);
        let mut parts: Vec<(String, Cut)> = seg.on_partial(&norm).into_iter().map(|p| (p, Cut::Joiner)).collect();
        parts.extend(seg.on_segment_end(&norm).map(|p| (p, Cut::Flush)));
        for (text, cut) in parts {
            self.n.recognised += 1;
            timing::event(
                "clause_stable",
                Instant::now(),
                json!({ "cut": "text", "words": text.split_whitespace().count(), "text": text }),
            );
            self.ui.partial = text.clone();
            self.on_clause(text, cut, None, None);
        }
        // Typed input has no pauses: an utterance ends with the line.
        self.release_all(Instant::now());
    }

    fn note_premature(&mut self, kind: &str) {
        if let Some(t) = self.last_release
            && t.elapsed() < Duration::from_secs(5)
        {
            self.n.premature += 1;
            timing::event(
                "premature_release",
                Instant::now(),
                json!({ "followed_by": kind, "since_release_ms": ms_between(t, Instant::now()) }),
            );
        }
    }

    fn on_clause(&mut self, text: String, cut: Cut, speech_end: Option<Instant>, stable_ms: Option<f64>) {
        let now = Instant::now();
        match intent::classify(&text) {
            Intent::Stop => {
                self.n.stops += 1;
                self.note_premature("stop");
                timing::event(
                    "stop_local",
                    now,
                    json!({ "since_speech_end_ms": speech_end.map(|e| ms_between(e, now)) }),
                );
                if self.o.console_transcripts {
                    eprintln!("[stop]    handled locally");
                }
                self.cancel("Stopped");
            }
            Intent::Correction(rest) => {
                self.n.corrections += 1;
                self.note_premature("correction");
                self.cancel("Correcting");
                self.offer(format!("Correction: {rest}"), cut, speech_end, stable_ms);
            }
            Intent::Command(t) => self.offer(t, cut, speech_end, stable_ms),
        }
    }

    fn offer(&mut self, text: String, cut: Cut, speech_end: Option<Instant>, stable_ms: Option<f64>) {
        let now = Instant::now();
        let (released, hold) = self.gate.offer(text, cut, speech_end, stable_ms, now);
        if let Some(h) = hold {
            self.n.held += 1;
            timing::event("clause_held", now, json!({ "reason": h.as_str() }));
            if self.o.console_transcripts {
                eprintln!("[held]    {} (waits for more speech or a longer pause)", h.as_str());
            }
        }
        for r in released {
            self.release(r);
        }
    }

    fn release_all(&mut self, now: Instant) {
        for r in self.gate.flush(now) {
            self.release(r);
        }
    }

    fn release(&mut self, r: Released) {
        let now = Instant::now();
        let id = self.next_id;
        self.next_id += 1;
        self.n.released += 1;
        self.last_release = Some(now);
        let since_end = r.speech_end.map(|e| ms_between(e, now));
        timing::event(
            "clause_released",
            now,
            json!({ "clause": id, "signal": r.signal, "held": r.held.map(|h| h.as_str()), "held_ms": r.held_ms, "since_speech_end_ms": since_end, "text": r.text }),
        );
        if self.o.console_transcripts {
            eprintln!(
                "[release] {}    ({}, {} ms after the last word)",
                r.text,
                r.signal,
                since_end.map_or("-".into(), |v| format!("{v:.0}"))
            );
        }
        self.send(Clause {
            id,
            text: r.text,
            stable: now,
            speech_end: r.speech_end,
            sent: None,
            took: None,
            first_tool: false,
            done: false,
        });
    }

    fn send(&mut self, mut c: Clause) {
        let Some(b) = self.brain.as_mut() else {
            if !self.o.console_transcripts {
                self.set_status(&format!("Heard: {}", c.text));
            }
            return;
        };
        match b.send(&c.text) {
            Ok(()) => {
                let now = Instant::now();
                timing::event(
                    "sent",
                    now,
                    json!({ "clause": c.id, "since_stable_ms": ms_between(c.stable, now), "text": c.text }),
                );
                c.sent = Some(now);
                self.set_status("Thinking");
                self.clauses.push(c);
            }
            Err(e) => self.set_status(&format!("Could not reach Claude Code: {e}")),
        }
    }

    /// Local interruption: drop held clauses, interrupt the running turn, forget queued ones.
    fn cancel(&mut self, label: &str) {
        let dropped = self.gate.clear();
        let active = self.busy();
        if active && let Some(b) = self.brain.as_mut() {
            match b.interrupt() {
                Ok(()) => timing::event("interrupt_sent", Instant::now(), json!({ "dropped_held": dropped })),
                Err(e) => eprintln!("interrupt failed: {e}"),
            }
        }
        let now = Instant::now();
        for c in self.clauses.iter_mut().filter(|c| !c.done) {
            c.done = true;
            timing::event(
                "turn_end",
                now,
                json!({ "clause": c.id, "cancelled": true, "since_sent_ms": c.sent.map(|s| ms_between(s, now)) }),
            );
        }
        self.clauses.clear();
        self.perceiving = false;
        self.set_status(label);
    }

    fn on_brain(&mut self, e: BrainEvent, at: Instant) {
        match e {
            BrainEvent::Ready { model, tools, mcp } => {
                if !self.brain_ready {
                    self.brain_ready = true;
                    let sky: Vec<&String> = tools.iter().filter(|t| t.starts_with("mcp__skyclimb__")).collect();
                    timing::event(
                        "brain_init",
                        at,
                        json!({ "since_spawn_ms": self.brain_spawned.map(|s| ms_between(s, at)), "model": model, "tools": sky, "mcp": mcp }),
                    );
                    if sky.is_empty() {
                        self.set_status(&format!("skyclimb MCP server not connected ({mcp})"));
                    }
                }
            }
            BrainEvent::Took(text) => {
                if let Some(c) = self.clauses.iter_mut().find(|c| c.took.is_none() && !c.done && c.text == text) {
                    c.took = Some(at);
                    timing::event(
                        "taken",
                        at,
                        json!({ "clause": c.id, "since_sent_ms": c.sent.map(|s| ms_between(s, at)) }),
                    );
                }
            }
            BrainEvent::ToolStart(name) => {
                for c in self.clauses.iter_mut().filter(|c| c.took.is_some() && !c.first_tool && !c.done) {
                    c.first_tool = true;
                    timing::event(
                        "first_tool_call",
                        at,
                        json!({
                            "clause": c.id,
                            "tool": name,
                            "since_sent_ms": c.sent.map(|s| ms_between(s, at)),
                            "since_released_ms": ms_between(c.stable, at),
                            "since_speech_end_ms": c.speech_end.map(|s| ms_between(s, at)),
                        }),
                    );
                }
                let short = name.strip_prefix("mcp__skyclimb__").unwrap_or(&name).to_string();
                self.set_status(&format!("Calling {short}"));
            }
            BrainEvent::ToolCall(summary) => self.set_status(&summary),
            BrainEvent::Outline(text) => {
                let terms = crate::eleven::keyterms_from_outline(&text, self.o.keyterm_titles);
                if let Some(b) = self.backend.as_mut() {
                    let r = b.set_keyterms(&terms);
                    timing::event(
                        "keyterms",
                        at,
                        json!({ "offered": terms.len(), "used": r.as_ref().ok(), "note": r.err() }),
                    );
                }
            }
            BrainEvent::TurnEnd { text, is_error, cancelled } => {
                if !self.primed {
                    self.primed = true;
                    timing::event(
                        "primed",
                        at,
                        json!({ "since_spawn_ms": self.brain_spawned.map(|s| ms_between(s, at)), "is_error": is_error }),
                    );
                    if is_error {
                        self.set_status(&format!("Claude Code priming failed: {}", one_line(&text)));
                    } else if self.ui.status.starts_with("Starting") || self.ui.status.starts_with("Loading") || self.ui.status == "Ready" {
                        self.set_status(if self.backend.is_some() || matches!(self.o.input, Input::Text) {
                            "Ready"
                        } else {
                            "Loading the speech model"
                        });
                    }
                    self.maybe_start_input();
                    return;
                }
                let was_perceiving = self.perceiving;
                self.perceiving = false;
                let mut ended = 0;
                for c in self.clauses.iter_mut().filter(|c| c.took.is_some() && !c.done) {
                    c.done = true;
                    ended += 1;
                    timing::event(
                        "turn_end",
                        at,
                        json!({
                            "clause": c.id,
                            "cancelled": cancelled,
                            "is_error": is_error,
                            "since_sent_ms": c.sent.map(|s| ms_between(s, at)),
                            "since_released_ms": ms_between(c.stable, at),
                            "reply": text,
                        }),
                    );
                }
                self.clauses.retain(|c| !c.done);
                if was_perceiving && ended == 0 {
                    timing::event("perceive_done", at, json!({}));
                    if self.ui.status.starts_with("Calling")
                        || self.ui.status.starts_with("Reading")
                        || self.ui.status.starts_with("Listing")
                    {
                        self.set_status(if self.listening { "Listening" } else { "Ready" });
                    }
                    return;
                }
                if !cancelled {
                    let t = one_line(&text);
                    self.set_status(if t.is_empty() { "Done" } else { &t });
                }
            }
            BrainEvent::Exited(msg) => {
                timing::event("brain_exit", at, json!({ "detail": msg }));
                if msg.starts_with("Claude Code exited") {
                    self.brain = None;
                    self.set_status("Claude Code stopped");
                }
            }
        }
    }
}

fn one_line(s: &str) -> String {
    let first = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut t: String = first.chars().take(140).collect();
    if first.chars().count() > 140 {
        t.push('\u{2026}');
    }
    t
}

/// Plays a WAV file into the pipeline in 20 ms steps at real-time pace, like a microphone, with
/// 1.5 s of silence after it.
pub fn play_wav(path: &std::path::Path, tx: &Sender<Ev>) {
    let audio = match crate::eval::load_wav_16k(path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            let _ = tx.send(Ev::InputDone);
            return;
        }
    };
    let mut feed = vec![0.0f32; 4800];
    feed.extend_from_slice(&audio);
    feed.extend(std::iter::repeat_n(0.0, 24_000));
    let start = Instant::now();
    for (i, chunk) in feed.chunks(320).enumerate() {
        let due = start + Duration::from_millis(20 * (i as u64 + 1));
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        if tx.send(Ev::Audio(chunk.to_vec(), Instant::now())).is_err() {
            return;
        }
    }
    let _ = tx.send(Ev::InputDone);
}
