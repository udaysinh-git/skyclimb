//! Guides: `batch` with `mode: "guide"` or `"preview"`. The model supplies the plan; the engine shows it
//! and follows the user through it.
//!
//! A preview resolves every target once, rings the ones that exist with their step number, labels the
//! ones that appear later on the control that reveals them, docks a compact step list beside the window
//! and holds that until it is stopped or replaced. Nothing is acted on.
//!
//! A guide returns at once with an id and the plan, and a thread follows the user: one active step (a
//! solid ring hugging the control, a callout, at most one faint dashed ring on the next control), a step
//! list, and the agent pointer parked beside the target. Completion is read from UI Automation state
//! (the step's `expect`, or the post-condition of its op: value, toggle, selection, expansion, focus,
//! the next step's control appearing, a dialog or menu closing with its control), never from where the
//! mouse clicked. A change elsewhere in the window is reported by name with the way back when there is
//! an obvious one; a change that satisfies a later step jumps there; a step that already holds is
//! skipped. Every state change is an event: a `note:` line on the next tool result and a JSON line to
//! pipe subscribers (`guide subscribe`), always after the marks it describes are on screen.
//!
//! The guide reads the window through the engine's UIA link between tool calls (a tool call never waits
//! for it beyond one read), about every 40 ms while things change and every 250 ms when idle.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skyclimb_input::StopSignal;
use skyclimb_overlay::{AnnotId, AnnotOptions, Clear, Color, Geom, MoveOptions, Overlay, Rect, Shape, Side, TargetState};

use crate::act::{self, Engine};
use crate::link::{self, Link};
use crate::outline::{self, Key, quote, role};
use crate::session::Lookup;
use crate::steps::{self, Action, Cond, Ev, Found, Kind, Selector, Step, Subject, View, eval, resolve, short};
use crate::sys::uia::{Node, Pattern};
use crate::sys::win32::{self, Hwnd};

/// Overlay group of every guide mark.
pub const GROUP: &str = "guide";
/// Ticks while something changed recently, and when idle (window events wake the loop sooner).
const TICK_FAST: Duration = Duration::from_millis(50);
const TICK_SLOW: Duration = Duration::from_millis(250);
const FAST_FOR: Duration = Duration::from_secs(15);
/// With window events the poll only catches programs that change without telling. A full read can
/// take a few hundred ms on a busy machine, and a poll in flight when the user acts delays the read
/// that sees it, so the poll stays well apart from reads.
const TICK_EVENTS: Duration = Duration::from_millis(600);
/// A target that does not appear within this long is reported missing (and still waited for).
const MISSING_AFTER: Duration = Duration::from_millis(1500);
/// A guessed name is matched loosely in menus and dialogs at once, and in the whole window after this
/// long without an exact match (the real control may still be on its way).
const LOOSE_AFTER: Duration = Duration::from_millis(400);
/// A step whose control cannot be found, with no list or menu to open first, ends the guide after this
/// long with a `failed` event that says what is on screen instead.
const FAIL_AFTER: Duration = Duration::from_secs(12);
/// Watchdog: the window changed this many times while a step stayed undone; the agent is told once
/// what is on screen now.
const STUCK_CHANGES: u32 = 4;
/// Named controls listed in a missing, failed or stuck event.
const SHOW_NAMES: usize = 6;
/// A provisional read (only the menus and dialogs that opened, or the step's own controls) is
/// confirmed by a full read right after; this caps how often the fast path runs in a row.
const FAST_IN_A_ROW: u32 = 3;
const COMBO: i32 = 50003;
/// A step whose menu closed goes back to the step that opens it after this long, unless it completed.
const PENDING_BACK: Duration = Duration::from_millis(300);
/// Idle: the active ring pulses again, then the guide offers help.
const IDLE_PULSE: Duration = Duration::from_secs(8);
const IDLE_HELP: Duration = Duration::from_secs(20);
/// A done check stays this long.
const CHECK_MS: u32 = 650;
/// A wrong-action cross stays this long.
const WRONG_MS: u32 = 1800;
/// Misses on one step before the window is dimmed around the target.
const MISSES_FOR_DIM: u32 = 2;
/// Windows with more controls than this are dimmed around the target from the start
/// (`SKYCLIMB_GUIDE_DIM` overrides).
const DIM_CONTROLS: usize = 250;
/// A preview holds this long unless it is stopped or replaced.
const PREVIEW_HOLD: Duration = Duration::from_secs(120);
/// Refs above this are made up for elements the agent has no ref for.
const FAKE_REF: u64 = 1 << 40;
/// Events kept for `status`.
const EVENTS_KEPT: usize = 200;

/// `SKYCLIMB_GUIDE_TRACE=1`: one stderr line per step change with where the time went (checks only;
/// timings and counts, never window text).
fn trace(args: std::fmt::Arguments<'_>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var("SKYCLIMB_GUIDE_TRACE").is_ok_and(|v| v == "1")) {
        eprintln!("guide-trace {} {args}", crate::paths::wall_ms());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Guide,
    Preview,
}

/// A step's control: an element the agent has a ref for, a selector resolved when the step is shown,
/// or the window itself (a key press).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tgt {
    Key(Key, String),
    Sel(Selector),
    Window,
}

struct GStep {
    step: Step,
    /// The step as given, without guide fields, for `do-step` and `do-rest`.
    raw: Value,
    tgt: Option<Tgt>,
    to: Option<Tgt>,
    /// Short label of the control, for callouts and events.
    label: String,
}

/// One event, as sent to pipe subscribers.
#[derive(Debug, Clone)]
pub struct Event {
    pub seq: u64,
    /// Milliseconds since the guide started (monotonic).
    pub t: u64,
    /// Wall-clock milliseconds.
    pub wall: u64,
    pub kind: &'static str,
    pub step: Option<usize>,
    pub text: String,
    pub say: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Cmd {
    Next,
    Back,
    Repeat,
    /// The agent did step i (do-step), or steps up to i (do-rest).
    Did(usize, bool),
}

/// What the guide thread and the callers share.
struct Guide {
    id: String,
    mode: Mode,
    wn: u32,
    steps: Vec<GStep>,
    cur: usize,
    paused: bool,
    stopped: Option<String>,
    finished: bool,
    /// Ended with a `failed` event (no `stopped` event after it).
    failed: bool,
    /// The agent is doing steps: changes now are not the user's.
    busy: bool,
    cmds: VecDeque<Cmd>,
    events: Vec<Event>,
    seq: u64,
    t0: Instant,
    scroll: bool,
    /// Latest status line per step: done, skipped, active, waiting.
    marks: Vec<&'static str>,
    /// Where the active step's ring is on screen now, for `status`.
    ring: Option<Rect>,
}

impl Guide {
    fn emit(&mut self, kind: &'static str, step: Option<usize>, text: String, notes: &Arc<Mutex<Vec<String>>>) -> Event {
        self.seq += 1;
        let say = step.and_then(|i| self.steps.get(i)).and_then(|s| s.step.say.clone());
        let why = step.and_then(|i| self.steps.get(i)).and_then(|s| s.step.why.clone());
        let ev = Event {
            seq: self.seq,
            t: self.t0.elapsed().as_millis() as u64,
            wall: crate::paths::wall_ms(),
            kind,
            step: step.map(|i| i + 1),
            text,
            say,
        };
        if let Ok(mut n) = notes.lock() {
            let at = ev.step.map(|s| format!(" step {s}/{}", self.steps.len())).unwrap_or_default();
            n.push(format!("guide {} {}{at}: {}", self.id, ev.kind, ev.text));
        }
        let line = json!({
            "guide": self.id, "seq": ev.seq, "t": ev.t, "wall": ev.wall, "event": ev.kind,
            "step": ev.step, "of": self.steps.len(), "text": ev.text, "say": ev.say, "why": why,
        });
        crate::sys::pipe::broadcast(&line.to_string());
        self.events.push(ev.clone());
        if self.events.len() > EVENTS_KEPT {
            self.events.remove(0);
        }
        ev
    }

    fn status(&self) -> String {
        let mut out = format!(
            "guide {} w{} {} step {}/{}{}{}\n",
            self.id,
            self.wn,
            if self.mode == Mode::Preview { "preview" } else { "guide" },
            (self.cur + 1).min(self.steps.len()),
            self.steps.len(),
            if self.paused { " paused" } else { "" },
            match (&self.stopped, self.finished) {
                (Some(why), _) if self.failed => format!(" failed ({why})"),
                (Some(why), _) => format!(" stopped ({why})"),
                (None, true) => " finished".into(),
                _ => String::new(),
            }
        );
        if let Some(r) = self.ring {
            let _ = writeln!(out, "ring at [{},{},{},{}]", r.left, r.top, r.width(), r.height());
        }
        for (i, s) in self.steps.iter().enumerate() {
            let _ = writeln!(out, "{} {} {}", i + 1, self.marks[i], steps::describe(&s.step));
        }
        out
    }
}

/// The guides of one server: at most one at a time.
#[derive(Clone, Default)]
pub struct Hub {
    cur: Arc<Mutex<Option<Arc<Mutex<Guide>>>>>,
    next: Arc<AtomicU64>,
    /// `guide spoke-end`: the pop-up finished speaking (explain marks fade after it).
    pub spoke: Arc<AtomicU64>,
}

impl Hub {
    fn current(&self, id: Option<&str>) -> Result<Arc<Mutex<Guide>>, String> {
        let g = self
            .cur
            .lock()
            .map_err(|_| "guide lock poisoned")?
            .clone()
            .ok_or("no guide is running")?;
        if let Some(id) = id
            && g.lock().map(|g| g.id != id).unwrap_or(true)
        {
            return Err(format!("no guide {id} (only the newest guide can be controlled)"));
        }
        Ok(g)
    }

    /// Stops the running guide, if any (a new guide or preview replaces it).
    pub fn stop_all(&self, why: &str) {
        if let Ok(c) = self.cur.lock()
            && let Some(g) = c.as_ref()
            && let Ok(mut g) = g.lock()
            && g.stopped.is_none()
        {
            g.stopped = Some(why.to_string());
        }
    }

    /// Controls that need no engine: next, back, repeat, pause, resume, stop, status.
    pub fn control(&self, id: Option<&str>, what: &str, notes: &Arc<Mutex<Vec<String>>>) -> Result<String, String> {
        let g = self.current(id)?;
        let mut g = g.lock().map_err(|_| "guide lock poisoned")?;
        if g.stopped.is_some() && what != "status" {
            return Err(format!("guide {} has stopped", g.id));
        }
        match what {
            "next" => g.cmds.push_back(Cmd::Next),
            "back" => g.cmds.push_back(Cmd::Back),
            "repeat" => g.cmds.push_back(Cmd::Repeat),
            "pause" => {
                if !g.paused {
                    g.paused = true;
                    let cur = g.cur;
                    g.emit("paused", Some(cur), "paused; marks hidden".into(), notes);
                }
            }
            "resume" => {
                if g.paused {
                    g.paused = false;
                    let cur = g.cur;
                    g.emit("resumed", Some(cur), "resumed".into(), notes);
                }
            }
            "stop" => {
                g.stopped = Some("stopped".into());
            }
            "status" => return Ok(g.status()),
            o => {
                return Err(format!(
                    "unknown guide control {o:?} (next, back, repeat, pause, resume, stop, status, do-step, do-rest)"
                ));
            }
        }
        Ok(format!("guide {} {what}", g.id))
    }

    /// The window, the active step and the raw steps from it, for do-step and do-rest; marks the guide busy.
    fn take_steps(&self, id: Option<&str>, rest: bool) -> Result<(String, u32, usize, Vec<Value>), String> {
        let g = self.current(id)?;
        let mut g = g.lock().map_err(|_| "guide lock poisoned")?;
        if g.stopped.is_some() || g.finished {
            return Err(format!("guide {} is not running", g.id));
        }
        if g.mode != Mode::Guide {
            return Err("a preview has no steps to do; start a guide or run the batch".into());
        }
        let i = g.cur;
        let raw: Vec<Value> = if rest {
            g.steps[i..].iter().map(|s| s.raw.clone()).collect()
        } else {
            vec![g.steps[i].raw.clone()]
        };
        g.busy = true;
        Ok((g.id.clone(), g.wn, i, raw))
    }

