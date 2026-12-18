//! Instant commands: every partial, silence tick and clause end goes through skyclimb-intent in
//! the order its README gives. Window layout, focus, launch and layout undo run here through
//! skyclimb-winops with no model call. Keys, scrolling and anything consequential (closing a
//! window, paste, save, undo, back, forward) go to the Claude Code session as a short pre-parsed
//! instruction, so the engine's own checks and approvals apply. Everything else is the model's.

use std::time::{Duration, Instant};

use skyclimb_intent::{
    Amount, Chord, Context, Control, Direction, Edit, EditKey, HintId, HintVerb, Intent, Outcome, Parsed, ResultKind, Safety, Session,
    Settlement, Stream, Window, execute, parse, parse_stream, parse_stream_ending,
};
use skyclimb_ramble::{Final, Rambler};
use skyclimb_winops as ops;

/// What the app should do with a clause.
#[derive(Debug)]
pub enum Decision {
    /// Done here (or refused here); nothing goes to the model.
    Local { line: String, class: &'static str, ok: bool },
    /// Send this pre-parsed instruction to the model (keys, scrolling, closing).
    Engine { instruction: String, class: &'static str },
    /// One key press or scroll the engine runs itself through the control pipe (`key ctrl+s`,
    /// `scroll down`); `instruction` is the model fallback when the pipe cannot do it.
    Direct {
        cmd: String,
        instruction: String,
        class: &'static str,
    },
    /// Send this to the model: what was already done locally plus what is left.
    Handoff { message: String, class: &'static str },
    /// Stop the running task.
    Stop,
    /// Not a local command: the clause goes to the model as spoken.
    Model,
    /// A command for the pop-up itself (sleep, mic off, mode, hide the bar...), or one whose
    /// feature is not built yet.
    Popup(PopupCmd),
}

/// What a `Decision::Popup` asks the pop-up to do.
#[derive(Debug, Clone, PartialEq)]
pub enum PopupCmd {
    Control(Control),
    /// "use the <name> microphone".
    Microphone(String),
    /// Open the settings window, at a section when one was named.
    Settings(Option<String>),
    /// A feature that is not built yet: said plainly.
    NotYet(&'static str),
}

/// Events while the clause is still open.
#[derive(Debug)]
pub enum Early {
    /// A layout or focus intent ran ahead of the clause end (it is settled at the end).
    Speculated {
        class: &'static str,
        ok: bool,
        line: String,
        us: u64,
    },
    /// "stop" while the agent works: interrupt now.
    BusyStop,
}

/// Rough name for a window in an instruction to the model.
fn window_words(w: &Window) -> String {
    match w {
        Window::Current => "the foreground window".into(),
        Window::Previous => "the previously active window".into(),
        Window::Ordinal(n) => format!("window number {n} in recent order"),
        Window::Named(n) => format!("the window named {n:?}"),
    }
}

fn chord_keys(c: Chord) -> &'static str {
    match c {
        Chord::Back => "alt+left",
        Chord::Forward => "alt+right",
        Chord::ZoomIn => "ctrl+plus",
        Chord::ZoomOut => "ctrl+minus",
        Chord::NextTab => "ctrl+tab",
        Chord::PreviousTab => "ctrl+shift+tab",
        Chord::NewTab => "ctrl+t",
        Chord::Copy => "ctrl+c",
        Chord::Paste => "ctrl+v",
        Chord::SelectAll => "ctrl+a",
        Chord::Save => "ctrl+s",
        Chord::Undo => "ctrl+z",
        Chord::Redo => "ctrl+y",
        Chord::Refresh => "f5",
        Chord::Enter => "enter",
        Chord::Escape => "escape",
    }
}

/// The terse instruction sent to the model for intents the engine carries out.
pub fn engine_instruction(intent: &Intent) -> Option<String> {
    Some(match intent {
        Intent::Key { chord } => format!("press {} in the foreground window", chord_keys(*chord)),
        Intent::Scroll { direction, amount } => {
            let dir = match direction {
                Direction::Up => "up",
                Direction::Down => "down",
                Direction::Left => "left",
                Direction::Right => "right",
            };
            let how = match amount {
                Amount::Normal => "",
                Amount::Little => " a little",
                Amount::Lot => " a lot",
                Amount::Page => " one page",
                Amount::ToEdge => " all the way",
            };
            format!("scroll {dir}{how} in the foreground window")
        }
        Intent::Close { window } => format!("close {}", window_words(window)),
        Intent::Launch { app } => format!("open {app}"),
        _ => return None,
    })
}

/// The control pipe command for a key press or a scroll on the foreground window.
pub fn direct_command(intent: &Intent) -> Option<String> {
    Some(match intent {
        Intent::Key { chord } => format!("key {}", chord_keys(*chord)),
        Intent::Scroll { direction, amount } => {
            let dir = match (direction, amount) {
                (Direction::Up, Amount::ToEdge) => "top",
                (Direction::Down, Amount::ToEdge) => "bottom",
                (Direction::Up, _) => "up",
                (Direction::Down, _) => "down",
                (Direction::Left, _) => "left",
                (Direction::Right, _) => "right",
            };
            format!("scroll {dir}")
        }
        // Launches go through the engine, so its launch policy applies (shells, installers and
        // anything with arguments ask first).
        Intent::Launch { app } => format!("launch {app}"),
        _ => return None,
    })
}

/// Intents for features that are not wired yet, and the microphone setting. Pointing at a named
/// control ("click Send") still goes to the model as before.
fn popup_intent(intent: &Intent) -> Option<PopupCmd> {
    use skyclimb_intent::Setting;
    Some(match intent {
        Intent::Configure {
            setting: Setting::Microphone(name),
        } => PopupCmd::Microphone(name.clone()),
        Intent::Configure {
            setting: Setting::Section(s),
        } => PopupCmd::Settings(Some(s.clone())),
        Intent::Configure {
            setting: Setting::TestMicrophone(_),
        } => PopupCmd::NotYet("The microphone test is not available yet."),
        Intent::Configure {
            setting: Setting::KeepScrolling(_),
        } => PopupCmd::NotYet("Keep scrolling is not available yet."),
        Intent::Edit {
            op: Edit::Key(EditKey::Select(_)),
            ..
        } => PopupCmd::NotYet("Selecting dictated text is not available yet."),
        _ => return None,
    })
}

/// Desktop intents that run here.
fn local(intent: &Intent) -> bool {
    matches!(
        intent,
        Intent::Snap { .. }
            | Intent::State { .. }
            | Intent::Tile { .. }
            | Intent::Move { .. }
            | Intent::Swap { .. }
            | Intent::UndoLayout
            | Intent::Focus { .. }
    ) && intent.safety() != Safety::Consequential
}

fn ok(o: &Outcome) -> bool {
    matches!(o.result, ResultKind::Done | ResultKind::NoChange)
}

/// Process names whose windows are never named or registered (shell plumbing).
const SKIP_PROCESSES: &[&str] = &[
    "explorer",
    "applicationframehost",
    "textinputhost",
    "shellexperiencehost",
    "searchhost",
    "startmenuexperiencehost",
    "lockapp",
    "systemsettings",
    "dwm",
];

/// Short fragments of a window title worth registering ("Inbox - Outlook" gives "inbox" and
/// "outlook"). Long fragments are skipped: the grammar wants short, distinctive names.
pub fn title_fragments(title: &str) -> Vec<String> {
    title
        .split(" - ")
        .flat_map(|s| s.split(" \u{2014} "))
        .flat_map(|s| s.split(" \u{2013} "))
        .flat_map(|s| s.split(" | "))
        .map(|s| s.trim().to_string())
        .filter(|s| {
            let n = s.split_whitespace().count();
            (1..=3).contains(&n) && s.chars().count() <= 24 && s.chars().any(char::is_alphabetic)
        })
        .collect()
}

/// The window in front is `fg`, which must be known (not 0).
fn front_same(fg: isize) -> bool {
    fg != 0 && crate::sys::foreground() == fg
}

fn ms(origin: Instant, at: Instant) -> u64 {
    at.saturating_duration_since(origin).as_millis() as u64
}

pub struct Commands {
    pub session: Session,
    ctx: Context,
    stream: Stream,
    origin: Instant,
    /// Text of the open clause as last fed.
    text: String,
    last_tick: Option<Instant>,
    /// A speculative action is out and must be settled at the clause end.
    speculated: bool,
    /// The busy stop already fired for this clause.
    stopped: bool,
    /// After a clause end that was not yet stable: (text, silence at the end, when it ended).
    retry: Option<(String, u32, Instant)>,
    /// App names from the warmed app index.
    index_names: Vec<String>,
    /// Restricted (test) sessions register only the windows they may touch.
    pub restricted: bool,
    /// "Only act when addressed" and the words have no "Sky" in front: nothing runs here (no
    /// speculation, no local layout). The core drops the clause unless it is a stop.
    pub quiet: bool,
    /// The open hypothesis reads as a window command: keep the clause open a little longer so
    /// a pause inside it ("put amber on the left ... and indigo on the right") does not cut it.
    hold: bool,
    /// The text the speculation ran on.
    spec_text: String,
    /// The foreground window when the utterance began: a direct command runs only if it is
    /// still in front.
    fg: isize,
    /// The engine is stopped: nothing runs locally either, not even a window layout.
    pub blocked: bool,
    /// Reads rambling speech before the grammar does (never acts itself).
    ramble: Rambler,
    /// The reading of the last finished clause, for the model's condensed request.
    last: Option<Final>,
    /// The open clause as heard (`text` is what the grammar reads).
    raw: String,
    /// Number tags or the grid are on screen, as far as the pop-up knows (the engine decides).
    pub hints_on: bool,
    pub grid_on: bool,
    /// Wall clock (ms) when the utterance began: a number counts only if its tag was on screen
    /// by then.
    heard_ms: u64,
    /// The window in front at the previous utterance: dictation history is forgotten when the
    /// focus moved to another window in between.
    prev_fg: isize,
    /// Ramble named a window to look at while the words still come: the core asks the engine
    /// for a read-only warm-up read of the window in front, once per utterance.
    prefetch: Prefetch,
}

/// See `Commands::prefetch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Prefetch {
    #[default]
    None,
    Wanted,
    Sent,
}

impl Default for Commands {
    fn default() -> Self {
        Self::new()
    }
}

impl Commands {
    pub fn new() -> Self {
        Self {
            session: Session::default(),
            ctx: Context::default(),
            stream: Stream::default(),
            origin: Instant::now(),
            text: String::new(),
            last_tick: None,
            speculated: false,
            stopped: false,
            retry: None,
            index_names: Vec::new(),
            restricted: false,
            quiet: false,
            hold: false,
            spec_text: String::new(),
            fg: 0,
            blocked: false,
            ramble: Rambler::default(),
            last: None,
            raw: String::new(),
            prefetch: Prefetch::None,
            hints_on: false,
            grid_on: false,
            heard_ms: 0,
            prev_fg: 0,
        }
    }

    /// The text for the model: the condensed request when ramble shortened what was heard,
    /// else the clause as heard.
    pub fn model_text(&self, heard: String) -> String {
        match &self.last {
            // V-4: after "never mind" only the words after it go, never what was taken back.
            Some(f) if f.condensed.original.trim() == heard.trim() && f.update.cleaned.withdrew() => f.update.cleaned.text.clone(),
            Some(f) if f.condensed.original.trim() == heard.trim() && f.condensed.instruction != f.condensed.original => {
                f.condensed.prompt()
            }
            _ => heard,
        }
    }

    /// For the offline replay: routes words without touching any window (nothing local runs,
    /// no window is allowed, no front window is known).
    pub fn offline() -> Self {
        let mut c = Commands::new();
        c.session.allowed = Some(vec![]);
        c.restricted = true;
        c
    }

    /// The words the grammar read for the last clause (ramble's cleaned text), for the log.
    pub fn grammar_text(&self) -> Option<String> {
        self.last.as_ref().map(|f| f.update.grammar_text.clone())
    }

    /// A voice operation the engine answered (`hints show`, `grid click`...): what is on screen.
    pub fn voice_done(&mut self, cmd: &str, ok: bool) {
        let words: Vec<&str> = cmd.split_whitespace().take(2).collect();
        match words.as_slice() {
            ["hints", "show"] => self.hints_on = ok,
            ["hints", "hide"] => self.hints_on = false,
            ["hints", "pick"] if ok => self.hints_on = false,
            ["grid", "show"] => self.grid_on = ok,
            ["grid", "hide"] => self.grid_on = false,
            ["grid", "click"] if ok => self.grid_on = false,
            _ => {}
        }
    }

    /// Warms the app index off the audio thread; the names arrive through `set_index`.
    pub fn warm_index(done: impl FnOnce(Vec<String>) + Send + 'static) {
        let _ = std::thread::Builder::new().name("app-index".into()).spawn(move || {
            let r = ops::list_apps();
            let names = r
                .value
                .apps
                .iter()
                .map(|a| a.name.clone())
                .filter(|n| {
                    let w = n.split_whitespace().count();
                    (1..=3).contains(&w) && n.chars().all(|c| c.is_alphanumeric() || c == ' ' || c == '+')
                })
                .collect();
            done(names);
        });
    }

    pub fn set_index(&mut self, names: Vec<String>) {
        self.index_names = names;
    }

    /// Start of an utterance: fresh stream, and the names in the context are taken from the
    /// windows open now (kept fixed through the utterance). Returns how long that took.
    pub fn begin(&mut self, busy: bool) -> Duration {
        let t = Instant::now();
        // The caller settles a waiting clause end first (`give_up_retry`); one left here would
        // run with the next clause's context, so it is dropped.
        self.retry = None;
        self.stream.reset();
        self.ramble.reset();
        self.last = None;
        self.text.clear();
        self.raw.clear();
        self.last_tick = None;
        self.stopped = false;
        self.hold = false;
        self.prefetch = Prefetch::None;
        self.fg = crate::sys::foreground();
        if self.fg != self.prev_fg {
            // Another window has the focus: "scratch that" must not erase text there, and tags
            // or a grid drawn for the old window are no longer the ones the user sees.
            self.stream.forget_chunks();
            self.hints_on = false;
            self.grid_on = false;
        }
        self.prev_fg = self.fg;
        self.heard_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let mut ctx = Context {
            agent_busy: busy,
            last_layout: self.session.last_layout(),
            hints_showing: self.hints_on,
            grid_showing: self.grid_on,
            text_focused: !self.restricted && crate::sys::caret_in_front(),
            ..Context::default()
        };
        let windows = ops::list_windows().value;
        for w in &windows {
            let process = w.process.to_ascii_lowercase();
            let stem = process.strip_suffix(".exe").unwrap_or(&process).to_string();
            if let Some(allowed) = &self.session.allowed {
                // Test sessions: exactly the helper windows, nothing else.
                if !allowed.contains(&(w.hwnd, w.pid)) {
                    continue;
                }
            } else if stem.starts_with("skyclimb") || w.pid == std::process::id() {
                // Our pop-up and the engine's overlay and pointer windows are never targets.
                if !self.session.exclude_pids.contains(&w.pid) {
                    self.session.exclude_pids.push(w.pid);
                }
                continue;
            } else if self.session.exclude_pids.contains(&w.pid) {
                continue;
            }
            if !self.restricted && !SKIP_PROCESSES.contains(&stem.as_str()) && !stem.is_empty() {
                ctx.add_app(&stem);
            }
            for f in title_fragments(&w.title) {
                ctx.add_title(&f);
            }
        }
        if !self.restricted {
            for n in &self.index_names {
                ctx.add_app(n);
            }
        }
        self.ctx = ctx;
        t.elapsed()
    }

    /// R4-15: a clause end still waiting to settle when a new clause begins. Its stream, context
    /// and foreground are about to be replaced, so it never runs locally: true when there was
    /// one, and the caller hands its text to the model instead.
    pub fn give_up_retry(&mut self) -> bool {
        self.retry.take().is_some()
    }

    /// A cancel: a clause end waiting to settle is dropped and never runs.
    pub fn drop_pending(&mut self) {
        self.retry = None;
        self.text.clear();
        self.raw.clear();
        self.ramble.reset();
        self.speculated = false;
        self.hold = false;
        // A speculation waiting to settle is forgotten too, so no later final text can run a
        // replacement for it (M3). What it changed stays undoable.
        self.session.cancel_pending();
    }

    /// True while a hypothesis is waiting for a silence gate.
    pub fn pending(&self) -> bool {
        !self.text.is_empty() && (!self.speculated || self.retry.is_some())
    }

    /// Another window came to the front since the utterance began: local commands meant for the
    /// window the user saw do not run on this one.
    /// Not knowing which window was in front when the utterance began counts as changed (R3-20).
    /// R5-6: one rule for every path that acts here (speculation, its replacement, local commands,
    /// direct keys): nothing runs while stopped or while a mode change is pending, nor for a clause
    /// that itself changes the mode (it waits for the engine's answer first). Stop is decided
    /// before this.
    fn held_back(&self, text: &str) -> bool {
        self.blocked || crate::phrases::mode(text).is_some() || crate::phrases::mode(&self.raw).is_some()
    }

    /// V-4: the clause just finished was taken back ("close this, never mind"), or what is left
    /// after "never mind, ..." is no whole request. Some(line) then, and nothing runs.
    fn withdrawn(&self, grammar: &str) -> Option<&'static str> {
        let cl = &self.last.as_ref()?.update.cleaned;
        if cl.cancelled {
            return Some("taken back: nothing done");
        }
        if cl.withdrew() {
            // The words after the withdrawal, as said: "and then close it" continues what was
            // taken back, even though the grammar would read "close it" in it.
            let tail = cl.text.trim();
            let first = tail.split_whitespace().next().unwrap_or("");
            let joined = matches!(first, "and" | "then" | "also" | "but" | "or" | "so");
            let whole = !joined
                && matches!(parse(tail, &self.ctx), Parsed::Intent { remainder: None, .. })
                && matches!(parse(grammar, &self.ctx), Parsed::Intent { remainder: None, .. });
            if joined || (!whole && !skyclimb_ramble::complete_alone(tail)) {
                return Some("taken back: the words after it are not a request on their own");
            }
        }
        None
    }

    fn front_changed(&self) -> bool {
        !front_same(self.fg)
    }

    fn early(&mut self, parsed: Option<Parsed>) -> Option<Early> {
        let Parsed::Intent { intent, .. } = parsed? else { return None };
        if matches!(intent, Intent::Control { action: Control::Stop }) && self.ctx.agent_busy {
            if self.stopped {
                return None;
            }
            self.stopped = true;
            return Some(Early::BusyStop);
        }
        if intent.can_speculate() && !self.quiet && !self.speculated && !self.held_back(&self.raw) && !self.front_changed() {
            let out = self.session.speculate(&intent);
            self.spec_text = self.text.clone();
            // Every accepted speculation (even one whose action failed) must be settled.
            let refused = matches!(out.result, ResultKind::Refused) && out.line == "Cannot speculate";
            self.speculated = !refused;
            self.hold |= self.speculated;
            return Some(Early::Speculated {
                class: intent.class(),
                ok: ok(&out),
                line: out.line,
                us: out.elapsed_us,
            });
        }
        None
    }

    /// A new hypothesis of the open clause (unsent words), during speech.
    pub fn partial(&mut self, text: &str, at: Instant) -> Option<Early> {
        if text.is_empty() || text == self.raw {
            return None;
        }
        self.raw = text.to_string();
        let now_ms = ms(self.origin, at);
        // Ramble reads the words first (fillers, restarts, "no wait"); the grammar reads its
        // text. Dictated words are the speaker's own and go through unchanged.
        let mut ending = false;
        let text = if self.stream.dictating() {
            text.to_string()
        } else {
            let u = self.ramble.feed(text, now_ms, &self.ctx);
            if self.prefetch == Prefetch::None
                && !self.quiet
                && u.hints.prefetch.iter().any(|p| matches!(p, skyclimb_ramble::Prefetch::Snapshot(_)))
            {
                self.prefetch = Prefetch::Wanted;
            }
            // "put it on the left, thanks": the request is complete, the speaker is closing it.
            // Only a reversible layout command may then run before the silence (the intent crate
            // keeps every other gate), and only once the reading has held for the fast gate.
            ending = u.settled
                && u.hints.end_of_intent
                && u.command_since_ms
                    .is_some_and(|t| now_ms.saturating_sub(t) >= self.stream.stability.fast_release_ms as u64);
            u.grammar_text
        };
        let text = text.as_str();
        if text == self.text && !ending {
            return None;
        }
        self.text = text.to_string();
        let p = if ending {
            parse_stream_ending(&mut self.stream, text, &self.ctx, now_ms, 0)
        } else {
            parse_stream(&mut self.stream, text, &self.ctx, now_ms, 0, false)
        };
        // Hold while the words so far are a whole window command (no compound tail): the next
        // words may extend it. Once a speculation ran, hold until a longer text settles.
        self.hold = self.speculated
            || matches!(parse(text, &self.ctx), Parsed::Intent { ref intent, remainder: None, .. } if intent.can_speculate());
        self.early(p)
    }

    /// `peek fg=HWND` once per utterance when ramble asked to look at a window (read only).
    pub fn take_prefetch(&mut self) -> Option<String> {
        if self.prefetch != Prefetch::Wanted || self.fg == 0 || self.blocked {
            return None;
        }
        self.prefetch = Prefetch::Sent;
        Some(format!("peek fg={:x}", self.fg))
    }

    /// Dictation is on: clauses are typed, not read as commands.
    pub fn dictating(&self) -> bool {
        self.stream.dictating()
    }

    /// See `hold`.
    pub fn wants_hold(&self) -> bool {
        self.hold
    }

    /// A silence tick from the VAD (about every 30 ms while a hypothesis is pending).
    pub fn silence(&mut self, silence_ms: u64, at: Instant) -> Option<Early> {
        if self.text.is_empty() || silence_ms == 0 {
            return None;
        }
        if self
            .last_tick
            .is_some_and(|t| at.saturating_duration_since(t) < Duration::from_millis(30))
        {
            return None;
        }
        self.last_tick = Some(at);
        let text = self.text.clone();
        let p = parse_stream(
            &mut self.stream,
            &text,
            &self.ctx,
            ms(self.origin, at),
            silence_ms.min(u32::MAX as u64) as u32,
            false,
        );
        // The words after a speculation now form a stable command of their own: nothing more
        // is coming, so the clause need not wait out the longer pause.
        if self.hold
            && self.speculated
            && text != self.spec_text
            && silence_ms >= self.stream.stability.cautious_release_ms as u64
            && matches!(parse(&text, &self.ctx), Parsed::Intent { .. })
        {
            self.hold = false;
        }
        self.early(p)
    }

    /// The clause ended with `text`. Returns None when the final text is a command that has
    /// not been stable long enough yet: call `poll` on later ticks.
    pub fn clause_end(&mut self, heard: &str, silence_ms: u64, at: Instant) -> Option<Decision> {
        let silence = silence_ms.min(u32::MAX as u64) as u32;
        let now_ms = ms(self.origin, at);
        // The grammar reads ramble's text; the mode check and the model see what was heard.
        let grammar = if self.stream.dictating() {
            self.last = None;
            heard.to_string()
        } else {
            let f = self.ramble.finish(heard, now_ms, &self.ctx);
            let g = f.update.grammar_text.clone();
            self.last = Some(f);
            g
        };
        let text = grammar.as_str();
        self.raw = heard.to_string();
        let event = parse_stream(&mut self.stream, text, &self.ctx, now_ms, silence, true);
        // A replacement runs here only while the window the user saw is still in front, checked
        // after the rollback; the session also limits it to reversible layout commands (R3-1).
        let fg = self.fg;
        let held = self.held_back(heard);
        // V-4: "close this, never mind" does nothing; after "never mind, ..." only words that make a
        // whole request of their own go on. An early layout change is put back first.
        if let Some(why) = self.withdrawn(text) {
            self.speculated = false;
            self.hold = false;
            self.text.clear();
            let back = self.session.settle("", &self.ctx, &|_| false);
            if let Some(h) = back.and_then(|s| s.handoff).filter(|h| !h.reverted) {
                return Some(Decision::Handoff {
                    message: format!(
                        "The user said: \"{}\" and took it back. While they spoke I ran {} locally and it could not be fully reverted: {}. Say so in a few words; change nothing else.",
                        h.transcript,
                        summary(&h.fired),
                        h.remaining.as_deref().unwrap_or("unknown state")
                    ),
                    class: "withdrawn",
                });
            }
            return Some(Decision::Local {
                line: why.into(),
                class: "withdrawn",
                ok: true,
            });
        }
        let settled = self.session.settle(text, &self.ctx, &move |_| !held && front_same(fg));
        self.speculated = false;
        self.hold = false;
        self.text.clear();
        if let Some(s) = settled {
            return Some(self.decide_settled(s, text));
        }
        match event {
            None if matches!(parse(text, &self.ctx), Parsed::Intent { .. }) && !self.stopped => {
                // Finalised before its silence gate opened (the final text was revised): retry.
                self.retry = Some((text.to_string(), silence, at));
                None
            }
            other => Some(self.decide(other, text)),
        }
    }

    /// Retries a clause end that was not stable yet. Gives up (to the model) after the gate.
    pub fn poll(&mut self, at: Instant) -> Option<Decision> {
        let (text, silence, ended) = self.retry.clone()?;
        let since = at.saturating_duration_since(ended);
        let waited = silence as u64 + since.as_millis() as u64;
        let event = parse_stream(
            &mut self.stream,
            &text,
            &self.ctx,
            ms(self.origin, at),
            waited.min(u32::MAX as u64) as u32,
            true,
        );
        let gate = Duration::from_millis(self.stream.stability.cautious_release_ms as u64 + 30);
        if event.is_none() && since < gate {
            return None;
        }
        self.retry = None;
        Some(self.decide(event, &text))
    }

    /// Typed input: one complete line, parsed once.
    pub fn line(&mut self, text: &str, at: Instant) -> Decision {
        self.stream.reset();
        self.ramble.reset();
        self.last = None;
        self.stopped = false;
        let event = parse_stream(&mut self.stream, text, &self.ctx, ms(self.origin, at), 2000, true);
        self.decide(event, text)
    }

    fn decide_settled(&mut self, s: Settlement, text: &str) -> Decision {
        if let Some(h) = s.handoff {
            let fired = summary(&h.fired);
            let state = if h.reverted {
                "it was reverted, nothing remains applied".to_string()
            } else {
                format!(
                    "it could not be fully reverted: {}",
                    h.remaining.as_deref().unwrap_or("unknown state")
                )
            };
            return Decision::Handoff {
                message: format!(
                    "The user said: \"{}\". While they spoke I ran {fired} locally; {state}. Do what they asked, starting from the current state.",
                    h.transcript
                ),
                class: h.fired.class(),
            };
        }
        if let Some((intent, out)) = s.replacement {
            return self.route_outcome(&intent, out, None, text);
        }
        if s.forward.is_some() {
            // Reverted, and the final words go through the normal routes (engine policy for a
            // launch, the front-window check for anything local).
            return self.decide(Some(parse(text, &self.ctx)), text);
        }
        Decision::Local {
            line: s.line,
            class: "speculated",
            ok: true,
        }
    }

    fn decide(&mut self, event: Option<Parsed>, text: &str) -> Decision {
        match event {
            Some(Parsed::Intent { intent, remainder, .. }) => {
                if let Intent::Control { action } = intent {
                    return match action {
                        Control::Stop | Control::Cancel | Control::NeverMind | Control::Wait | Control::Pause => {
                            if self.stopped {
                                // Already interrupted early; forward any remainder.
                                match remainder {
                                    Some(r) if !r.trim().is_empty() => Decision::Handoff {
                                        message: r,
                                        class: "control",
                                    },
                                    _ => Decision::Local {
                                        line: "Stopped".into(),
                                        class: "control",
                                        ok: true,
                                    },
                                }
                            } else {
                                Decision::Stop
                            }
                        }
                        Control::ShowNumbers
                        | Control::NumbersEverywhere
                        | Control::ShowGrid
                        | Control::HideNumbers
                        | Control::HideGrid
                            if remainder.as_deref().is_none_or(|r| r.trim().is_empty()) =>
                        {
                            let cmd = match action {
                                Control::HideNumbers => "hints hide".to_string(),
                                Control::HideGrid => "grid hide".to_string(),
                                Control::ShowGrid => format!("grid show fg={:x}", self.fg),
                                _ => format!("hints show fg={:x}", self.fg),
                            };
                            self.voice_decision(cmd, "hint", text)
                        }
                        // Pop-up commands are whole utterances; with more words it is a request.
                        a if remainder.as_deref().is_none_or(|r| r.trim().is_empty()) => Decision::Popup(PopupCmd::Control(a)),
                        _ => Decision::Model,
                    };
                }
                // "show numbers for buttons": the tags, only on controls of that kind.
                if let Intent::Configure {
                    setting: skyclimb_intent::Setting::NumberRole(role),
                } = &intent
                    && remainder.as_deref().is_none_or(|r| r.trim().is_empty())
                {
                    return self.voice_decision(format!("hints show fg={:x}:for {role}", self.fg), "hint", text);
                }
                if let Some(p) = popup_intent(&intent) {
                    return Decision::Popup(p);
                }
                if self.held_back(text) {
                    // Stopped, or a mode change pending or said in this clause: the core answers
                    // that, nothing runs here.
                    return Decision::Model;
                }
                if remainder.is_none()
                    && let Some((cmd, class)) = self.voice_command(&intent)
                {
                    return self.voice_decision(cmd, class, text);
                }
                if let (Some(cmd), Some(instruction), None) = (direct_command(&intent), engine_instruction(&intent), &remainder) {
                    // Keys and scrolls go to the window in front: only if it is the one the user saw.
                    let cmd = if cmd.starts_with("launch ") || self.fg == 0 {
                        cmd
                    } else {
                        format!("{cmd} fg={:x}", self.fg)
                    };
                    return Decision::Direct {
                        cmd,
                        instruction,
                        class: intent.class(),
                    };
                }
                if let Some(instruction) = engine_instruction(&intent) {
                    let instruction = match &remainder {
                        Some(r) => format!("{instruction}, then: {r}"),
                        None => instruction,
                    };
                    return Decision::Engine {
                        instruction,
                        class: intent.class(),
                    };
                }
                if local(&intent) {
                    if self.quiet {
                        return Decision::Model;
                    }
                    if self.front_changed() {
                        return Decision::Local {
                            line: "not run: another window came to the front after you spoke".into(),
                            class: intent.class(),
                            ok: false,
                        };
                    }
                    let out = execute(&intent, &mut self.session);
                    return self.route_outcome(&intent, out, remainder, text);
                }
                Decision::Model
            }
            Some(Parsed::Handoff {
                transcript,
                fired,
                remainder,
            }) => match remainder {
                Some(r) if !r.trim().is_empty() => Decision::Handoff {
                    message: format!("The user said: \"{transcript}\". {} already happened. Now do: {r}", summary(&fired)),
                    class: fired.class(),
                },
                _ => Decision::Local {
                    line: "Stopped".into(),
                    class: fired.class(),
                    ok: true,
                },
            },
            _ => Decision::Model,
        }
    }

    /// The engine's voice operation for a number, grid or dictation intent: the control pipe
    /// command (with the window the user saw) and its log class. None: not one of these.
    fn voice_command(&self, intent: &Intent) -> Option<(String, &'static str)> {
        let fg = self.fg;
        Some(match intent {
            Intent::Hint {
                id: HintId::Grid(path), ..
            } => {
                let digits: Vec<String> = path.iter().map(|d| d.to_string()).collect();
                (format!("grid pick fg={fg:x} :{}", digits.join(" ")), "grid")
            }
            Intent::Hint {
                verb: HintVerb::Click,
                id: HintId::Point,
            } => (format!("grid click fg={fg:x} :"), "grid"),
            Intent::Hint {
                verb,
                id: HintId::Number(_) | HintId::Letters(_),
            } => {
                let label = match intent {
                    Intent::Hint { id: HintId::Number(n), .. } => n.to_string(),
                    Intent::Hint {
                        id: HintId::Letters(l), ..
                    } => l.clone(),
                    _ => return None,
                };
                let verb = match verb {
                    HintVerb::Click => "click",
                    HintVerb::DoubleClick => "double click",
                    HintVerb::RightClick => "right click",
                    HintVerb::Focus => "focus",
                    HintVerb::Hover => "hover",
                    HintVerb::Open => "open",
                    HintVerb::Check => "check",
                    HintVerb::Explain => "what is",
                    HintVerb::Refine => "refine",
                };
                (format!("hints pick fg={fg:x} at={} :{verb}|{label}", self.heard_ms), "hint")
            }
            Intent::Edit { op, .. } => match op {
                Edit::InsertText(t) => (format!("type fg={fg:x} :{}", pipe_text(t)), "dictation"),
                Edit::Backspace(n) => (format!("erase fg={fg:x} :{n}"), "dictation"),
                Edit::Key(EditKey::Undo) => (format!("key ctrl+z fg={fg:x}"), "dictation"),
                Edit::Key(EditKey::DeleteLastWord) => (format!("key ctrl+backspace fg={fg:x}"), "dictation"),
                Edit::Key(EditKey::Select(_)) => return None,
            },
            _ => return None,
        })
    }

    /// A voice operation for the engine. It runs only on the window that was in front when the
    /// user spoke and is never handed to the model when the engine does not do it (the model
    /// would act on whatever is in front then): its fallback instruction is empty.
    fn voice_decision(&self, cmd: String, class: &'static str, text: &str) -> Decision {
        let hide = cmd.ends_with(" hide");
        if !hide && self.held_back(text) {
            return Decision::Model;
        }
        if !hide && self.fg == 0 {
            return Decision::Local {
                line: "not run: the window in front was not known".into(),
                class,
                ok: false,
            };
        }
        Decision::Direct {
            cmd,
            instruction: String::new(),
            class,
        }
    }

    fn route_outcome(&mut self, intent: &Intent, out: Outcome, remainder: Option<String>, text: &str) -> Decision {
        match out.result {
            ResultKind::RouteToEngine | ResultKind::NeedsApproval => match engine_instruction(intent) {
                Some(i) => Decision::Engine {
                    instruction: i,
                    class: intent.class(),
                },
                None => Decision::Model,
            },
            ResultKind::Done | ResultKind::NoChange => match remainder {
                Some(r) if !r.trim().is_empty() => Decision::Handoff {
                    message: format!("The user said: \"{text}\". I already did this locally: {}. Now do: {r}", out.line),
                    class: intent.class(),
                },
                _ => Decision::Local {
                    line: out.line,
                    class: intent.class(),
                    ok: true,
                },
            },
            // Ambiguous or missing targets: the model can look at the screen.
            ResultKind::AmbiguousWindows(_) | ResultKind::AmbiguousApps(_) | ResultKind::NotFound => Decision::Handoff {
                message: format!("The user said: \"{text}\". A local attempt found no single target ({}).", out.line),
                class: intent.class(),
            },
            ResultKind::Refused => Decision::Local {
                line: out.line,
                class: intent.class(),
                ok: false,
            },
        }
    }
}

/// Dictated text as one pipe line: `%`, line breaks and tabs as `%25`, `%0A`, `%0D`, `%09` (the
/// engine's `type` decodes these four and nothing else).
pub fn pipe_text(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    for c in t.chars() {
        match c {
            '%' => out.push_str("%25"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            '\t' => out.push_str("%09"),
            c => out.push(c),
        }
    }
    out
}

/// One short phrase for an intent, for messages to the model.
fn summary(i: &Intent) -> String {
    match i {
        Intent::Snap { window, zone } => format!("a snap of {} to {zone:?}", window_words(window)),
        Intent::State { window, state } => format!("{state:?} on {}", window_words(window)),
        Intent::Tile { layout, .. } => format!("a {layout:?} tile"),
        Intent::Move { window, .. } => format!("a move of {} to another monitor", window_words(window)),
        Intent::Swap { .. } => "a window swap".into(),
        Intent::UndoLayout => "a layout undo".into(),
        Intent::Focus { window } => format!("a focus of {}", window_words(window)),
        Intent::Launch { app } => format!("a launch of {app}"),
        other => other.class().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions() {
        assert_eq!(
            engine_instruction(&Intent::Key { chord: Chord::NewTab }).as_deref(),
            Some("press ctrl+t in the foreground window")
        );
        assert_eq!(
            engine_instruction(&Intent::Scroll {
                direction: Direction::Down,
                amount: Amount::Page
            })
            .as_deref(),
            Some("scroll down one page in the foreground window")
        );
        assert!(engine_instruction(&Intent::UndoLayout).is_none());
    }

    #[test]
    fn fragments() {
        assert_eq!(title_fragments("Inbox - Outlook"), vec!["Inbox", "Outlook"]);
        assert_eq!(title_fragments("Amber - Skyclimb test"), vec!["Amber", "Skyclimb test"]);
        assert!(title_fragments("A very long document title that goes on - Word").contains(&"Word".to_string()));
        assert!(title_fragments("12345").is_empty());
    }

    #[test]
    fn typed_lines_route_without_touching_windows() {
        // Only phrases that never reach winops: keys, scrolling, closing and model text.
        let mut c = Commands::new();
        c.session.allowed = Some(vec![]);
        c.restricted = true;
        let at = Instant::now();
        assert!(matches!(
            c.line("press control t", at),
            Decision::Direct { .. } | Decision::Engine { .. } | Decision::Model
        ));
        assert!(matches!(c.line("scroll down", at), Decision::Direct { ref cmd, class: "scroll", .. } if cmd == "scroll down"));
        assert!(matches!(c.line("scroll to the bottom", at), Decision::Direct { ref cmd, .. } if cmd == "scroll bottom"));
        assert!(matches!(c.line("what's the weather like", at), Decision::Model));
        assert!(matches!(c.line("close this window", at), Decision::Engine { class: "close", .. }));
    }

    #[test]
    fn a_speculation_corrected_into_a_launch_goes_to_the_engine() {
        // R3-1, section 4 row 1: the launch is never run by the speculation's settlement; it goes
        // the normal way (a direct command, under the engine's launch policy).
        let mut c = Commands::new();
        c.session.allowed = Some(vec![]);
        c.restricted = true;
        c.session.speculate(&Intent::UndoLayout);
        c.speculated = true;
        let d = c.clause_end("open calc", 2000, Instant::now());
        assert!(
            matches!(d, Some(Decision::Direct { ref cmd, .. }) if cmd.starts_with("launch ")),
            "{d:?}"
        );
    }

    #[test]
    fn a_stop_during_speculation_forgets_it() {
        // R3-1 / M3, section 4 row 2: after a stop nothing settles the speculation any more.
        let mut c = Commands::new();
        c.session.allowed = Some(vec![]);
        c.restricted = true;
        c.session.speculate(&Intent::UndoLayout);
        c.speculated = true;
        c.drop_pending();
        let d = c.clause_end("maximize this", 2000, Instant::now());
        // The final words are routed afresh; with no known front window nothing runs locally.
        assert!(!matches!(d, Some(Decision::Local { ok: true, .. })), "{d:?}");
    }

    fn end(t: &str) -> (Decision, String) {
        let mut c = Commands::new();
        c.session.allowed = Some(vec![]);
        c.restricted = true;
        let d = c.clause_end(t, 2000, Instant::now()).expect("settled");
        let m = c.model_text(t.to_string());
        (d, m)
    }

    #[test]
    fn recogniser_text_with_capitals_and_punctuation_routes_like_plain_words() {
        // Parakeet writes sentences: capitals, commas, full stops, question marks.
        for (heard, plain) in [
            ("Scroll down.", "scroll down"),
            ("Scroll down, please.", "scroll down"),
            ("Open Chrome.", "open chrome"),
            ("Close this window.", "close this window"),
            ("Show numbers for buttons.", "show numbers for buttons"),
            ("Okay, so, um, scroll down please.", "scroll down"),
            ("Scroll to the bottom.", "scroll to the bottom"),
        ] {
            let a = format!("{:?}", end(heard).0);
            let b = format!("{:?}", end(plain).0);
            assert_eq!(a, b, "{heard:?}");
            assert!(!a.starts_with("Model"), "{heard:?} => {a}");
        }
    }

    #[test]
    fn taken_back_words_never_run() {
        // V-4: everything before "never mind" is dropped; a request at the end of the clause that
        // is then taken back does nothing at all (not even a model turn).
        for t in [
            "close this, never mind",
            "close this never mind",
            "close chrome, cancel that",
            "close this, no, never mind",
            "put it on the left, no wait, never mind",
            "forget it, the left one",
            "cancel that, and then close it",
        ] {
            let (d, _) = end(t);
            assert!(matches!(d, Decision::Local { class: "withdrawn", .. }), "{t:?} => {d:?}");
        }
        // After the withdrawal, a whole request of its own goes on alone.
        let (d, _) = end("open chrome and, uh, forget it, open firefox");
        assert!(matches!(d, Decision::Direct { ref cmd, .. } if cmd == "launch firefox"), "{d:?}");
        let (d, m) = end("never mind, close this");
        assert!(!matches!(d, Decision::Local { class: "withdrawn", .. }), "{d:?}");
        if matches!(d, Decision::Model) {
            assert!(!m.contains("never mind"), "{m:?}");
        }
        let (d, m) = end("never mind, find the latest invoice");
        assert!(matches!(d, Decision::Model), "{d:?}");
        assert_eq!(m, "find the latest invoice");
        assert!(matches!(end("never mind").0, Decision::Stop));
    }

    #[test]
    fn simple_commands_said_naturally_go_instant() {
        let say = |t: &str| {
            let mut c = Commands::offline();
            c.clause_end(t, 2000, Instant::now())
        };
        for (t, want) in [
            ("can you scroll down a bit", "scroll down"),
            ("could you scroll down a little please", "scroll down"),
            ("open notepad please", "launch notepad"),
            ("refresh the page", "key f5"),
            ("go back a page", "key alt+left"),
            ("press enter", "key enter"),
            ("hit escape", "key escape"),
        ] {
            let d = say(t);
            assert!(matches!(d, Some(Decision::Direct { ref cmd, .. }) if cmd == want), "{t:?} => {d:?}");
        }
    }

    #[test]
    fn numbers_for_a_kind_of_control() {
        let say = |t: &str| {
            let mut c = Commands::new();
            c.session.allowed = Some(vec![]);
            c.restricted = true;
            c.fg = 0x1234;
            c.clause_end(t, 2000, Instant::now())
        };
        for (t, want) in [
            ("show numbers for buttons", "hints show fg=1234:for buttons"),
            ("show numbers for links", "hints show fg=1234:for links"),
            ("show numbers for text boxes", "hints show fg=1234:for text boxes"),
        ] {
            let d = say(t);
            assert!(matches!(d, Some(Decision::Direct { ref cmd, .. }) if cmd == want), "{t:?} => {d:?}");
        }
        // Every kind the grammar accepts is one the engine's filter reads.
        for role in [
            "buttons",
            "links",
            "fields",
            "text boxes",
            "checkboxes",
            "radio buttons",
            "tabs",
            "menu items",
            "items",
            "files",
            "rows",
            "dropdowns",
            "sliders",
        ] {
            let d = say(&format!("show numbers for {role}"));
            let Some(Decision::Direct { cmd, .. }) = d else {
                panic!("{role}: {d:?}")
            };
            assert!(skyclimb_hints::Filter::parse(cmd.split(':').nth(1).unwrap()).is_some(), "{role}");
        }
    }

    #[test]
    fn negations_are_never_dropped() {
        // V-4 near misses: the negation stays, and nothing closes.
        for t in [
            "don't close this",
            "do not close this window",
            "no don't close this",
            "never mind, don't close this",
        ] {
            let (d, m) = end(t);
            assert!(
                !matches!(d, Decision::Engine { .. } | Decision::Direct { .. } | Decision::Handoff { .. }),
                "{t:?} => {d:?}"
            );
            if matches!(d, Decision::Model) {
                assert!(m.contains("don't") || m.contains("do not"), "{t:?} lost its negation: {m:?}");
            }
        }
    }

    #[test]
    fn an_unknown_front_window_runs_nothing_locally() {
        // R3-20: the foreground at utterance start was not known (0).
        let mut c = Commands::new();
        c.session.allowed = Some(vec![]);
        c.restricted = true;
        c.fg = 0;
        assert!(c.front_changed());
        let d = c.line("maximize this", Instant::now());
        assert!(!matches!(d, Decision::Local { ok: true, .. }), "{d:?}");
    }
}