    fn done_steps(&self, id: &str, from: usize, n: usize, ok: bool) {
        if let Ok(g) = self.current(Some(id))
            && let Ok(mut g) = g.lock()
        {
            g.busy = false;
            if n > 0 {
                g.cmds.push_back(Cmd::Did(from + n - 1, ok));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Plan
// ---------------------------------------------------------------------------

fn tgt_of(s: &Subject, refs: &crate::session::RefTable) -> Result<Tgt, String> {
    Ok(match s {
        Subject::Ref(r) => match refs.lookup(*r) {
            Lookup::Live(k) => Tgt::Key(k.clone(), refs.meta(*r).map(|m| m.label.clone()).unwrap_or_else(|| format!("e{r}"))),
            Lookup::Retired => return Err(format!("stale e{r}")),
            Lookup::Unknown => return Err(format!("unknown e{r}: snapshot or find first")),
        },
        Subject::Sel(sel) => Tgt::Sel(sel.clone()),
        Subject::Window => Tgt::Window,
        Subject::Cursor => return Err("at:cursor is not available in a guide; give a ref or a target".into()),
    })
}

fn tgt_label(t: &Tgt) -> String {
    match t {
        Tgt::Key(_, l) => l.clone(),
        Tgt::Sel(s) => s
            .name
            .clone()
            .or_else(|| s.role.clone())
            .or_else(|| s.id.clone())
            .unwrap_or_default(),
        Tgt::Window => "the window".into(),
    }
}

/// The step in plain words, for the callout when the step has no `say`.
fn human(s: &GStep) -> String {
    let l = &s.label;
    let to = s.to.as_ref().map(tgt_label).unwrap_or_default();
    match &s.step.kind {
        Kind::Act { action, value, .. } => match action {
            Action::Click => format!("Click {l}"),
            Action::Set => format!("Set {l} to {}", value.as_deref().unwrap_or("")),
            Action::Check => format!("Tick {l}"),
            Action::Uncheck => format!("Untick {l}"),
            Action::Select => format!("Choose {l}"),
            Action::Expand => format!("Open {l}"),
            Action::Collapse => format!("Close {l}"),
            Action::Focus => format!("Go to {l}"),
            Action::Scroll(None) => format!("Scroll to {l}"),
            Action::Scroll(Some(_)) => format!("Scroll {l}"),
            Action::Type => format!("Type in {l}"),
            Action::Press => format!("Press {}", value.as_deref().unwrap_or("")),
            Action::Drag => format!("Drag {l} to {to}"),
        },
        Kind::Wait(c) | Kind::Assert(c) => format!("Wait for {}", steps::cond_label(c).trim_matches('"')),
    }
}

fn callout_text(s: &GStep) -> String {
    s.step.say.clone().unwrap_or_else(|| human(s))
}

/// Parses the plan and binds refs to element keys (the guide thread has no ref table).
fn plan(steps_json: &[Value], refs: &crate::session::RefTable) -> Result<Vec<GStep>, String> {
    let parsed = steps::parse(steps_json)?;
    let mut out = Vec::new();
    for (i, (st, raw)) in parsed.into_iter().zip(steps_json).enumerate() {
        let wrap = |e: String| format!("step {}: {e}", i + 1);
        let (tgt, to) = match &st.kind {
            Kind::Act { subject, to, .. } => (
                Some(tgt_of(subject, refs).map_err(wrap)?),
                to.as_deref().map(|t| tgt_of(t, refs)).transpose().map_err(wrap)?,
            ),
            Kind::Wait(c) | Kind::Assert(c) => (c.subject.as_ref().map(|s| tgt_of(s, refs)).transpose().map_err(wrap)?, None),
        };
        let mut raw = raw.clone();
        if let Some(m) = raw.as_object_mut() {
            m.remove("say");
            m.remove("why");
            m.remove("demo");
        }
        let label = tgt.as_ref().map(tgt_label).unwrap_or_default();
        out.push(GStep {
            step: st,
            raw,
            tgt,
            to,
            label,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

/// One read of the window and its surfaces, as the guide sees it.
#[derive(Clone)]
struct Snap {
    nodes: Vec<Node>,
    lines: Vec<outline::Line>,
    view: View,
    /// Root line of each line (0 is the main window).
    root: Vec<usize>,
    /// Surfaces (menus, dialogs) by the runtime id of their root element, with titles.
    surfaces: Vec<(Vec<i32>, String)>,
    /// The Win32 surfaces (menus, dialogs) the read was made with, and their titles.
    surf: Vec<(Hwnd, String)>,
    frame: [i32; 4],
    at: Instant,
    /// "" for a full read; "surfaces" or "controls" for a provisional one (see `Reader::read_fast`).
    fast: &'static str,
}

impl Snap {
    /// Is this line inside a menu or dialog (not the main window)?
    fn in_surface(&self, line: usize) -> bool {
        self.root.get(line).is_some_and(|&r| r != 0)
    }

    /// Lines to name when saying what is on screen: the newest menu or dialog when one is open, else
    /// the whole window.
    fn front_lines(&self) -> Box<dyn Fn(usize) -> bool + '_> {
        match self.surfaces.last() {
            Some((_, t)) => {
                let t = t.clone();
                Box::new(move |i| self.in_surface(i) && self.surface_of(i) == t)
            }
            None => Box::new(|_| true),
        }
    }

    fn node(&self, line: usize) -> &Node {
        &self.nodes[self.lines[line].node]
    }

    fn by_key(&self, k: &Key) -> Option<usize> {
        let mut it = self.lines.iter().enumerate().filter(|(_, l)| l.key == *k && !k.0.is_empty());
        let first = it.next()?;
        it.next().is_none().then_some(first.0)
    }

    fn titles(&self) -> Vec<String> {
        self.surfaces.iter().map(|(_, t)| t.clone()).collect()
    }

    /// The name of the surface (window) a line is in.
    fn surface_of(&self, line: usize) -> String {
        self.node(self.root[line]).name.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    focused: bool,
    value: Option<String>,
    toggle: Option<i32>,
    selected: bool,
    expand: Option<i32>,
}

fn seen(n: &Node) -> Seen {
    Seen {
        focused: n.focused,
        value: if n.password { None } else { n.value.clone() },
        toggle: n.toggle,
        selected: n.selected,
        expand: n.expand,
    }
}

struct Reader {
    link: link::Shared,
    h: Hwnd,
    pid: u32,
    before: HashSet<Hwnd>,
    keymap: HashMap<Key, u64>,
    /// The engine's per-window change counts: a guide scroll is a change (R4-7).
    epochs: crate::approve::Epochs,
    /// R5-7: the user has been quiet for the quiet period (a guide scroll waits for that).
    quiet: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Reader {
    /// A full read, waiting at most a moment for a tool call that holds the link.
    fn read(&self) -> Option<Snap> {
        let t = Instant::now();
        let mut guard = loop {
            match self.link.try_lock() {
                Ok(g) => break g,
                Err(std::sync::TryLockError::Poisoned(_)) => return None,
                Err(_) if t.elapsed() < Duration::from_millis(30) => thread::sleep(Duration::from_millis(3)),
                Err(_) => return None,
            }
        };
        let locked = t.elapsed();
        let w: &mut Link = &mut guard;
        let surf = act::surfaces(self.h, self.pid, Some(&self.before));
        // Titles now: a menu that closes during the read loses its title before it leaves the list.
        let titled = titled(&surf);
        let t_uia = Instant::now();
        let acq = act::read(w, self.h, surf).ok()?;
        drop(guard);
        let uia = t_uia.elapsed();
        if uia > Duration::from_millis(40) || locked > Duration::from_millis(5) {
            trace(format_args!(
                "read: lock wait {} ms, uia {} ms ({} calls, {} ms in calls, {} nodes)",
                locked.as_millis(),
                uia.as_millis(),
                acq.uia_calls,
                acq.call_us / 1000,
                acq.nodes.len()
            ));
        }
        Some(make_snap(&self.keymap, self.h, acq.nodes, acq.partial, titled))
    }

    /// The menus and dialogs of the window now, from Win32 alone (no UI Automation call).
    fn surfaces_now(&self) -> Vec<(Hwnd, String)> {
        titled(&act::surfaces(self.h, self.pid, Some(&self.before)))
    }

    /// A narrow read for the moment right after the user acted, so the next mark comes without a full
    /// read of the window: when only menus or dialogs opened or closed since `prev`, the closed ones are
    /// dropped and only the new ones are read (one cached subtree call each); otherwise the controls in
    /// `keys` (the active step's and the next one's) are re-read on their own and put into `prev`.
    /// None when neither applies or a call fails: the caller reads everything. A full read follows
    /// either way, so anything else that changed is seen a moment later.
    fn read_fast(&self, prev: &Snap, now: &[(Hwnd, String)], keys: &[Key]) -> Option<(Snap, Duration)> {
        let opened: Vec<Hwnd> = now
            .iter()
            .filter(|(w, _)| !prev.surf.iter().any(|(x, _)| x == w))
            .map(|(w, _)| *w)
            .collect();
        let closed: Vec<String> = prev
            .surf
            .iter()
            .filter(|(w, _)| !now.iter().any(|(x, _)| x == w))
            .map(|(_, t)| t.clone())
            .collect();
        if opened.len() > 2 || (opened.is_empty() && closed.is_empty() && keys.is_empty()) {
            return None;
        }
        let t = Instant::now();
        let mut guard = loop {
            match self.link.try_lock() {
                Ok(g) => break g,
                Err(std::sync::TryLockError::Poisoned(_)) => return None,
                Err(_) if t.elapsed() < Duration::from_millis(30) => thread::sleep(Duration::from_millis(3)),
                Err(_) => return None,
            }
        };
        let w: &mut Link = &mut guard;
        let t_uia = Instant::now();
        let (nodes, partial, kind) = if opened.is_empty() && closed.is_empty() {
            let mut fresh = Vec::new();
            for k in keys {
                match act::refresh(w, self.h, k) {
                    crate::sys::uia::Fresh::Node(n) => fresh.push(n),
                    _ => return None,
                }
            }
            (refreshed(&prev.nodes, fresh), prev.view.partial, "controls")
        } else {
            let mut added = Vec::new();
            let mut partial = prev.view.partial;
            for &x in &opened {
                match w.read_part(self.h, crate::sys::uia::Part::Hwnd(x), act::LIMITS, act::JOB_TIMEOUT) {
                    Ok(Ok(Some(a))) => {
                        partial |= a.partial;
                        added.push(a.nodes);
                    }
                    // A menu that closed again meanwhile is simply not there.
                    _ if !win32::is_window(x) => {}
                    _ => return None,
                }
            }
            (spliced(&prev.nodes, &closed, added), partial, "surfaces")
        };
        drop(guard);
        let uia = t_uia.elapsed();
        let mut s = make_snap(&self.keymap, self.h, nodes, partial, now.to_vec());
        s.fast = kind;
        Some((s, uia))
    }

    /// Scrolls a list item into view (it moves the view only, never selects). Not after a stop, and
    /// never a password field; the stop flag is read again inside the UIA job, right before the call.
    /// R6-8: the user's quiet time is checked again right before the call (the worker may have
    /// been busy meanwhile). False when the user became active, so a later look tries again.
    fn scroll_into_view(&self, key: &Key, stop: &StopSignal, g0: u64) -> bool {
        if !stop.current(g0) {
            return true;
        }
        let active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Ok(mut g) = self.link.lock() {
            if !(self.quiet)() {
                return false;
            }
            // R4-7: the view moves, so an approval bound before it in this window is void.
            if let Ok(mut e) = self.epochs.lock() {
                *e.entry(self.h).or_insert(0) += 1;
            }
            let stop = stop.clone();
            let expect = skyclimb_input::stop::running_word(g0);
            let quiet = self.quiet.clone();
            let flag = active.clone();
            let _ = act::dispatch_key(&mut g, self.h, Vec::new(), key.clone(), None, expect, move |n, _| {
                if !stop.current(g0) {
                    return Err(crate::approve::TAG_STOP.to_string());
                }
                if n.password {
                    return Err("password field".to_string());
                }
                if !quiet() {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    return Err("the user is active".to_string());
                }
                Ok(Pattern::ScrollIntoView)
            });
        }
        !active.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Surfaces with their titles, read before the UIA read.
fn titled(surf: &[Hwnd]) -> Vec<(Hwnd, String)> {
    surf.iter().map(|&w| (w, win32::stored_title(w))).collect()
}

/// `prev` with the subtrees of the closed surfaces (by title, one level below the root) taken out and
/// the trees of the new ones appended one level below the root, as a full read appends them.
fn spliced(prev: &[Node], closed: &[String], added: Vec<Vec<Node>>) -> Vec<Node> {
    let root_depth = prev.first().map_or(0, |n| n.depth);
    let mut out = Vec::with_capacity(prev.len());
    let mut skip_below: Option<u16> = None;
    for n in prev {
        if let Some(d) = skip_below {
            if n.depth > d {
                continue;
            }
            skip_below = None;
        }
        let surface = n.depth == root_depth + 1 && matches!(n.control_type, 50032 | 50033) && !n.name.trim().is_empty();
        if surface && closed.contains(&n.name) {
            skip_below = Some(n.depth);
            continue;
        }
        out.push(n.clone());
    }
    for tree in added {
        let base = tree.first().map_or(0, |n| n.depth);
        // Already in the tree (UI Automation puts owned windows under their owner): not twice.
        let dup = tree.first().is_some_and(|r| {
            !r.runtime_id.is_empty() && out.iter().any(|n| n.runtime_id == r.runtime_id && n.control_type == r.control_type)
        });
        if dup {
            continue;
        }
        out.extend(tree.into_iter().map(|mut n| {
            n.depth = n.depth.saturating_sub(base) + root_depth + 1;
            n
        }));
    }
    out
}

/// `prev` with the state of the re-read controls put in (matched by RuntimeId and role; depth kept).
fn refreshed(prev: &[Node], fresh: Vec<Node>) -> Vec<Node> {
    let mut out = prev.to_vec();
    for f in fresh {
        if f.runtime_id.is_empty() {
            continue;
        }
        if let Some(n) = out
            .iter_mut()
            .find(|n| n.runtime_id == f.runtime_id && n.control_type == f.control_type)
        {
            let depth = n.depth;
            *n = Node { depth, ..f };
        }
    }
    out
}

fn make_snap(keymap: &HashMap<Key, u64>, h: Hwnd, nodes: Vec<Node>, partial: bool, surf: Vec<(Hwnd, String)>) -> Snap {
    {
        // Controls scrolled out of view inside a list still count: the guide points at them with a wedge.
        // (Outlines leave off-screen controls out; the snap keeps the real flags in `nodes`.)
        let mut seen_nodes = nodes.clone();
        let mut stack: Vec<(u16, bool)> = Vec::new();
        for n in seen_nodes.iter_mut() {
            while stack.last().is_some_and(|(d, _)| *d >= n.depth) {
                stack.pop();
            }
            let in_scroller = stack.iter().any(|(_, s)| *s);
            if n.offscreen && in_scroller {
                n.offscreen = false;
            }
            stack.push((n.depth, n.has_scroll));
        }
        let lines = outline::lines(&seen_nodes);
        let refs: Vec<u64> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| keymap.get(&l.key).copied().unwrap_or(FAKE_REF + i as u64))
            .collect();
        let mut view = View::build(&lines, &seen_nodes, &refs, !partial);
        view.partial = partial;
        // Surfaces (menus, dialogs) sit one level below the main root, either because UI Automation puts
        // owned windows under their owner or because the read appends them there: a window element, or a
        // pane that carries the title of one of the program's windows.
        let mut root = vec![0; lines.len()];
        let mut surfaces: Vec<(Vec<i32>, String)> = Vec::new();
        for i in 0..lines.len() {
            let n = &nodes[lines[i].node];
            root[i] = match lines[i].parent {
                None => i,
                Some(p)
                    if lines[p].parent.is_none()
                        && (n.control_type == 50032
                            || (n.control_type == 50033 && surf.iter().any(|(_, t)| !t.is_empty() && *t == n.name))) =>
                {
                    surfaces.push((n.runtime_id.clone(), n.name.clone()));
                    i
                }
                Some(p) => root[p],
            };
        }
        Snap {
            nodes,
            lines,
            view,
            root,
            surfaces,
            surf,
            frame: if h == 0 {
                [0; 4]
            } else {
                win32::frame_bounds(h).or_else(|| win32::window_rect(h)).unwrap_or_default()
            },
            at: Instant::now(),
            fast: "",
        }
    }
}

/// Where a step's control is in a read.
#[derive(Debug, Clone, PartialEq)]
enum Res {
    One(usize),
    Many(Vec<usize>),
    None,
    Window,
}

/// Where a step's control is: its exact name anywhere, else a guessed name matched loosely inside a
/// menu or dialog (a guessed command in a menu that just opened).
fn locate(t: Option<&Tgt>, s: &Snap) -> Res {
    locate_in(t, s, false)
}

/// `locate`; `wide`: the loose match may also land in the main window (the active step, after a
/// moment without an exact match).
fn locate_in(t: Option<&Tgt>, s: &Snap, wide: bool) -> Res {
    match t {
        None | Some(Tgt::Window) => Res::Window,
        Some(Tgt::Key(k, _)) => s.by_key(k).map_or(Res::None, Res::One),
        Some(Tgt::Sel(sel)) => match resolve(&s.view, sel) {
            Found::One(i) if !s.view.partial => Res::One(i),
            Found::Many(m) => Res::Many(m),
            Found::One(_) => Res::None,
            Found::None if s.view.partial => Res::None,
            Found::None => steps::loose(&s.view, sel, &|i| wide || s.in_surface(i)).map_or(Res::None, Res::One),
        },
    }
}

/// The title of a menu or dialog that opened since `base` and that one of `names` names ("File menu"
/// for File).
fn opened_named<'a>(base: &Snap, s: &'a Snap, names: &[String]) -> Option<&'a str> {
    s.surfaces
        .iter()
        .find(|(w, t)| !t.trim().is_empty() && !base.surfaces.iter().any(|(x, _)| x == w) && names.iter().any(|n| steps::title_names(t, n)))
        .map(|(_, t)| t.as_str())
}

/// The name the step asked for when the control found has another one (a guessed name).
fn renamed(t: Option<&Tgt>, s: &Snap, i: usize) -> Option<String> {
    let Some(Tgt::Sel(sel)) = t else { return None };
    let want = sel.name.as_deref()?;
    (steps::norm(want) != steps::norm(&s.node(i).name)).then(|| want.to_string())
}

/// A step whose item is in a closed list (select or click "PDF" in a dialog with a "Format" combo box):
/// the list and whether it shows the item now.
fn list_of(g: &GStep, s: &Snap) -> Option<(usize, bool)> {
    let Kind::Act {
        action: Action::Select | Action::Click,
        ..
    } = g.step.kind
    else {
        return None;
    };
    let Some(Tgt::Sel(sel)) = g.tgt.as_ref() else { return None };
    let name = sel.name.as_deref()?;
    // In the menus and dialogs open now; in the main window only when the step names a container
    // (a lone combo box of the main window is not where a dialog's item is).
    let any = !s.surfaces.is_empty();
    if !any && sel.within.is_none() {
        return None;
    }
    let c = steps::closed_list(&s.view, sel, &|i| !any || s.in_surface(i))?;
    Some((c, steps::list_shows(&s.view, c, name)))
}

fn want_name(g: &GStep) -> Option<&str> {
    match g.tgt.as_ref() {
        Some(Tgt::Sel(sel)) => sel.name.as_deref(),
        _ => None,
    }
}

fn visible(n: &Node) -> bool {
    !n.offscreen && n.rect[2] > n.rect[0] && n.rect[3] > n.rect[1]
}

/// The post-condition of a step that can be read from state: Some(true/false), or None for steps that
/// leave nothing to read on their own control (a click, a key press, a drag).
fn post(g: &GStep, s: &Snap) -> Option<bool> {
    let ev = |c: &Cond| match eval(c, &s.view, &s.titles()) {
        Ev::True => Some(true),
        Ev::False(_) | Ev::Ambiguous(_) => Some(false),
    };
    match &g.step.kind {
        Kind::Wait(c) | Kind::Assert(c) => ev(c),
        Kind::Act { action, value, expect, .. } => {
            if let Some(c) = expect {
                return ev(c);
            }
            let i = match locate(g.tgt.as_ref(), s) {
                Res::One(i) => i,
                // An item of a closed list: done when the list shows it.
                Res::None => return list_of(g, s).map(|(_, shows)| shows),
                _ => return None,
            };
            let n = s.node(i);
            let same = |v: &str| n.value.as_deref().is_some_and(|x| steps::norm(x) == steps::norm(v));
            match action {
                Action::Set => value
                    .as_deref()
                    .map(|v| n.value.as_deref() == Some(v) || (n.control_type == COMBO && same(v))),
                Action::Check => Some(n.toggle == Some(1)),
                Action::Uncheck => Some(n.toggle == Some(0)),
                // "select PDF in Format": the combo box shows the item (it is never "selected" itself).
                Action::Select if !n.has_selection_item && value.is_some() => Some(value.as_deref().is_some_and(same)),
                Action::Select => Some(n.selected),
                Action::Expand => n.has_expand.then_some(n.expand == Some(1)),
                Action::Collapse => n.has_expand.then_some(n.expand == Some(0)),
                Action::Focus => Some(n.focused),
                Action::Scroll(None) => Some(visible(n)),
                Action::Type => match (value, &n.value) {
                    (Some(v), Some(now)) if n.has_value && !n.password => Some(now.contains(v.as_str())),
                    _ => None,
                },
                Action::Click | Action::Press | Action::Drag | Action::Scroll(Some(_)) => None,
            }
        }
    }
}

fn is_click(g: &GStep) -> bool {
    matches!(
        g.step.kind,
        Kind::Act {
            action: Action::Click | Action::Press | Action::Drag | Action::Scroll(Some(_)),
            expect: None,
            ..
        }
    )
}

fn el_name(s: &Snap, i: usize) -> String {
    let n = s.node(i);
    format!("{} {}", role(n.control_type), quote(&n.name))
}

fn rect(r: [i32; 4]) -> Option<Rect> {
    crate::marks::rect(r)
}

/// Why a disabled control is off, when the window says: a collapsed parent, or an unticked checkbox
/// whose name shares a word with the control's.
fn disabled_reason(s: &Snap, i: usize) -> String {
    let n = s.node(i);
    let mut p = s.lines[i].parent;
    while let Some(pi) = p {
        let pn = s.node(pi);
        if pn.expand == Some(0) {
            return format!("open {} first", quote(&pn.name));
        }
        p = s.lines[pi].parent;
    }
    let words: Vec<String> = n
        .name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4)
        .map(str::to_lowercase)
        .collect();
    for (j, l) in s.lines.iter().enumerate() {
        let m = &s.nodes[l.node];
        if j != i && m.has_toggle && m.toggle == Some(0) && m.enabled && words.iter().any(|w| m.name.to_lowercase().contains(w.as_str())) {
            return format!("tick {} first", quote(&m.name));
        }
    }
    "it is turned off right now".into()
}

/// The way back from a window or menu that opened by mistake.
fn way_back(s: &Snap, title: &str) -> String {
    for (i, l) in s.lines.iter().enumerate() {
        if s.surface_of(i) != title || l.parent.is_none() {
            continue;
        }
        let n = &s.nodes[l.node];
        let nm = steps::norm(&n.name);
        if n.has_invoke && ["cancel", "close", "no", "back"].contains(&nm.as_str()) {
            return format!("click {} or press Esc to go back", quote(&n.name));
        }
    }
    "press Esc to go back".into()
}

/// The scroll container around a line and its rect.
fn scroller(s: &Snap, i: usize) -> Option<(usize, [i32; 4])> {
    let mut p = s.lines[i].parent;
    while let Some(pi) = p {
        let n = s.node(pi);
        if n.has_scroll && visible(n) {
            return Some((pi, n.rect));
        }
        p = s.lines[pi].parent;
    }
    None
}

fn side_of(dir: &str) -> Side {
    match dir {
        "up" => Side::Top,
        "down" => Side::Bottom,
        "left" => Side::Left,
        _ => Side::Right,
    }
}

/// The edge of the cursor's monitor nearest a target on another monitor: (x, y, side).
fn monitor_wedge(target: [i32; 4]) -> Option<(i32, i32, Side)> {
    let (cx, cy) = win32::cursor_pos()?;
    let mons = skyclimb_overlay::diag::monitors();
    let inside = |m: &skyclimb_overlay::diag::MonitorInfo, x: i32, y: i32| {
        x >= m.rect.left && x < m.rect.right && y >= m.rect.top && y < m.rect.bottom
    };
    let mine = mons.iter().find(|m| inside(m, cx, cy))?;
    let (tx, ty) = ((target[0] + target[2]) / 2, (target[1] + target[3]) / 2);
    if inside(mine, tx, ty) {
        return None;
    }
    let r = mine.rect;
    let x = tx.clamp(r.left + 24, r.right - 24);
    let y = ty.clamp(r.top + 24, r.bottom - 24);
    let side = if tx < r.left {
        Side::Left
    } else if tx >= r.right {
        Side::Right
    } else if ty < r.top {
        Side::Top
    } else {
        Side::Bottom
    };
    Some(match side {
        Side::Left => (r.left + 6, y, side),
        Side::Right => (r.right - 6, y, side),
        Side::Top => (x, r.top + 6, side),
        _ => (x, r.bottom - 6, side),
    })
}

// ---------------------------------------------------------------------------
// Marks
// ---------------------------------------------------------------------------

/// Step list entries: text and state.
type Items = Vec<(String, TargetState)>;

/// What one tick wants on screen.
#[derive(Default, Clone, PartialEq)]
struct Want {
    /// (rect, state, number)
    rings: Vec<(Rect, TargetState, Option<u32>)>,
    callouts: Vec<(Rect, String, Option<String>)>,
    wedge: Option<(i32, i32, Side)>,
    list: Option<(Items, Rect)>,
    scrim: Option<(Rect, Rect)>,
}

#[derive(Default)]
struct Painted {
    rings: Vec<(AnnotId, (TargetState, Option<u32>), Rect)>,
    callouts: Vec<(AnnotId, (String, Option<String>), Rect)>,
    wedge: Option<(AnnotId, Side)>,
    list: Option<(AnnotId, Items, Rect)>,
    scrim: Option<(AnnotId, (Rect, Rect))>,
}

struct Painter {
    ov: Overlay,
    p: Painted,
    pointer: bool,
    parked: Option<Rect>,
}

fn opts() -> AnnotOptions {
    AnnotOptions::group(GROUP)
}

impl Painter {
    fn clear(&mut self) {
        let _ = self.ov.clear(Clear::Group(GROUP.into()));
        self.p = Painted::default();
        self.parked = None;
    }

    /// Brings the screen to `w`, moving what only moved and redrawing what changed. Returns the id of the
    /// first ring drawn anew, for timing.
    fn apply(&mut self, w: &Want) -> Option<AnnotId> {
        let ov = self.ov.clone();
        let mut fresh = None;
        // Rings, matched by position in the list.
        let rings = std::mem::take(&mut self.p.rings);
        let mut keep = Vec::new();
        for (i, (r, st, n)) in w.rings.iter().enumerate() {
            match rings.get(i) {
                Some((id, k, old)) if *k == (*st, *n) => {
                    if old != r {
                        let _ = ov.update(*id, Geom::Rect(*r));
                    }
                    keep.push((*id, *k, *r));
                }
                other => {
                    if let Some((id, ..)) = other {
                        let _ = ov.clear(Clear::Id(*id));
                    }
                    let color = if *st == TargetState::Disabled {
                        Color::Neutral
                    } else {
                        Color::Accent
                    };
                    if let Ok(id) = ov.annotate(
                        Shape::Target {
                            rect: *r,
                            state: *st,
                            n: *n,
                        },
                        opts().color(color),
                    ) {
                        fresh.get_or_insert(id);
                        keep.push((id, (*st, *n), *r));
                    }
                }
            }
        }
        for (id, ..) in rings.iter().skip(w.rings.len()) {
            let _ = ov.clear(Clear::Id(*id));
        }
        self.p.rings = keep;
        // Callouts.
        let avoid: Vec<Rect> = w.rings.iter().map(|r| r.0).collect();
        let calls = std::mem::take(&mut self.p.callouts);
        let mut keep = Vec::new();
        for (i, (r, text, tag)) in w.callouts.iter().enumerate() {
            match calls.get(i) {
                Some((id, k, old)) if k.0 == *text && k.1 == *tag => {
                    if old != r {
                        let _ = ov.update(*id, Geom::Rect(*r));
                    }
                    keep.push((*id, k.clone(), *r));
                }
                other => {
                    if let Some((id, ..)) = other {
                        let _ = ov.clear(Clear::Id(*id));
                    }
                    let others: Vec<Rect> = avoid.iter().filter(|a| *a != r).copied().collect();
                    if let Ok(id) = ov.annotate(
                        Shape::Callout {
                            text: text.clone(),
                            rect: *r,
                            avoid: others,
                            tag: tag.clone(),
                        },
                        opts().delay(skyclimb_overlay::tokens::CALLOUT_DELAY_MS),
                    ) {
                        keep.push((id, (text.clone(), tag.clone()), *r));
                    }
                }
            }
        }
        for (id, ..) in calls.iter().skip(w.callouts.len()) {
            let _ = ov.clear(Clear::Id(*id));
        }
        self.p.callouts = keep;
        // Wedge.
        match (&w.wedge, self.p.wedge.take()) {
            (Some((x, y, d)), Some((id, od))) if od == *d => {
                let _ = ov.update(id, Geom::Point(*x, *y));
                self.p.wedge = Some((id, od));
            }
            (want, old) => {
                if let Some((id, _)) = old {
                    let _ = ov.clear(Clear::Id(id));
                }
                if let Some((x, y, d)) = want
                    && let Ok(id) = ov.annotate(Shape::Wedge { x: *x, y: *y, dir: *d }, opts())
                {
                    self.p.wedge = Some((id, *d));
                }
            }
        }
        // Step list.
        match (&w.list, self.p.list.take()) {
            (Some((items, near)), Some((id, old, onear))) if *items == old => {
                if onear != *near {
                    let _ = ov.update(id, Geom::Rect(*near));
                }
                self.p.list = Some((id, old, *near));
            }
            (want, old) => {
                if let Some((id, ..)) = old {
                    let _ = ov.clear(Clear::Id(id));
                }
                if let Some((items, near)) = want
                    && let Ok(id) = ov.annotate(
                        Shape::StepList {
                            items: items.clone(),
                            near: *near,
                            avoid: avoid.clone(),
                        },
                        opts(),
                    )
                {
                    self.p.list = Some((id, items.clone(), *near));
                }
            }
        }
        // Dim.
        match (&w.scrim, self.p.scrim.take()) {
            (Some(s), Some((id, old))) => {
                if old != *s {
                    let _ = ov.update(id, Geom::Rects(vec![s.0, s.1]));
                }
                self.p.scrim = Some((id, *s));
            }
            (want, old) => {
                if let Some((id, _)) = old {
                    let _ = ov.clear(Clear::Id(id));
                }
                if let Some((area, hole)) = want
                    && !ov.tokens().is_high_contrast()
                    && let Ok(id) = ov.annotate(
                        Shape::Scrim {
                            area: *area,
                            holes: vec![*hole],
                        },
                        opts(),
                    )
                {
                    self.p.scrim = Some((id, (*area, *hole)));
                }
            }
        }
        fresh
    }

    /// A brief mark that clears itself: a check on a done control, a cross on a wrong one.
    fn flash(&self, r: Rect, st: TargetState, ms: u32) {
        let color = if st == TargetState::Wrong { Color::Neutral } else { Color::Accent };
        let _ = self.ov.annotate(
            Shape::Target {
                rect: r,
                state: st,
                n: None,
            },
            opts().color(color).ttl(ms),
        );
    }

    /// Parks the agent pointer beside (not on) the target, gliding there in 250 to 600 ms.
    fn park(&mut self, r: Rect) {
        if !self.pointer || self.parked == Some(r) {
            return;
        }
        self.parked = Some(r);
        let x = r.right + 14;
        let y = r.top + r.height() / 2 + 10;
        let mut mo = MoveOptions::label(String::new());
        mo.duration_ms = Some(420);
        let _ = self.ov.move_to(x, y, mo);
    }

    /// Waits until the overlay has put `id` on screen (bounded). Returns the wall-clock ms it showed.
    fn shown(&self, id: AnnotId) -> u64 {
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(250) {
            if let Ok(v) = self.ov.list()
                && v.iter().any(|a| a.id == id && a.first_frame_us.is_some())
            {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        trace(format_args!("marks on screen after {} ms", t.elapsed().as_millis()));
        crate::paths::wall_ms()
    }
}

// ---------------------------------------------------------------------------
// The guide thread
// ---------------------------------------------------------------------------

struct Ctx {
    g: Arc<Mutex<Guide>>,
    rd: Reader,
    paint: Painter,
    notes: Arc<Mutex<Vec<String>>>,
    stop: StopSignal,
    /// The stop generation the guide started at: a stop, even one resumed since, ends it.
    gen0: u64,
    esc: Arc<AtomicU64>,
    dim_controls: usize,
    /// `SKYCLIMB_GUIDE_CONFINE=1` (checks): draw only around the guided window, so no wedge on the edge of
    /// the monitor the user is working on.
    confine: bool,
}

/// Per step bookkeeping kept by the thread.
#[derive(Default)]
struct Track {
    /// The read when the step became active.
    base: Option<Snap>,
    shown_at: Option<Instant>,
    missing_said: bool,
    ambiguous_said: bool,
    disabled_said: bool,
    offscreen_said: bool,
    monitor_said: bool,
    scrolled: bool,
    misses: u32,
    /// The step event went out (it waits for the target, at most MISSING_AFTER).
    step_said: bool,
    /// The menu or dialog holding this step's control closed without the step being done: go back to
    /// the step that opens it unless the step completes within a moment.
    pending_back: Option<(String, Instant)>,
    /// State changes on other controls seen in the last read: reported on the next read unless the step
    /// completed meanwhile (a dialog that closes changes its controls on the way out).
    pending_wrong: Vec<(Option<Rect>, String)>,
    pulsed: bool,
    helped: bool,
    /// Surfaces that opened by mistake and are still open: title.
    astray: Vec<String>,
    /// The agent was told the real name of a guessed control, or the list or menu to open first.
    renamed_said: bool,
    via_said: bool,
    /// Reads that changed something while this step stayed undone (the watchdog), and the signature
    /// of the last full read they are counted against.
    changes: u32,
    last_sig: Option<u64>,
    stuck_said: bool,
    /// Since when the step's control has been missing with nothing to open first.
    missing_since: Option<Instant>,
}

fn lock(g: &Arc<Mutex<Guide>>) -> std::sync::MutexGuard<'_, Guide> {
    match g.lock() {
        Ok(x) => x,
        Err(p) => p.into_inner(),
    }
}

impl Ctx {
    fn emit(&self, kind: &'static str, step: Option<usize>, text: String) -> Event {
        lock(&self.g).emit(kind, step, text, &self.notes)
    }

    fn run(mut self) {
        let mode = lock(&self.g).mode;
        let esc0 = self.esc.load(Ordering::SeqCst);
        let mut esc_seen = esc0;
        let mut prev: Option<Snap> = None;
        let mut tr = Track::default();
        let mut last_change = Instant::now();
        let started = Instant::now();
        let mut was_paused = false;
        let mut first = true;
        // Window events wake the loop at once; the ticks are the fallback for programs that send none.
        let watch = crate::sys::winevent::watch(self.rd.pid);
        let mut events_seen = crate::sys::winevent::count();
        // After a provisional read, the full read that confirms it comes at once.
        let mut confirm = false;
        let mut fast_run = 0u32;
        // Window event to the next step's marks, per step change (ms), for the trace.
        let mut lat: Vec<u64> = Vec::new();
        loop {
            // With events, the ticks only catch programs that change without telling; polling fast would
            // keep a read in flight when the user acts and delay the one that sees it.
            let tick = if watch.is_some() {
                TICK_EVENTS
            } else if last_change.elapsed() < FAST_FOR {
                TICK_FAST
            } else {
                TICK_SLOW
            };
            let t_wait = Instant::now();
            // When a window event ended the wait: the user (or the app) just did something.
            let mut woke: Option<Instant> = None;
            if !first && !confirm {
                let t = Instant::now();
                // A control from the caller (pause, resume, next, back, stop, a step done for the
                // user) wakes the loop too, so it never waits out a slow poll.
                let poked = |was_paused: bool| {
                    let g = lock(&self.g);
                    g.paused != was_paused || (!g.paused && !g.busy && !g.cmds.is_empty()) || g.stopped.is_some()
                };
                while t.elapsed() < tick
                    && crate::sys::winevent::count() == events_seen
                    && self.esc.load(Ordering::SeqCst) == esc_seen
                    && !poked(was_paused)
                {
                    thread::sleep(Duration::from_millis(3));
                }
                if crate::sys::winevent::count() != events_seen {
                    woke = Some(Instant::now());
                }
                // A click sends a burst (focus, then the menu or dialog it opens): let it settle for a
                // moment so one read sees all of it.
                let burst = Instant::now();
                let mut last = crate::sys::winevent::count();
                while burst.elapsed() < Duration::from_millis(30) {
                    thread::sleep(Duration::from_millis(8));
                    let c = crate::sys::winevent::count();
                    if c == last {
                        break;
                    }
                    last = c;
                }
            }
            events_seen = crate::sys::winevent::count();
            first = false;
            // Stops: Esc twice or any stop, the window closing, a stop control, a replacement.
            let stop_why = if !self.stop.current(self.gen0) {
                Some(
                    if self.stop.is_set() {
                        "Esc twice or a stop"
                    } else {
                        "the request was corrected or stopped"
                    }
                    .to_string(),
                )
            } else if !win32::is_window(self.rd.h) {
                Some("the window closed".to_string())
            } else if mode == Mode::Preview && started.elapsed() > PREVIEW_HOLD {
                Some("preview held long enough".to_string())
            } else {
                lock(&self.g).stopped.clone()
            };
            if let Some(why) = stop_why {
                self.paint.clear();
                let mut g = lock(&self.g);
                g.stopped.get_or_insert(why.clone());
                if mode == Mode::Guide && !g.finished && !g.failed {
                    let cur = g.cur;
                    g.emit("stopped", Some(cur), why, &self.notes);
                }
                return;
            }
            // A single Esc pauses and hides the marks (the key watcher already cleared them).
            let esc = self.esc.load(Ordering::SeqCst);
            if esc != esc_seen {
                esc_seen = esc;
                let mut g = lock(&self.g);
                if !g.paused {
                    g.paused = true;
                    let cur = g.cur;
                    g.emit(
                        "paused",
                        Some(cur),
                        "Esc: paused, marks hidden; Esc again stops".into(),
                        &self.notes,
                    );
                }
            }
            let (paused, busy) = {
                let g = lock(&self.g);
                (g.paused, g.busy)
            };
            if paused {
                if !was_paused {
                    self.paint.clear();
                    lock(&self.g).ring = None;
                    was_paused = true;
                }
                continue;
            }
            if was_paused {
                was_paused = false;
                tr = Track::default();
                prev = None;
            }
            if busy {
                // The agent is doing steps: show nothing of ours over its pointer, read nothing.
                if !self.paint.p.rings.is_empty() {
                    self.paint.clear();
                }
                prev = None;
                tr.base = None;
                continue;
            }
            let t_read = Instant::now();
            // Right after the user acted: the narrow read first (only what opened, or the step's own
            // controls), then the full read that confirms it on the next turn of the loop.
            let mut fast_uia: Option<Duration> = None;
            let fast = match (&prev, woke) {
                (Some(p), Some(_)) if mode == Mode::Guide && !confirm && fast_run < FAST_IN_A_ROW => {
                    let now = self.rd.surfaces_now();
                    let keys = self.step_keys(p);
                    self.rd.read_fast(p, &now, &keys)
                }
                _ => None,
            };
            let snap = match fast {
                Some((s, uia)) => {
                    fast_uia = Some(uia);
                    Some(s)
                }
                None => self.rd.read(),
            };
            let Some(snap) = snap else {
                confirm = false;
                trace(format_args!("read failed after {} ms", t_read.elapsed().as_millis()));
                continue;
            };
            confirm = !snap.fast.is_empty();
            fast_run = if confirm { fast_run + 1 } else { 0 };
            let read_ms = t_read.elapsed().as_millis();
            if prev.as_ref().is_none_or(|p| changed(p, &snap)) {
                last_change = Instant::now();
            }
            let cur0 = lock(&self.g).cur;
            match mode {
                Mode::Preview => {
                    if prev.is_none() {
                        self.preview(&snap);
                    } else {
                        self.preview_follow(&snap);
                    }
                }
                Mode::Guide => {
                    let t_step = Instant::now();
                    if self.step(&snap, prev.as_ref(), &mut tr) {
                        last_change = Instant::now();
                    }
                    let cur1 = lock(&self.g).cur;
                    // Window event to marks for a step change: what the user waits for.
                    let to_marks = woke.filter(|_| cur1 != cur0).map(|w| w.elapsed().as_millis() as u64);
                    if let Some(ms) = to_marks {
                        lat.push(ms);
                    }
                    if cur1 != cur0 || read_ms > 60 || !snap.fast.is_empty() {
                        trace(format_args!(
                            "step {cur0}->{cur1}: waited {} ms (events {}), read {} {read_ms} ms{} ({} lines), step+paint {} ms{}",
                            t_read.duration_since(t_wait).as_millis(),
                            events_seen,
                            if snap.fast.is_empty() { "full" } else { snap.fast },
                            fast_uia.map(|u| format!(" (uia {} ms)", u.as_millis())).unwrap_or_default(),
                            snap.lines.len(),
                            t_step.elapsed().as_millis(),
                            to_marks.map(|ms| format!(", event to marks {ms} ms")).unwrap_or_default()
                        ));
                    }
                    if lock(&self.g).finished {
                        let (p50, p95) = p50_p95(&lat);
                        trace(format_args!(
                            "event to marks over {} step changes: p50 {p50} ms p95 {p95} ms",
                            lat.len()
                        ));
                        thread::sleep(Duration::from_millis(CHECK_MS as u64));
                        self.paint.clear();
                        return;
                    }
                    self.idle(&mut tr, last_change);
                }
            }
            prev = Some(snap);
        }
    }

    fn idle(&mut self, tr: &mut Track, last_change: Instant) {
        let quiet = last_change.elapsed().min(tr.shown_at.map_or(Duration::ZERO, |t| t.elapsed()));
        if quiet >= IDLE_PULSE && !tr.pulsed {
            tr.pulsed = true;
            if let Some((id, ..)) = self.paint.p.rings.first() {
                let _ = self.paint.ov.replay(*id);
            }
        }
        if quiet >= IDLE_HELP && !tr.helped {
            tr.helped = true;
            let cur = lock(&self.g).cur;
            self.emit("idle", Some(cur), "no progress for 20 s; offer help".into());
        }
    }

    /// Steps whose control is on screen now.
    fn list_items(&self, cur: usize) -> Vec<(String, TargetState)> {
        let g = lock(&self.g);
        g.steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let st = match g.marks[i] {
                    "done" | "skipped" => TargetState::Done,
                    _ if i == cur => TargetState::Active,
                    _ => TargetState::Next,
                };
                let mut t = callout_text(s);
                if g.marks[i] == "skipped" {
                    t.push_str(" (already done)");
                }
                (t, st)
            })
            .collect()
    }

    // ----------------------------------------------------------------- preview

    fn preview_want(&self, s: &Snap) -> (Want, Vec<String>) {
        let g = lock(&self.g);
        let mut w = Want::default();
        let mut lines = Vec::new();
        let mut rects: Vec<Option<Rect>> = Vec::new();
        for (i, st) in g.steps.iter().enumerate() {
            let res = locate(st.tgt.as_ref(), s);
            let r = match &res {
                Res::One(k) if visible(s.node(*k)) => rect(s.node(*k).rect),
                _ => None,
            };
            rects.push(r);
            let line = match (&res, r) {
                (Res::One(_), Some(r)) => {
                    w.rings.push((r, TargetState::Planned, Some(i as u32 + 1)));
                    "on screen".to_string()
                }
                (Res::One(_), None) => "out of view".into(),
                (Res::Window, _) => "the window".into(),
                (Res::Many(m), _) => format!("{} matches", m.len()),
                (Res::None, _) => {
                    // Anchored to the control that reveals it: the nearest earlier click or expand.
                    let parent = (0..i).rev().find(|&j| {
                        matches!(
                            g.steps[j].step.kind,
                            Kind::Act {
                                action: Action::Click | Action::Expand | Action::Select,
                                ..
                            }
                        )
                    });
                    match parent {
                        Some(j) => {
                            if let Some(pr) = rects[j] {
                                w.callouts.push((
                                    pr,
                                    format!("{} appears after step {}", st.label, j + 1),
                                    Some(format!("Step {}", i + 1)),
                                ));
                            }
                            format!("appears after step {}", j + 1)
                        }
                        None => "not found yet".into(),
                    }
                }
            };
            lines.push(line);
        }
        let items = g.steps.iter().map(|s| (callout_text(s), TargetState::Next)).collect();
        if let Some(f) = rect(s.frame) {
            w.list = Some((items, f));
        }
        (w, lines)
    }

    fn preview(&mut self, s: &Snap) {
        let (w, lines) = self.preview_want(s);
        let fresh = self.paint.apply(&w);
        if let Some(id) = fresh {
            self.paint.shown(id);
        }
        let n = lines.len();
        let mut text = String::new();
        for (i, l) in lines.iter().enumerate() {
            let _ = write!(text, "{}: {l}{}", i + 1, if i + 1 < n { "; " } else { "" });
        }
        self.emit("preview", None, text);
    }

    fn preview_follow(&mut self, s: &Snap) {
        let (w, _) = self.preview_want(s);
        self.paint.apply(&w);
    }

    // ----------------------------------------------------------------- guide

    /// Advances the guide on one read. True when something happened.
    fn step(&mut self, s: &Snap, prev: Option<&Snap>, tr: &mut Track) -> bool {
        let mut acted = false;
        // Controls from the caller.
        let cmds: Vec<Cmd> = lock(&self.g).cmds.drain(..).collect();
        for c in cmds {
            acted = true;
            let (cur, n) = {
                let g = lock(&self.g);
                (g.cur, g.steps.len())
            };
            match c {
                Cmd::Next => {
                    self.mark(cur, "skipped");
                    self.emit("skipped", Some(cur), "skipped by the user".into());
                    self.advance(cur + 1, tr);
                }
                Cmd::Back => {
                    let to = cur.saturating_sub(1);
                    self.mark(to, "waiting");
                    if cur < n {
                        self.mark(cur, "waiting");
                    }
                    self.emit("back", Some(to), "back one step".into());
                    self.goto(to, tr);
                }
                Cmd::Repeat => {
                    tr.base = None;
                    self.paint.clear();
                }
                Cmd::Did(last, ok) => {
                    for i in cur..=last.min(n.saturating_sub(1)) {
                        if ok || i < last {
                            self.mark(i, "done");
                            self.emit("done", Some(i), "done by the agent".into());
                        }
                    }
                    let to = if ok { last + 1 } else { last };
                    self.goto(to, tr);
                }
            }
        }
        loop {
            let (cur, n) = {
                let g = lock(&self.g);
                (g.cur, g.steps.len())
            };
            if cur >= n {
                let mut g = lock(&self.g);
                if !g.finished {
                    g.finished = true;
                    g.emit("finished", None, format!("all {n} steps done"), &self.notes);
                }
                return true;
            }
            let base_new = tr.base.is_none();
            if base_new {
                tr.base = Some(s.clone());
                // Already true before the user did anything: skip it and say so.
                let gs = self.gstep(cur);
                if post(&gs, s) == Some(true) && !matches!(gs.step.kind, Kind::Wait(_)) {
                    self.mark(cur, "skipped");
                    self.emit("skipped", Some(cur), format!("already done: {}", human(&gs)));
                    self.advance(cur + 1, tr);
                    acted = true;
                    continue;
                }
                self.mark(cur, "active");
            } else if let Some(how) = self.completed(cur, s, prev, tr) {
                acted = true;
                self.finish_step(cur, s, tr, &how);
                continue;
            }
            // Later steps satisfied by what the user did: jump.
            if !base_new && let Some(j) = self.jumped(cur, s, tr) {
                acted = true;
                for k in cur..j {
                    self.mark(k, "skipped");
                }
                self.mark(j, "done");
                self.emit("jumped", Some(j), format!("the user already did step {}; skipping ahead", j + 1));
                self.advance(j + 1, tr);
                continue;
            }
            if let Some(p) = prev {
                acted |= self.wrong(cur, s, p, tr);
            }
            if let Some((t, at)) = tr.pending_back.clone()
                && at.elapsed() >= PENDING_BACK
                && cur > 0
            {
                tr.pending_back = None;
                let back = self.gstep(cur - 1);
                if matches!(locate(back.tgt.as_ref(), s), Res::One(_)) {
                    self.mark(cur, "waiting");
                    self.mark(cur - 1, "waiting");
                    self.emit("back", Some(cur - 1), format!("{} closed; {} again", quote(&t), human(&back)));
                    self.goto(cur - 1, tr);
                    acted = true;
                    continue;
                }
            }
            // Watchdog: the window keeps changing and the step stays undone; tell the agent once what
            // is on screen now, so it can send a corrected guide instead of waiting.
            if s.fast.is_empty() {
                let now = sig(s);
                if tr.last_sig.is_some_and(|x| x != now) {
                    tr.changes += 1;
                }
                tr.last_sig = Some(now);
            }
            if tr.changes >= STUCK_CHANGES && !tr.stuck_said {
                tr.stuck_said = true;
                let gs = self.gstep(cur);
                let there = steps::on_screen(&s.view, want_name(&gs), &*s.front_lines(), SHOW_NAMES, FAKE_REF);
                self.emit(
                    "stuck",
                    Some(cur),
                    format!(
                        "no progress on {} after {} changes in the window; on screen now: {there}",
                        quote(&callout_text(&gs)),
                        tr.changes
                    ),
                );
            }
            self.show(cur, s, tr, base_new);
            return acted;
        }
    }

    /// The active step's control and the next one's, as found in `p`: what a narrow read re-reads.
    fn step_keys(&self, p: &Snap) -> Vec<Key> {
        let (cur, n) = {
            let g = lock(&self.g);
            (g.cur, g.steps.len())
        };
        (cur..n.min(cur + 2))
            .filter_map(|j| match locate(self.gstep(j).tgt.as_ref(), p) {
                Res::One(i) if !p.lines[i].key.0.is_empty() => Some(p.lines[i].key.clone()),
                _ => None,
            })
            .collect()
    }

    fn gstep(&self, i: usize) -> GStep {
        let g = lock(&self.g);
        let s = &g.steps[i];
        GStep {
            step: s.step.clone(),
            raw: s.raw.clone(),
            tgt: s.tgt.clone(),
            to: s.to.clone(),
            label: s.label.clone(),
        }
    }

    fn mark(&self, i: usize, m: &'static str) {
        let mut g = lock(&self.g);
        if i < g.marks.len() {
            g.marks[i] = m;
        }
    }

    /// Makes step `to` active. Windows opened by mistake stay remembered (their closing is a recovery).
    fn goto(&mut self, to: usize, tr: &mut Track) {
        {
            let mut g = lock(&self.g);
            g.cur = to.min(g.steps.len());
        }
        let astray = std::mem::take(&mut tr.astray);
        *tr = Track::default();
        tr.astray = astray;
    }

    fn advance(&mut self, to: usize, tr: &mut Track) {
        self.goto(to, tr);
    }

    /// How the user completed step `i`, if they did.
    fn completed(&self, i: usize, s: &Snap, prev: Option<&Snap>, tr: &Track) -> Option<String> {
        let gs = self.gstep(i);
        let base = tr.base.as_ref()?;
        match post(&gs, s) {
            Some(true) => return Some(format!("done by the user: {}", human(&gs))),
            Some(false) if !is_click(&gs) => return None,
            _ => {}
        }
        // A menu or dialog opened whose title names the control: File opens "File menu", Export… opens
        // "Export". This holds whatever the later steps name, so a guessed name in the next step cannot
        // make the right click look like a wrong turn.
        if is_click(&gs) {
            let mut names = vec![gs.label.clone()];
            if let Res::One(a) = locate(gs.tgt.as_ref(), base) {
                names.push(base.node(a).name.clone());
            }
            if let Some(t) = opened_named(base, s, &names) {
                return Some(format!("done by the user: {} ({} opened)", human(&gs), quote(t)));
            }
        }
        // A click leaves nothing on its own control: look for what it causes. A state change on the control
        // itself (focus comes first, on the press) counts once the next step's control is there to show.
        let was = locate(gs.tgt.as_ref(), base);
        let now = locate(gs.tgt.as_ref(), s);
        let n_steps = lock(&self.g).steps.len();
        let next_ready = i + 1 >= n_steps || matches!(locate(self.gstep(i + 1).tgt.as_ref(), s), Res::One(_) | Res::Window | Res::Many(_));
        if next_ready && let (Res::One(a), Res::One(b)) = (&was, &now) {
            let (x, y) = (seen(base.node(*a)), seen(s.node(*b)));
            if (y.focused && !x.focused) || x.toggle != y.toggle || x.expand != y.expand || x.selected != y.selected {
                return Some(format!("done by the user: {}", human(&gs)));
            }
        }
        // The next step's control appeared.
        let n = lock(&self.g).steps.len();
        if i + 1 < n {
            let next = self.gstep(i + 1);
            let then = locate(next.tgt.as_ref(), base);
            let nowr = locate(next.tgt.as_ref(), s);
            if !matches!(then, Res::One(_)) && matches!(nowr, Res::One(_)) && next.tgt.as_ref().is_some_and(|t| *t != Tgt::Window) {
                return Some(format!("done by the user: {}", human(&gs)));
            }
        }
        // The control went away with its menu or dialog just now, and nothing else opened instead (a menu
        // that closes because another one opened is a wrong turn, not this step).
        let _ = prev;
        let stray = s.surfaces.iter().any(|(w, t)| {
            !t.trim().is_empty()
                && !base.surfaces.iter().any(|(x, _)| x == w)
                && !s
                    .lines
                    .iter()
                    .enumerate()
                    .any(|(k, _)| s.surface_of(k) == *t && self.targets_line(i, s, k))
        });
        if let Res::One(a) = was
            && now == Res::None
            && !stray
        {
            let surf = base.surface_of(a);
            let closed = base.root[a] != 0 && !s.surfaces.iter().any(|(_, t)| *t == surf);
            if closed {
                return Some(format!("done by the user: {} ({} closed)", human(&gs), quote(&surf)));
            }
        }
        None
    }

    /// Is `line` the control of step `from` or one of the three after it?
    fn targets_line(&self, from: usize, s: &Snap, line: usize) -> bool {
        let n = lock(&self.g).steps.len();
        (from..n.min(from + 4)).any(|j| match locate(self.gstep(j).tgt.as_ref(), s) {
            Res::One(k) => k == line,
            Res::Many(m) => m.contains(&line),
            _ => false,
        })
    }

    fn finish_step(&mut self, i: usize, s: &Snap, tr: &mut Track, how: &str) {
        // The check goes where the control was.
        let r = tr
            .base
            .as_ref()
            .and_then(|b| match locate(self.gstep(i).tgt.as_ref(), b) {
                Res::One(k) => rect(b.node(k).rect),
                _ => None,
            })
            .or_else(|| match locate(self.gstep(i).tgt.as_ref(), s) {
                Res::One(k) => rect(s.node(k).rect),
                _ => None,
            });
        if let Some(r) = r {
            self.paint.flash(r, TargetState::Done, CHECK_MS);
        }
        self.mark(i, "done");
        self.emit("done", Some(i), how.to_string());
        self.advance(i + 1, tr);
    }

    /// A later step (up to three ahead) whose state-based outcome became true since this step was shown.
    fn jumped(&self, cur: usize, s: &Snap, tr: &Track) -> Option<usize> {
        let base = tr.base.as_ref()?;
        let n = lock(&self.g).steps.len();
        for j in (cur + 1..n.min(cur + 4)).rev() {
            let gs = self.gstep(j);
            if is_click(&gs) {
                // A click leaves no state: the same signs as for the active step (the next step's control
                // appearing, its menu closing with it) show it was done, as after "go back" to File when
                // Export… is then picked from the menu that is still open.
                if self.completed(j, s, None, tr).is_some() {
                    return Some(j);
                }
                continue;
            }
            if matches!(gs.step.kind, Kind::Wait(_) | Kind::Assert(_)) {
                continue;
            }
            if post(&gs, s) == Some(true) && post(&gs, base) == Some(false) {
                return Some(j);
            }
        }
        None
    }

    /// Changes since the last read that are not this step: reported by name, with the way back.
    fn wrong(&mut self, cur: usize, s: &Snap, p: &Snap, tr: &mut Track) -> bool {
        let n = lock(&self.g).steps.len();
        // This step, the three after it, and the one just done (its own effects are not wrong).
        let later: Vec<GStep> = (cur.saturating_sub(1)..n.min(cur + 4)).map(|j| self.gstep(j)).collect();
        // The control the active step is shown through (its closed list or its menu) is not wrong either.
        let via = (cur < n)
            .then(|| self.via(&self.gstep(cur), p, true))
            .flatten()
            .map(|v| p.lines[v.0].key.clone());
        let is_target = |snap: &Snap, line: usize| {
            via.as_ref().is_some_and(|k| *k == snap.lines[line].key && !k.0.is_empty())
                || later.iter().any(|g| match locate(g.tgt.as_ref(), snap) {
                    Res::One(k) => k == line,
                    Res::Many(m) => m.contains(&line),
                    _ => false,
                })
        };
        let mut said = false;
        // Titles that a step's control (or the menu the active step's command usually lives in) names.
        let mut names: Vec<String> = later.iter().map(|g| g.label.clone()).collect();
        if let Some(m) = steps::usual_menu(&self.gstep(cur.min(n.saturating_sub(1))).label) {
            names.push(m.to_string());
        }
        // Windows and menus that opened (untitled ones are drop-down lists and tooltips).
        for (w, t) in &s.surfaces {
            if t.trim().is_empty() || p.surfaces.iter().any(|(x, _)| x == w) {
                continue;
            }
            let holds_target = s.lines.iter().enumerate().any(|(i, _)| s.surface_of(i) == *t && is_target(s, i));
            if holds_target || names.iter().any(|x| steps::title_names(t, x)) {
                continue;
            }
            tr.astray.push(t.clone());
            tr.misses += 1;
            self.emit("wrong", Some(cur), format!("that opened {}; {}", quote(t), way_back(s, t)));
            said = true;
        }
        // Windows and menus that closed.
        for (w, t) in &p.surfaces {
            if s.surfaces.iter().any(|(x, _)| x == w) {
                continue;
            }
            if let Some(k) = tr.astray.iter().position(|a| a == t) {
                tr.astray.remove(k);
                self.emit("recovered", Some(cur), format!("{} closed; back on track", quote(t)));
                said = true;
                continue;
            }
            // The step's own control was in it: back to the step that opens it, unless the step turns out
            // done (the menu closed because its item was clicked).
            let gs = self.gstep(cur);
            if let Res::One(k) = locate(gs.tgt.as_ref(), p)
                && p.surface_of(k) == *t
                && cur > 0
                && tr.pending_back.is_none()
            {
                tr.pending_back = Some((t.clone(), Instant::now()));
            }
        }
        // State that changed on other controls.
        let mut changes: Vec<(usize, String)> = Vec::new();
        for (i, l) in s.lines.iter().enumerate() {
            if l.key.0.is_empty() || l.parent.is_none() || s.node(i).control_type == 50037 {
                continue;
            }
            let Some(j) = p.by_key(&l.key) else { continue };
            let (a, mut b) = (seen(p.node(j)), seen(s.node(i)));
            // A value that disappears is a control going away, not the user.
            if b.value.as_deref().is_none_or(str::is_empty) {
                b.value = a.value.clone();
            }
            if a == b || is_target(s, i) {
                continue;
            }
            let name = el_name(s, i);
            let what = if a.toggle != b.toggle {
                let on = b.toggle == Some(1);
                Some(format!(
                    "{} {name}; {} it again to undo",
                    if on { "ticked" } else { "unticked" },
                    if on { "untick" } else { "tick" }
                ))
            } else if a.expand != b.expand {
                Some(format!("{} {name}", if b.expand == Some(1) { "opened" } else { "closed" }))
            } else if a.selected != b.selected && b.selected {
                Some(format!("chose {name}"))
            } else if a.value != b.value {
                Some(format!("changed {name}; Ctrl+Z undoes it"))
            } else if b.focused && !a.focused && s.node(i).has_invoke {
                Some(format!("went to {name}"))
            } else {
                None
            };
            if let Some(w) = what {
                changes.push((i, w));
            }
        }
        changes.truncate(2);
        let fresh: Vec<(Option<Rect>, String)> = changes.into_iter().map(|(i, w)| (rect(s.node(i).rect), w)).collect();
        for (r, w) in std::mem::replace(&mut tr.pending_wrong, fresh) {
            tr.misses += 1;
            if let Some(r) = r {
                self.paint.flash(r, TargetState::Wrong, WRONG_MS);
            }
            self.emit("wrong", Some(cur), w);
            said = true;
        }
        said
    }

    /// Draws step `cur` for this read and reports its target's state once.
    fn show(&mut self, cur: usize, s: &Snap, tr: &mut Track, base_new: bool) {
        let gs = self.gstep(cur);
        let n = lock(&self.g).steps.len();
        let tag = Some(format!("Step {} of {n}", cur + 1));
        let text = callout_text(&gs);
        let mut w = Want::default();
        let mut state_ev: Option<(&'static str, String)> = None;
        // Events after the step's own: a guessed name's real one, the list or menu to open first, a failure.
        let mut extra: Vec<(&'static str, String)> = Vec::new();
        let mut anchor: Option<Rect> = None;
        let shown_for = tr.base.as_ref().map_or(Duration::ZERO, |b| b.at.elapsed());
        let mut res = locate(gs.tgt.as_ref(), s);
        if res == Res::None && shown_for >= LOOSE_AFTER {
            res = locate_in(gs.tgt.as_ref(), s, true);
        }
        if let Res::One(i) = res
            && !tr.renamed_said
            && let Some(want) = renamed(gs.tgt.as_ref(), s, i)
        {
            tr.renamed_said = true;
            extra.push(("renamed", format!("{} is {} here; the guide uses it", quote(&want), el_name(s, i))));
        }
        if res != Res::None {
            tr.missing_since = None;
        }
        let is_window = res == Res::Window;
        match res {
            Res::One(i) => {
                let node = s.node(i).clone();
                tr.missing_said = false;
                if !visible(&node) {
                    // Out of view inside a scroll container: a wedge at its edge.
                    if let Some((_, cr)) = scroller(s, i) {
                        let el = if node.rect[2] > node.rect[0] { node.rect } else { cr };
                        let (x, y, dir) = chevron(cr, el);
                        w.wedge = Some((x, y, side_of(dir)));
                        let at = Rect::from_xywh(x - 8, y - 8, 16, 16);
                        w.callouts
                            .push((at, format!("{} is out of view; scroll {dir}", gs.label), tag.clone()));
                        if !tr.offscreen_said {
                            tr.offscreen_said = true;
                            state_ev = Some(("offscreen", format!("{} is out of view; scroll {dir} in the list", el_name(s, i))));
                        }
                        let scroll = lock(&self.g).scroll;
                        // R5-7: only while the user is quiet; otherwise a later look tries again.
                        if scroll && !tr.scrolled && node.has_scroll_item && !s.lines[i].key.0.is_empty() && (self.rd.quiet)() {
                            tr.scrolled = self.rd.scroll_into_view(&s.lines[i].key, &self.stop, self.gen0);
                        }
                    }
                } else if !node.enabled {
                    let r = rect(node.rect);
                    if let Some(r) = r {
                        w.rings.push((r, TargetState::Disabled, None));
                        anchor = Some(r);
                    }
                    let why = disabled_reason(s, i);
                    if let Some(r) = r {
                        w.callouts.push((r, format!("{} is off: {why}", gs.label), tag.clone()));
                    }
                    if !tr.disabled_said {
                        tr.disabled_said = true;
                        state_ev = Some(("disabled", format!("{} is disabled: {why}", el_name(s, i))));
                    }
                } else if let Some(r) = rect(node.rect) {
                    w.rings.push((r, TargetState::Active, None));
                    w.callouts.push((r, text.clone(), tag.clone()));
                    anchor = Some(r);
                    if !self.confine
                        && let Some(mw) = monitor_wedge(node.rect)
                    {
                        w.wedge = Some(mw);
                        if !tr.monitor_said {
                            tr.monitor_said = true;
                            state_ev = Some(("other_monitor", format!("{} is on another monitor", el_name(s, i))));
                        }
                    }
                }
            }
            Res::Many(m) => {
                for &k in m.iter().take(5) {
                    if let Some(r) = rect(s.node(k).rect) {
                        w.rings.push((r, TargetState::Candidate, None));
                    }
                }
                if let Some(r) = m.first().and_then(|&k| rect(s.node(k).rect)) {
                    w.callouts
                        .push((r, format!("{} matches {}. Which one?", m.len(), gs.label), tag.clone()));
                }
                if !tr.ambiguous_said {
                    tr.ambiguous_said = true;
                    let names: Vec<String> = m.iter().take(4).map(|&k| format!("e{}", s.view.items[k].r)).collect();
                    let names: Vec<String> = names
                        .into_iter()
                        .filter(|n| n[1..].parse::<u64>().is_ok_and(|v| v < FAKE_REF))
                        .collect();
                    state_ev = Some((
                        "ambiguous",
                        format!(
                            "{} controls match {}; which one?{}",
                            m.len(),
                            quote(&gs.label),
                            if names.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", names.join(" "))
                            }
                        ),
                    ));
                }
            }
            Res::None => {
                if let Some((c, how, said)) = self.via(&gs, s, shown_for >= LOOSE_AFTER) {
                    // Not there until a list or menu opens: that control is the step for now (the
                    // step becomes two: open the parent, then the item).
                    let node = s.node(c);
                    if visible(node)
                        && let Some(r) = rect(node.rect)
                    {
                        w.rings.push((r, TargetState::Active, None));
                        w.callouts.push((r, how, tag.clone()));
                        anchor = Some(r);
                    }
                    tr.missing_since = None;
                    if !tr.via_said {
                        tr.via_said = true;
                        extra.push(("via", said));
                    }
                } else {
                    // Not there (yet): no mark on it; say what is missing, and what is there, after a
                    // moment; give up after a longer one.
                    let gone_for = tr.missing_since.get_or_insert_with(Instant::now).elapsed();
                    let there = || steps::on_screen(&s.view, want_name(&gs), &*s.front_lines(), SHOW_NAMES, FAKE_REF);
                    if shown_for >= MISSING_AFTER && !tr.missing_said {
                        tr.missing_said = true;
                        state_ev = Some((
                            "missing",
                            format!(
                                "{} is not in the window; still looking. On screen now: {}",
                                quote(&gs.label),
                                there()
                            ),
                        ));
                    }
                    if let Some(f) = rect(s.frame) {
                        let top = Rect::from_xywh(f.left, f.top, f.width(), 32.min(f.height()));
                        if shown_for >= MISSING_AFTER {
                            w.callouts.push((top, format!("Can't find {} yet", gs.label), tag.clone()));
                        }
                    }
                    if gone_for >= FAIL_AFTER && shown_for >= FAIL_AFTER {
                        let mut g = lock(&self.g);
                        if !g.failed {
                            g.failed = true;
                            g.stopped = Some(format!("{} not found", quote(&gs.label)));
                            drop(g);
                            extra.push((
                                "failed",
                                format!(
                                    "step {} of {n}: {} is not on screen after {} s; on screen now: {}. Start a new guide that names these controls",
                                    cur + 1,
                                    quote(&gs.label),
                                    FAIL_AFTER.as_secs(),
                                    there()
                                ),
                            ));
                        }
                    }
                }
            }
            Res::Window => {
                if let Some(f) = rect(s.frame) {
                    let top = Rect::from_xywh(f.left + f.width() / 2 - 20, f.top, 40, 30);
                    w.callouts.push((top, text.clone(), tag.clone()));
                }
            }
        }
        // At most one faint dashed ring on the next control.
        if cur + 1 < n
            && !w.rings.is_empty()
            && let Res::One(k) = locate(self.gstep(cur + 1).tgt.as_ref(), s)
            && visible(s.node(k))
            && let Some(r) = rect(s.node(k).rect)
            && !w.rings.iter().any(|x| x.0 == r)
        {
            w.rings.push((r, TargetState::Next, None));
        }
        if let Some(f) = rect(s.frame) {
            w.list = Some((self.list_items(cur), f));
            // Dim around the target: after two misses, or in a crowded window.
            if let Some(a) = anchor
                && (tr.misses >= MISSES_FOR_DIM || s.lines.len() > self.dim_controls)
            {
                w.scrim = Some((f, a));
            }
        }
        let fresh = self.paint.apply(&w);
        lock(&self.g).ring = w.rings.first().filter(|r| r.1 != TargetState::Next).map(|r| r.0);
        if let Some(a) = anchor {
            self.paint.park(a);
        }
        if base_new {
            tr.shown_at = Some(Instant::now());
        }
        // The step event, once its target is resolved (late-bound: a control that appears after the last
        // step waits up to MISSING_AFTER).
        let since = tr.base.as_ref().map_or(Duration::ZERO, |b| b.at.elapsed());
        let resolved = anchor.is_some() || !w.rings.is_empty() || w.wedge.is_some() || is_window;
        if !tr.step_said && (resolved || since >= MISSING_AFTER) {
            tr.step_said = true;
            // The marks are on screen, then the event.
            if let Some(id) = fresh {
                self.paint.shown(id);
            }
            let where_ = if resolved { "" } else { " (no mark yet)" };
            self.emit("step", Some(cur), format!("{text}{where_}"));
            if gs.step.demo {
                self.demo(&gs, s, anchor);
                self.emit("demo", Some(cur), format!("showed how: {}", human(&gs)));
                if let Some(a) = anchor {
                    self.paint.parked = None;
                    self.paint.park(a);
                }
            }
        }
        if let Some((k, t)) = state_ev {
            self.emit(k, Some(cur), t);
        }
        for (k, t) in extra {
            self.emit(k, Some(cur), t);
        }
    }

    /// For a step whose control is not there: the control to use first, with the callout and the
    /// event text. The closed list its item is in, or the menu its command usually lives in when that
    /// menu is closed.
    fn via(&self, gs: &GStep, s: &Snap, late: bool) -> Option<(usize, String, String)> {
        let name = want_name(gs)?;
        if let Some((c, _)) = list_of(gs, s) {
            let list = s.node(c).name.trim().trim_end_matches(':').to_string();
            return Some((
                c,
                format!("Open {} and choose {}", quote(&list), quote(name)),
                format!(
                    "{} is an item of the closed list {}; the list is marked to open first",
                    quote(name),
                    el_name(s, c)
                ),
            ));
        }
        // The menu only after a moment: a dialog that is still opening holds the control.
        if !late
            || !matches!(
                gs.step.kind,
                Kind::Act {
                    action: Action::Click | Action::Select,
                    ..
                }
            )
        {
            return None;
        }
        let m = steps::usual_menu(name)?;
        if s.surfaces.iter().any(|(_, t)| steps::title_names(t, m)) {
            return None; // that menu is open and the command is not in it
        }
        let opener = steps::Selector {
            name: Some(m.to_string()),
            ..Default::default()
        };
        let Found::One(i) = resolve(&s.view, &opener) else { return None };
        (s.node(i).enabled && !s.in_surface(i)).then(|| {
            (
                i,
                format!("Open {m}, then choose {}", quote(name)),
                format!(
                    "{} is not on screen; it is usually in the {m} menu, marked to open first",
                    quote(name)
                ),
            )
        })
    }
}

impl Ctx {
    /// Shows a step with the agent pointer without acting: a click glides there and pulses, a drag
    /// travels a dashed curved path twice, a key press shows keycaps beside the pointer. No input is sent.
    fn demo(&mut self, gs: &GStep, s: &Snap, anchor: Option<Rect>) {
        let ov = self.paint.ov.clone();
        let centre = |r: Rect| r.center();
        let glide = |x: i32, y: i32, ms: u32| {
            let mut mo = MoveOptions::label(String::new());
            mo.duration_ms = Some(ms);
            mo.wait = true;
            let _ = ov.move_to(x, y, mo);
        };
        let action = match &gs.step.kind {
            Kind::Act { action, .. } => *action,
            _ => return,
        };
        match action {
            Action::Drag => {
                let Some(a) = anchor else { return };
                let to = match locate(gs.to.as_ref(), s) {
                    Res::One(k) => rect(s.node(k).rect),
                    _ => None,
                };
                let Some(b) = to else { return };
                let (p0, p1) = (centre(a), centre(b));
                let trail = ov.annotate(Shape::Trail { from: p0, to: p1 }, opts().ttl(4000));
                for _ in 0..2 {
                    glide(p0.0, p0.1, 300);
                    thread::sleep(Duration::from_millis(150));
                    glide(p1.0, p1.1, 800);
                    thread::sleep(Duration::from_millis(250));
                }
                if let Ok(id) = trail {
                    let _ = ov.clear(Clear::Id(id));
                }
            }
            Action::Press | Action::Type => {
                let keys: Vec<String> = match (&gs.step.kind, action) {
                    (Kind::Act { value: Some(v), .. }, Action::Press) => {
                        v.split('+').map(|k| cap(k.trim())).filter(|k| !k.is_empty()).take(4).collect()
                    }
                    _ => vec!["Type".into()],
                };
                let at = anchor
                    .map(centre)
                    .or_else(|| rect(s.frame).map(|f| (f.left + f.width() / 2, f.top + 60)));
                let Some((x, y)) = at else { return };
                glide(x, y, 400);
                let chips = ov.annotate(
                    Shape::Keys {
                        keys,
                        x: x + 18,
                        y: y + 22,
                    },
                    opts().ttl(2500),
                );
                thread::sleep(Duration::from_millis(1600));
                if let Ok(id) = chips {
                    let _ = ov.clear(Clear::Id(id));
                }
            }
            _ => {
                let Some(a) = anchor else { return };
                let (x, y) = centre(a);
                glide(x, y, 450);
                let _ = ov.click_pulse();
                thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// A key name as printed on a keycap: "ctrl" is "Ctrl", "s" is "S".
fn cap(k: &str) -> String {
    let mut c = k.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Where a wedge goes for an element outside its scroll container: (x, y, direction).
fn chevron(cont: [i32; 4], el: [i32; 4]) -> (i32, i32, &'static str) {
    let (cx, cy) = ((el[0] + el[2]) / 2, (el[1] + el[3]) / 2);
    let mid = |lo: i32, hi: i32, v: i32| if hi - lo > 40 { v.clamp(lo + 20, hi - 20) } else { (lo + hi) / 2 };
    let dir = if cy >= cont[3] || (cy > cont[1] && el[1] >= cont[3] - 2) {
        "down"
    } else if cy <= cont[1] {
        "up"
    } else if cx < cont[0] {
        "left"
    } else if cx > cont[2] {
        "right"
    } else {
        "down"
    };
    match dir {
        "up" => (mid(cont[0], cont[2], cx), cont[1] + 4, dir),
        "down" => (mid(cont[0], cont[2], cx), cont[3] - 4, dir),
        "left" => (cont[0] + 4, mid(cont[1], cont[3], cy), dir),
        _ => (cont[2] - 4, mid(cont[1], cont[3], cy), dir),
    }
}

/// What the window holds (menus and dialogs, controls and their state), ignoring order and position:
/// the watchdog counts changes of this between full reads.
fn sig(s: &Snap) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut b: Vec<&str> = s.lines.iter().map(|l| l.body.as_str()).collect();
    b.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.surfaces.len().hash(&mut h);
    b.hash(&mut h);
    h.finish()
}

/// p50 and p95 of a list of ms values.
fn p50_p95(v: &[u64]) -> (u64, u64) {
    if v.is_empty() {
        return (0, 0);
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let at = |p: f64| s[((s.len() - 1) as f64 * p).round() as usize];
    (at(0.5), at(0.95))
}

/// Did anything the guide looks at change between two reads?
fn changed(a: &Snap, b: &Snap) -> bool {
    a.surfaces != b.surfaces
        || a.frame != b.frame
        || a.lines.len() != b.lines.len()
        || a.lines.iter().zip(&b.lines).any(|(x, y)| x.body != y.body || x.rect != y.rect)
}

// ---------------------------------------------------------------------------
// The engine side
// ---------------------------------------------------------------------------

impl Engine {
    /// `batch` with `mode: "guide"` or `"preview"`: starts a guide (or a preview) and returns the plan.
    pub fn guide_start(&mut self, window: &str, steps_json: &[Value], mode: Mode, scroll: bool) -> Result<String, String> {
        let t0 = Instant::now();
        let ov = self
            .pointer
            .annotations()
            .ok_or("the overlay is not available, so nothing can be shown")?;
        let pointer = self.pointer.mode() != crate::pointer::Mode::Off;
        let win = self.session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        let plan = plan(steps_json, &win.refs)?;
        let (h, pid, wn) = (win.id.hwnd, win.id.pid, win.n);
        let keymap = win.refs.key_map();
        self.guides.stop_all("replaced by a new guide");
        let id = format!("g{}", self.guides.next.fetch_add(1, Ordering::SeqCst) + 1);
        let n = plan.len();
        let rd = Reader {
            link: self.worker.clone(),
            h,
            pid,
            before: win32::top_level_windows().into_iter().collect(),
            keymap,
            epochs: self.gcfg.epochs.clone(),
            quiet: self.safety.quiet_probe(),
        };
        // The first read here, so the reply carries the resolved plan.
        let first = {
            let mut l = link::lock(&self.worker)?;
            let surf = act::surfaces(h, pid, Some(&rd.before));
            let titled = titled(&surf);
            let acq = act::read(&mut l, h, surf)?;
            make_snap(&rd.keymap, h, acq.nodes, acq.partial, titled)
        };
        let g = Guide {
            id: id.clone(),
            mode,
            wn,
            steps: plan,
            cur: 0,
            paused: false,
            stopped: None,
            finished: false,
            failed: false,
            busy: false,
            cmds: VecDeque::new(),
            events: Vec::new(),
            seq: 0,
            t0: Instant::now(),
            scroll,
            marks: vec!["waiting"; n],
            ring: None,
        };
        let mut out = format!(
            "{} {id} w{wn} \u{b7} {n} steps \u{b7} {}ms\n",
            if mode == Mode::Preview { "PREVIEW" } else { "GUIDE" },
            t0.elapsed().as_millis()
        );
        for (i, s) in g.steps.iter().enumerate() {
            // A guessed name that matches a control on screen loosely: say its real name now.
            let res = match locate(s.tgt.as_ref(), &first) {
                Res::None => match locate_in(s.tgt.as_ref(), &first, true) {
                    Res::One(k) => {
                        let r = first.view.items[k].r;
                        let reference = if r < FAKE_REF { format!("e{r} ") } else { String::new() };
                        let _ = writeln!(
                            out,
                            "{} {} (on screen as {reference}{})",
                            i + 1,
                            steps::describe(&s.step),
                            el_name(&first, k)
                        );
                        continue;
                    }
                    other => other,
                },
                other => other,
            };
            let at = match res {
                Res::One(k) if !first.node(k).enabled => format!("disabled: {}", disabled_reason(&first, k)),
                Res::One(k) if !visible(first.node(k)) => "out of view".into(),
                Res::One(k) => {
                    let r = first.view.items[k].r;
                    if r < FAKE_REF {
                        format!("on screen e{r}")
                    } else {
                        "on screen".into()
                    }
                }
                Res::Many(m) => format!("ambiguous: {} matches", m.len()),
                Res::None => match want_name(s).and_then(steps::usual_menu) {
                    Some(m) if i == 0 => format!("not on screen yet; usually in the {m} menu, which the guide marks first"),
                    _ => "not on screen yet".into(),
                },
                Res::Window => "the window".into(),
            };
            let _ = writeln!(
                out,
                "{} {}{} ({at})",
                i + 1,
                steps::describe(&s.step),
                s.step.say.as_deref().map(|t| format!(" say {}", short(t))).unwrap_or_default()
            );
        }
        if mode == Mode::Guide {
            out.push_str(
                "the user does the steps; events come as notes. Control with batch {guide, do: next|back|do-step|do-rest|stop|status}\n",
            );
        } else {
            out.push_str("nothing was done; marks stay until stopped (batch {guide, do: stop}) or replaced\n");
        }
        let g = Arc::new(Mutex::new(g));
        if let Ok(mut c) = self.guides.cur.lock() {
            *c = Some(g.clone());
        }
        let dim_controls = std::env::var("SKYCLIMB_GUIDE_DIM")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DIM_CONTROLS);
        let ctx = Ctx {
            g,
            rd,
            paint: Painter {
                ov,
                p: Painted::default(),
                pointer,
                parked: None,
            },
            notes: self.notes.clone(),
            stop: self.safety.stop.clone(),
            gen0: self.gcfg.generation.load(Ordering::SeqCst),
            esc: self.safety.esc.clone(),
            dim_controls,
            confine: std::env::var("SKYCLIMB_GUIDE_CONFINE").is_ok_and(|v| v == "1"),
        };
        thread::Builder::new()
            .name("skyclimb-guide".into())
            .spawn(move || ctx.run())
            .map_err(|e| e.to_string())?;
        Ok(out)
    }

    /// `batch {guide, do}` (and the pipe's `guide ...`): controls of the running guide.
    pub fn guide_do(&mut self, id: Option<&str>, what: &str, approval: Option<String>, from_user: bool) -> Result<String, String> {
        match what {
            "do-step" | "do-rest" => {
                if self.guide_mode() && !from_user {
                    return Err(act::GUIDE_REFUSAL.into());
                }
                let hub = self.guides.clone();
                let (gid, wn, from, raw) = hub.take_steps(id, what == "do-rest")?;
                let n = raw.len();
                let r = self.batch_inner(&format!("w{wn}"), &raw, None, approval, true);
                let (done, ok) = match &r {
                    Ok(text) => count_done(text, n),
                    Err(_) => (0, false),
                };
                hub.done_steps(&gid, from, done.max(usize::from(!ok && done == 0)).min(n), ok && done == n);
                if !ok && done == 0 {
                    // Nothing ran: give the step back to the user.
                    if let Ok(g) = hub.current(Some(&gid))
                        && let Ok(mut g) = g.lock()
                    {
                        g.cmds.retain(|c| !matches!(c, Cmd::Did(..)));
                    }
                }
                r.map(|t| format!("guide {gid} {what}:\n{t}"))
            }
            _ => self.guides.control(id, what, &self.notes),
        }
    }
}

/// Steps a batch result shows as done (verified or dispatched), and whether it ran to the end.
fn count_done(text: &str, n: usize) -> (usize, bool) {
    let ok = text.starts_with("VERIFIED") || text.starts_with("DONE");
    let mut done = 0;
    for l in text.lines().skip(1).take(n) {
        let mut it = l.split_whitespace();
        let _num = it.next();
        match it.next() {
            Some("\u{2713}") | Some("\u{b7}") => done += 1,
            _ => break,
        }
    }
    (done, ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(ct: i32, name: &str, rect: [i32; 4]) -> Node {
        Node {
            depth: 1,
            runtime_id: vec![42, ct, rect[0]],
            control_type: ct,
            name: name.into(),
            automation_id: String::new(),
            enabled: true,
            offscreen: false,
            password: false,
            focused: false,
            rect,
            value: None,
            toggle: None,
            expand: None,
            selected: false,
            has_invoke: ct == 50000,
            has_value: false,
            has_toggle: ct == 50002,
            has_expand: false,
            has_selection_item: false,
            has_text: false,
            has_scroll_item: false,
            has_scroll: false,
            focusable: false,
            read_only: None,
            caps_ok: true,
            props_failed: false,
        }
    }

    fn snap(nodes: Vec<Node>) -> Snap {
        let mut root = node(50032, "Main", [0, 0, 800, 600]);
        root.depth = 0;
        let mut all = vec![root];
        all.extend(nodes);
        make_snap(&HashMap::new(), 0, all, false, Vec::new())
    }

    fn gstep(v: Value) -> GStep {
        plan(&[v], &crate::session::RefTable::default()).unwrap().remove(0)
    }

    #[test]
    fn posts_read_state_and_clicks_have_none() {
        let mut cb = node(50002, "Enable apply", [10, 10, 100, 30]);
        cb.toggle = Some(0);
        let s0 = snap(vec![cb.clone(), node(50000, "Apply", [110, 10, 200, 30])]);
        cb.toggle = Some(1);
        let s1 = snap(vec![cb, node(50000, "Apply", [110, 10, 200, 30])]);
        let check = gstep(json!({"op":"check","name":"Enable apply"}));
        assert_eq!(post(&check, &s0), Some(false));
        assert_eq!(post(&check, &s1), Some(true));
        let click = gstep(json!({"op":"click","name":"Apply","say":"Click Apply"}));
        assert_eq!(post(&click, &s1), None);
        assert!(is_click(&click));
        assert_eq!(callout_text(&click), "Click Apply");
        assert_eq!(human(&check), "Tick Enable apply");
    }

    #[test]
    fn disabled_reasons_name_the_checkbox() {
        let mut cb = node(50002, "Enable apply", [10, 10, 100, 30]);
        cb.toggle = Some(0);
        let mut ap = node(50000, "Apply", [110, 10, 200, 30]);
        ap.enabled = false;
        let s = snap(vec![cb, ap]);
        let i = s.lines.iter().position(|l| s.nodes[l.node].name == "Apply").unwrap();
        assert_eq!(disabled_reason(&s, i), "tick \"Enable apply\" first");
    }

    #[test]
    fn say_is_short_and_plain() {
        assert!(steps::parse(&[json!({"op":"click","name":"File","say":"one two three four five six seven eight nine"})]).is_err());
        assert!(
            steps::parse(&[json!({"op":"click","name":"File","say":"Open the File menu","why":"Export is in it","demo":true})]).is_ok()
        );
        assert!(steps::parse(&[json!({"op":"click","name":"File","say":"type your password here"})]).is_err());
    }

    #[test]
    fn wedges_point_where_the_item_went() {
        assert_eq!(chevron([0, 0, 200, 100], [10, 300, 190, 320]).2, "down");
        assert_eq!(chevron([0, 100, 200, 200], [10, 0, 190, 20]).2, "up");
    }

    #[test]
    fn done_counts_from_batch_text() {
        let t = "VERIFIED 2/2 \u{b7} w1\n1 \u{2713} click \"File\"\n2 \u{2713} click \"Export\"\n";
        assert_eq!(count_done(t, 2), (2, true));
        let t = "STOPPED 1/2 at step 2: x\n1 \u{2713} click \"File\"\n2 \u{2717} click \"Export\"\n";
        assert_eq!(count_done(t, 2), (1, false));
    }

    fn kid(ct: i32, name: &str, x: i32, depth: u16) -> Node {
        let mut n = node(ct, name, [x, 10, x + 50, 30]);
        n.depth = depth;
        n
    }

    /// Main > [button File, button View, combobox City] and, when `menu`, window "File menu" >
    /// [button "Export…", button "Print"]; when `dialog`, window "Export" > [combobox "Format:" = fmt,
    /// button Save, button Cancel].
    fn export_snap(menu: bool, dialog: Option<&str>) -> Snap {
        let mut v = vec![kid(50000, "File", 10, 1), kid(50000, "View", 70, 1), kid(COMBO, "City:", 130, 1)];
        if menu {
            v.extend([
                kid(50032, "File menu", 200, 1),
                kid(50000, "Export\u{2026}", 210, 2),
                kid(50000, "Print", 260, 2),
            ]);
        }
        if let Some(fmt) = dialog {
            let mut f = kid(COMBO, "Format:", 410, 2);
            f.has_value = true;
            f.value = Some(fmt.into());
            v.extend([
                kid(50032, "Export", 400, 1),
                f,
                kid(50000, "Save", 470, 2),
                kid(50000, "Cancel", 530, 2),
            ]);
        }
        snap(v)
    }

    #[test]
    fn a_combo_box_step_reads_its_value() {
        let pick = gstep(json!({"op":"select","name":"Format","value":"PDF"}));
        assert_eq!(post(&pick, &export_snap(false, Some("PNG"))), Some(false));
        assert_eq!(post(&pick, &export_snap(false, Some("PDF"))), Some(true));
        let set = gstep(json!({"op":"set","role":"combobox","name":"Format","value":"pdf"}));
        assert_eq!(post(&set, &export_snap(false, Some("PDF"))), Some(true));
    }

    #[test]
    fn an_item_of_a_closed_list_is_done_when_the_list_shows_it() {
        let pick = gstep(json!({"op":"select","name":"PDF"}));
        let s = export_snap(false, Some("PNG"));
        assert_eq!(locate(pick.tgt.as_ref(), &s), Res::None);
        let (c, shows) = list_of(&pick, &s).expect("the Format list holds it");
        assert_eq!(s.node(c).name, "Format:");
        assert!(!shows);
        assert_eq!(post(&pick, &s), Some(false));
        assert_eq!(post(&pick, &export_snap(false, Some("PDF"))), Some(true));
        // With no dialog open the main window's lone combo box is not taken for it.
        assert_eq!(list_of(&pick, &export_snap(false, None)), None);
        assert_eq!(post(&pick, &export_snap(false, None)), None);
    }

    #[test]
    fn a_guessed_command_is_found_in_the_menu_that_opened() {
        let guess = gstep(json!({"op":"click","name":"Export as PDF"}));
        // Not in the main window before the menu opens, even loosely.
        assert_eq!(locate(guess.tgt.as_ref(), &export_snap(false, None)), Res::None);
        let s = export_snap(true, None);
        let Res::One(i) = locate(guess.tgt.as_ref(), &s) else {
            panic!("not found in the menu")
        };
        assert_eq!(s.node(i).name, "Export\u{2026}");
        assert_eq!(renamed(guess.tgt.as_ref(), &s, i).as_deref(), Some("Export as PDF"));
        let exact = gstep(json!({"op":"click","name":"Export\u{2026}"}));
        let Res::One(j) = locate(exact.tgt.as_ref(), &s) else { panic!() };
        assert_eq!(renamed(exact.tgt.as_ref(), &s, j), None);
    }

    #[test]
    fn a_click_is_done_when_the_menu_or_dialog_it_names_opens() {
        let (none, menu, dialog) = (export_snap(false, None), export_snap(true, None), export_snap(false, Some("PNG")));
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(opened_named(&none, &menu, &names(&["File"])), Some("File menu"));
        assert_eq!(opened_named(&none, &menu, &names(&["View"])), None);
        // Export… (or a guessed "Export as PDF") opens the Export dialog.
        assert_eq!(opened_named(&menu, &dialog, &names(&["Export as PDF"])), Some("Export"));
        // Already open when the step began: not this step's doing.
        assert_eq!(opened_named(&menu, &menu, &names(&["File"])), None);
    }

    #[test]
    fn the_narrow_read_splices_menus_and_dialogs() {
        let menu = export_snap(true, None);
        // The File menu closed and the Export dialog opened: drop one, add the other.
        let dlg = vec![
            kid(50032, "Export", 400, 0),
            kid(COMBO, "Format:", 410, 1),
            kid(50000, "Save", 470, 1),
        ];
        let nodes = spliced(&menu.nodes, &["File menu".to_string()], vec![dlg.clone()]);
        let names: Vec<(&str, u16)> = nodes.iter().map(|n| (n.name.as_str(), n.depth)).collect();
        assert_eq!(
            names,
            vec![
                ("Main", 0),
                ("File", 1),
                ("View", 1),
                ("City:", 1),
                ("Export", 1),
                ("Format:", 2),
                ("Save", 2)
            ]
        );
        let s = make_snap(&HashMap::new(), 0, nodes, false, Vec::new());
        assert_eq!(s.titles(), vec!["Export".to_string()]);
        // A tree already in the read is not added twice.
        let again = spliced(&s.nodes, &[], vec![dlg]);
        assert_eq!(again.len(), s.nodes.len());
        // A re-read control's state goes in where it was.
        let mut f = kid(COMBO, "Format:", 410, 0);
        f.value = Some("PDF".into());
        let r = refreshed(&s.nodes, vec![f]);
        let k = r.iter().position(|n| n.name == "Format:").unwrap();
        assert_eq!((r[k].value.as_deref(), r[k].depth), (Some("PDF"), 2));
    }

    #[test]
    fn the_watchdog_counts_real_changes_only() {
        let a = export_snap(false, None);
        let b = export_snap(false, None);
        assert_eq!(sig(&a), sig(&b));
        assert_ne!(sig(&a), sig(&export_snap(true, None)));
        // The same controls in another order (a narrow read appends dialogs last) are no change.
        let d1 = export_snap(false, Some("PNG"));
        let mut nodes = d1.nodes.clone();
        let dialog: Vec<Node> = nodes.drain(4..).collect();
        nodes.splice(1..1, dialog);
        assert_eq!(sig(&d1), sig(&make_snap(&HashMap::new(), 0, nodes, false, Vec::new())));
        assert_eq!(p50_p95(&[10, 20, 30, 40, 200]), (30, 200));
        assert_eq!(p50_p95(&[]), (0, 0));
    }

    #[test]
    fn dialogs_are_surfaces_and_scrolled_out_items_count() {
        let mut dlg = node(50032, "Export", [300, 300, 600, 450]);
        let mut save = node(50000, "Save", [320, 400, 400, 430]);
        save.depth = 2;
        let mut list = node(50008, "Items", [10, 50, 200, 150]);
        list.has_scroll = true;
        let mut far = node(50007, "Item 28", [10, 600, 200, 620]);
        far.depth = 2;
        far.offscreen = true;
        let mut hidden = node(50000, "Hidden", [0, 0, 0, 0]);
        hidden.offscreen = true;
        dlg.depth = 1;
        let s = snap(vec![dlg, save, list, far, hidden]);
        let line = |name: &str| s.lines.iter().position(|l| s.nodes[l.node].name == name);
        let sv = line("Save").unwrap();
        assert_eq!(s.surface_of(sv), "Export");
        assert_eq!(s.surfaces.len(), 1);
        let it = line("Item 28").expect("an item scrolled out of its list is still a line");
        assert!(!visible(s.node(it)));
        assert!(scroller(&s, it).is_some());
        assert!(line("Hidden").is_none(), "off-screen controls outside lists stay out");
    }
}
