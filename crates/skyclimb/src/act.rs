//! The MCP tools' engine: window listing, snapshots and verified actions.
//!
//! Synchronous on purpose: every UIA call goes to the UIA worker (`link.rs`) with a bounded timeout,
//! and `serve.rs` runs these methods on a blocking task with its own outer deadline.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::approve::{self, Gated};
use crate::gating::GateCfg;
use crate::keys::Keys;
use crate::marks::Marks;
use crate::prompt::Prompts;
use crate::safety::{OvSlot, Safety};

use crate::diff::{self, RefLine};
use crate::link::{self, Link};
use crate::log::{RunLog, V};
use crate::outline::{self, Key, Line, quote};
use crate::pointer::{self, ActPointer, Hooked, Plan, Pointer};
use crate::session::{Lookup, Session, Win, WinId, parse_ref, ref_lines};
use crate::sys::uia::{Acquired, Dispatch, Fresh, Limits, Node, Pattern, RunError, normalize_newlines};
use crate::sys::win32::{self, Hwnd};

/// A single UIA request (worker process or thread) may take this long before we give up on it.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(5);
/// Full re-read offsets after a dispatch with nothing to read back (a click), in ms. Stop at two equal
/// consecutive reads or the last offset.
const SETTLE_MS: &[u64] = &[15, 40, 80, 150, 300, 600, 1000];
/// Event-driven settle after a dispatch with nothing to read back: the window is read once its
/// process has sent no accessibility event for `SETTLE_QUIET` (and at least `SETTLE_MIN` after the
/// dispatch), and read again only when events came during that read. `SETTLE_CAP` bounds it for
/// apps that never go quiet (an animation).
const SETTLE_MIN: Duration = Duration::from_millis(15);
const SETTLE_QUIET: Duration = Duration::from_millis(30);
const SETTLE_CAP: Duration = Duration::from_millis(250);
const SETTLE_MAX_READS: u64 = 3;

/// Waits until no event has come for `SETTLE_QUIET` since `since` (events counted from `seen`),
/// at least until `min`, at most until `cap`. Returns the event count it ended on.
fn quiet_after(mut seen: u64, since: Instant, min: Instant, cap: Instant) -> u64 {
    let mut last = since;
    loop {
        let now = Instant::now();
        let c = crate::sys::winevent::count();
        if c != seen {
            seen = c;
            last = now;
        }
        if (now >= min && now.duration_since(last) >= SETTLE_QUIET) || now >= cap {
            return seen;
        }
        thread::sleep(Duration::from_millis(3));
    }
}
/// Targeted re-reads of the acted-on element while its postcondition does not hold yet, in ms after dispatch.
pub const VERIFY_MS: &[u64] = &[0, 15, 30, 60, 100, 160, 250, 400, 600, 800, 1000];
/// More changed lines than this and the act result is a full outline.
pub const MAX_DIFF_LINES: usize = 40;

pub const LIMITS: Limits = Limits {
    node_budget: 5000,
    deadline: Duration::from_millis(3000),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Click,
    SetValue,
    Toggle,
    Select,
    Expand,
    Collapse,
    Focus,
    Type,
    Press,
    Drag,
}

impl Op {
    pub fn parse(s: &str) -> Result<Op, String> {
        Ok(match s {
            "click" => Op::Click,
            "set_value" => Op::SetValue,
            "toggle" => Op::Toggle,
            "select" => Op::Select,
            "expand" => Op::Expand,
            "collapse" => Op::Collapse,
            "focus" => Op::Focus,
            "type" => Op::Type,
            "press" => Op::Press,
            "drag" => Op::Drag,
            _ => return Err(format!("unknown op {s:?}")),
        })
    }
}

const CHECKBOX: i32 = 50002;
const COMBOBOX: i32 = 50003;
const LISTITEM: i32 = 50007;
const MENUITEM: i32 = 50011;
const RADIO: i32 = 50013;
const TAB: i32 = 50019;
const TREEITEM: i32 = 50024;
const DATAITEM: i32 = 50029;
const SPLITBUTTON: i32 = 50031;

/// Picks the one pattern call for `op` from the element's current state. No fallbacks after dispatch.
pub fn choose(op: Op, value: Option<&str>, n: &Node) -> Result<Pattern, String> {
    let need = |ok: bool, what: &str| {
        if ok {
            Ok(())
        } else {
            Err(format!("no {what} pattern on this element"))
        }
    };
    Ok(match op {
        Op::Click => {
            let ct = n.control_type;
            if ct == CHECKBOX && n.has_toggle {
                Pattern::Toggle
            } else if matches!(ct, RADIO | LISTITEM | TAB | TREEITEM | DATAITEM) && n.has_selection_item {
                Pattern::Select
            } else if matches!(ct, COMBOBOX | MENUITEM | SPLITBUTTON) && n.has_expand && !n.has_invoke {
                if n.expand == Some(1) { Pattern::Collapse } else { Pattern::Expand }
            } else if n.has_invoke {
                Pattern::Invoke
            } else if n.has_toggle {
                Pattern::Toggle
            } else if n.has_selection_item {
                Pattern::Select
            } else if n.has_expand {
                if n.expand == Some(1) { Pattern::Collapse } else { Pattern::Expand }
            } else {
                return Err("no Invoke, Toggle, SelectionItem or ExpandCollapse pattern on this element".into());
            }
        }
        Op::SetValue => {
            need(n.has_value, "Value")?;
            Pattern::SetValue(value.ok_or("set_value needs value")?.to_string())
        }
        Op::Toggle => {
            need(n.has_toggle, "Toggle")?;
            Pattern::Toggle
        }
        // "select PDF" on a combo box names the item: a combo box with a Value pattern takes it as its value.
        Op::Select if n.control_type == COMBOBOX && !n.has_selection_item && n.has_value && value.is_some() => {
            Pattern::SetValue(value.unwrap_or_default().to_string())
        }
        Op::Select => {
            need(n.has_selection_item, "SelectionItem")?;
            Pattern::Select
        }
        Op::Expand => {
            need(n.has_expand, "ExpandCollapse")?;
            Pattern::Expand
        }
        Op::Collapse => {
            need(n.has_expand, "ExpandCollapse")?;
            Pattern::Collapse
        }
        Op::Focus => Pattern::Focus,
        Op::Type | Op::Press | Op::Drag => return Err("keyboard and drag ops run as a batch step".into()),
    })
}

/// `NotSent` reason for an element with no usable pattern that can still be clicked by mouse.
pub const TAG_MOUSE: &str = "\u{1}mouse";

/// A click with no pattern falls back to the mouse only for an enabled, on-screen element, and at
/// the stricter levels not a password field (bypass clicks into one to type a password the user
/// asked for; its value is still never read).
pub fn mouse_ok(n: &Node) -> bool {
    mouse_ok_in(n, crate::keys::bypass_on())
}

pub fn mouse_ok_in(n: &Node, bypass: bool) -> bool {
    n.enabled && !n.offscreen && (bypass || !n.password) && n.rect[2] > n.rect[0] && n.rect[3] > n.rect[1]
}

/// Some(true/false) when the pattern has a readable postcondition, None when it has none
/// (Invoke) or it cannot be read (password field).
pub fn postcondition(p: &Pattern, pre: &Node, now: &Node) -> Option<bool> {
    match p {
        Pattern::Invoke | Pattern::ScrollIntoView | Pattern::Scroll(_) => None,
        Pattern::SetValue(_) if now.password || pre.password => None,
        Pattern::SetValue(v) => Some(now.value.as_deref().map(normalize_newlines) == Some(normalize_newlines(v))),
        Pattern::Toggle => Some(now.toggle.is_some() && now.toggle != pre.toggle),
        Pattern::Select => Some(now.selected),
        Pattern::Expand => Some(now.expand == Some(1)),
        Pattern::Collapse => Some(now.expand == Some(0)),
        Pattern::Focus => Some(now.focused),
    }
}

/// The node with this identity, only if exactly one matches.
pub fn find<'a>(nodes: &'a [Node], key: &Key) -> Option<&'a Node> {
    let mut it = nodes.iter().filter(|n| n.control_type == key.1 && n.runtime_id == key.0);
    let first = it.next()?;
    it.next().is_none().then_some(first)
}

/// What settle compares between consecutive reads.
fn signature(a: &Acquired, lines: &[Line]) -> (bool, Vec<(Key, usize, String)>) {
    (a.partial, lines.iter().map(|l| (l.key.clone(), l.depth, l.body.clone())).collect())
}

pub struct Engine {
    pub(crate) session: Session,
    /// UI Automation, shared with the marks tracker.
    pub(crate) worker: link::Shared,
    pub(crate) log: Option<RunLog>,
    pub(crate) pointer: Pointer,
    pub(crate) safety: Safety,
    pub(crate) keys: Keys,
    pub(crate) gcfg: GateCfg,
    /// Guide mode: show, don't do. Switched by the user only (flag, control pipe).
    pub(crate) guide: Arc<AtomicBool>,
    pub(crate) marks: Marks,
    /// Lines for the next tool result (marks gone, steps done by the user, control messages).
    pub(crate) notes: Arc<Mutex<Vec<String>>>,
    /// Saved placements of each desk change, newest last.
    pub(crate) undo: Vec<Vec<skyclimb_winops::Saved>>,
    /// Batch steps show their resolved target with a step badge as they run.
    pub(crate) preview: bool,
    /// Where the user's pointer was over the last few seconds (sampled while `serve` runs).
    pub(crate) cursor: Arc<crate::cursor::Ring>,
    /// The running guide or preview, if any.
    pub(crate) guides: crate::guide::Hub,
    /// The running operation is an instant voice command the user just spoke (control pipe
    /// `key`, `scroll`, `launch`): its scroll and desk change skip the quiet wait (R4-17).
    pub(crate) voice_direct: bool,
    /// The WinEvent hook on the process acted on last (its pid), for the event-driven settle.
    pub(crate) settle_watch: Option<(u32, crate::sys::winevent::Watch)>,
    /// R5-10: how the last batch ended, typed (`begin` clears it).
    pub(crate) last_outcome: Option<crate::steps::Outcome>,
    /// The last `draw` that put marks up (window and marks), for "show that again".
    pub(crate) last_draw: Option<(String, Vec<serde_json::Value>)>,
    /// The overlay slot the pointer fills, shared with the reply captions.
    pub(crate) ov_slot: OvSlot,
    /// Number hints, the grid and dictation the user runs by voice (control pipe, `voiceops`).
    pub(crate) voice: crate::voiceops::Voice,
    /// A grid click: the exact point the next click step goes down at (`voiceops`). Taken by the
    /// batch that runs it; never set by a tool call.
    pub(crate) grid_point: Option<(i32, i32)>,
}

/// How `serve` is configured. Approval mode and guide mode come from flags and the control pipe only.
#[derive(Clone)]
pub struct Config {
    pub pointer: pointer::Settings,
    pub safety: crate::safety::Settings,
    pub approvals: approve::Mode,
    pub guide: bool,
    pub preview: bool,
    /// Where UIA runs: a worker process (default) or a thread of the server (`--in-process`).
    pub link: link::Mode,
}

pub const GUIDE_REFUSAL: &str = "guide mode: show, don't do (draw the steps for the user instead)";

/// Patterns that read as a click get the pointer's click ring; set_value and focus do not.
pub fn click_like(p: &Pattern) -> bool {
    matches!(
        p,
        Pattern::Invoke | Pattern::Toggle | Pattern::Select | Pattern::Expand | Pattern::Collapse
    )
}

/// ` +ptr 140ms` when the pointer moved for this act: its animation time, for information only.
pub fn ptr_note(ap: &ActPointer) -> String {
    match (ap.used && ap.calls > 0, ap.anim_ms) {
        (false, _) => String::new(),
        (true, Some(a)) => format!(" +ptr {}ms", a.round() as u64),
        (true, None) => " +ptr moving".into(),
    }
}

pub fn respawn(worker: &mut Link) -> String {
    worker.respawn()
}

/// Why a UIA call got no answer, for result text.
pub fn why_unanswered(e: &RunError, what: &str) -> String {
    match e {
        RunError::Timeout => format!("{what} timed out after {} s", JOB_TIMEOUT.as_secs()),
        RunError::WorkerGone => "UIA worker gone".into(),
        RunError::Stopped => format!("{what} stopped by the user while UI Automation was busy"),
    }
}

/// Visible top-level windows that belong with `main`: those it owns (directly or through another
/// owned window), plus, when `new_since` is given, windows of the same process that did not exist
/// then (popups, menus, a dialog without an owner). Never windows of another process.
pub fn surfaces(main: Hwnd, pid: u32, new_since: Option<&HashSet<Hwnd>>) -> Vec<Hwnd> {
    let mut out = Vec::new();
    for w in win32::top_level_windows() {
        if w == main || win32::window_pid(w) != pid {
            continue;
        }
        let info = win32::info(w);
        if !info.visible || info.cloaked {
            continue;
        }
        let mut o = win32::owner(w);
        let mut owned = false;
        for _ in 0..8 {
            if o == 0 {
                break;
            }
            if o == main {
                owned = true;
                break;
            }
            o = win32::owner(o);
        }
        if owned || new_since.is_some_and(|b| !b.contains(&w)) {
            out.push(w);
        }
    }
    out
}

/// One full read of `h` and `extra` with the job timeout. On timeout the stuck UIA worker is killed
/// (the thread link abandons its thread).
pub fn read(worker: &mut Link, h: Hwnd, extra: Vec<Hwnd>) -> Result<Acquired, String> {
    match worker.read_window(h, extra, LIMITS, JOB_TIMEOUT) {
        Ok(r) => r,
        Err(e) => Err(format!("{}{}", why_unanswered(&e, "read"), respawn(worker))),
    }
}

/// A full read that waits for a lazy accessibility tree (Chromium, Word): when the read looks too
/// thin for the window's class, poke the tree on and read again with a short backoff, up to
/// `ready::LIMIT`. Returns the read and, when it is still thin, why.
pub fn read_ready(worker: &mut Link, h: Hwnd, pid: u32) -> Result<(Acquired, Option<&'static str>), String> {
    let class = win32::class_name(h);
    let mut acq = read(worker, h, surfaces(h, pid, None))?;
    if crate::ready::family(&class) == crate::ready::Family::Other {
        return Ok((acq, None));
    }
    let mut why = crate::ready::thin(&class, &acq.nodes);
    if why.is_none() {
        return Ok((acq, None));
    }
    let _ = worker.poke(h, JOB_TIMEOUT);
    for &ms in crate::ready::BACKOFF_MS {
        thread::sleep(Duration::from_millis(ms));
        if !win32::is_window(h) {
            break;
        }
        acq = read(worker, h, surfaces(h, pid, None))?;
        why = crate::ready::thin(&class, &acq.nodes);
        if why.is_none() {
            break;
        }
    }
    Ok((acq, why))
}

/// A window the action opened (a dialog, a new top-level window of the app): read at once so the
/// result carries its controls, and the agent can act on them without asking for a snapshot.
/// Empty when it cannot be read.
pub(crate) fn new_window_outline(worker: &mut Link, session: &mut Session, n: u32) -> String {
    let Ok(win) = session.win(&format!("w{n}")) else {
        return String::new();
    };
    let (h, pid) = (win.id.hwnd, win.id.pid);
    let Ok(acq) = read(worker, h, surfaces(h, pid, None)) else {
        return String::new();
    };
    let lines = outline::lines(&acq.nodes);
    let (refs, _) = win.refs.assign(&lines, !acq.partial);
    crate::screen::feed_read(win.n, win.id.hwnd, &lines, &refs, &acq.nodes, !acq.partial);
    win.rev += 1;
    win.last = Some(ref_lines(&lines, &refs));
    win.revalidate = false;
    let (text, left) = outline::render_refs_capped(&lines, &refs, outline::RESULT_CAP / 2);
    let mut out = format!("w{n} r{}{}\n{text}", win.rev, if acq.partial { " partial" } else { "" });
    if left > 0 {
        let _ = writeln!(out, "\u{2026} {left} more lines; snapshot w{n} only if you need them");
    }
    out
}

/// Targeted re-read of one element remembered by an earlier read.
pub fn refresh(worker: &mut Link, h: Hwnd, key: &Key) -> Fresh {
    match worker.refresh(h, key, JOB_TIMEOUT) {
        Ok(f) => f,
        Err(e) => {
            let note = respawn(worker);
            Fresh::Error(format!("{e:?}{note}"))
        }
    }
}

/// What one dispatch did. `pre` is the full read it resolved against, when it needed one.
pub struct Sent {
    pub pre: Option<Acquired>,
    pub node: Option<Node>,
    pub dispatch: Dispatch,
    pub hook: Option<Option<Hooked>>,
}

/// Resolves `key` and makes one pattern call, in one UIA job. First the element remembered from the
/// last read, re-read on its own (one or two calls); only if that is not possible, a full read of the
/// window and its surfaces. `decide` picks the pattern from the element's fresh state.
///
/// In a worker process this is two or three requests (resolve, then dispatch), each with its own
/// deadline; `decide` and the pointer hook run in the server between them. A dispatch request that
/// gets no answer is never sent again.
pub fn dispatch_key(
    worker: &mut Link,
    h: Hwnd,
    extra: Vec<Hwnd>,
    key: Key,
    plan: Option<Plan>,
    expect: u64,
    decide: impl Fn(&Node, bool) -> Result<Pattern, String> + Send + 'static,
) -> Result<Result<Sent, String>, RunError> {
    if matches!(worker, Link::Proc(_)) {
        return dispatch_split(worker, h, extra, key, plan, expect, decide);
    }
    let Link::Thread(w) = worker else {
        return Err(RunError::WorkerGone);
    };
    w.run(JOB_TIMEOUT, move |u| {
        // Every mutating call of this job goes out only while the stop word is still `expect`.
        crate::sys::uia::bind_stop(Some(expect));
        let r = act_here(u, h, &extra, key, plan, decide);
        crate::sys::uia::bind_stop(None);
        r
    })
}

fn act_here(
    u: &crate::sys::uia::Uia,
    h: Hwnd,
    extra: &[Hwnd],
    key: Key,
    plan: Option<Plan>,
    decide: impl Fn(&Node, bool) -> Result<Pattern, String>,
) -> Result<Sent, String> {
    {
        let mut plan = plan;
        // With a pointer to animate, the element is checked again after it arrives.
        let recheck = plan.is_some();
        let hook = |plan: &mut Option<Plan>, n: &Node| plan.take().map(|p| p.before_dispatch(n.rect, n.offscreen));
        if let Some(la) = u.act_live(h, &key, &decide, |n: &Node| hook(&mut plan, n), recheck) {
            return Ok(Sent {
                pre: None,
                node: la.node,
                dispatch: la.dispatch,
                hook: la.hook,
            });
        }
        u.act(h, extra, &key.0, key.1, LIMITS, &decide, |n: &Node| hook(&mut plan, n), recheck)
            .map(|ar| Sent {
                pre: Some(ar.pre),
                node: ar.node,
                dispatch: ar.dispatch,
                hook: ar.hook,
            })
    }
}

/// `dispatch_key` over the worker protocol.
fn dispatch_split(
    worker: &mut Link,
    h: Hwnd,
    extra: Vec<Hwnd>,
    key: Key,
    mut plan: Option<Plan>,
    expect: u64,
    decide: impl Fn(&Node, bool) -> Result<Pattern, String>,
) -> Result<Result<Sent, String>, RunError> {
    let mut go = |worker: &mut Link, n: &Node| -> Result<(Dispatch, Option<Option<Hooked>>), RunError> {
        // With a pointer to move, the element is decided again after it arrives: that one is final.
        let moved = plan.is_some();
        match decide(n, !moved) {
            Err(why) => Ok((Dispatch::NotSent(why), None)),
            Ok(mut p) => {
                let hook = plan.take().map(|pl| pl.before_dispatch(n.rect, n.offscreen));
                // The pointer took time to arrive: the element again, same one in the same state, decided again.
                if moved {
                    match worker.resolve_live(h, &key, JOB_TIMEOUT)? {
                        Some(now) => {
                            if let Some(why) = crate::sys::uia::changed(n, &now) {
                                return Ok((Dispatch::NotSent(why), Some(hook)));
                            }
                            match decide(&now, true) {
                                Ok(q) => p = q,
                                Err(why) => return Ok((Dispatch::NotSent(why), Some(hook))),
                            }
                        }
                        None => return Ok((Dispatch::Stale, Some(hook))),
                    }
                }
                Ok((worker.dispatch(h, &key, p, expect, JOB_TIMEOUT)?, Some(hook)))
            }
        }
    };
    // The element remembered from the last read, re-read on its own.
    if let Some(n) = worker.resolve_live(h, &key, JOB_TIMEOUT)? {
        let (dispatch, hook) = go(worker, &n)?;
        return Ok(Ok(Sent {
            pre: None,
            node: Some(n),
            dispatch,
            hook,
        }));
    }
    // A full read of the window and its surfaces; it remembers every uniquely keyed element.
    let pre = match worker.read_window(h, extra, LIMITS, JOB_TIMEOUT)? {
        Ok(a) => a,
        Err(e) => return Ok(Err(e)),
    };
    let hits: Vec<usize> = if key.0.is_empty() {
        Vec::new()
    } else {
        pre.nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.control_type == key.1 && n.runtime_id == key.0)
            .map(|(i, _)| i)
            .collect()
    };
    let (node, dispatch, hook) = match hits.as_slice() {
        [] if pre.partial => (None, Dispatch::NotSent("element not found and the read was partial".into()), None),
        [] => (None, Dispatch::Stale, None),
        [i] => {
            let n = pre.nodes[*i].clone();
            let (d, hook) = go(worker, &n)?;
            (Some(n), d, hook)
        }
        many => (None, Dispatch::Ambiguous(many.len()), None),
    };
    Ok(Ok(Sent {
        pre: Some(pre),
        node,
        dispatch,
        hook,
    }))
}

fn header(w: &Win, title: &str, partial: bool) -> String {
    format!("w{} r{} {}{}\n", w.n, w.rev, quote(title), if partial { " partial" } else { "" })
}

fn ms(d: Duration) -> u128 {
    d.as_millis()
}

impl Engine {
    pub fn new(log: Option<RunLog>, cfg: Config) -> Result<Engine, String> {
        let slot = OvSlot::default();
        let safety = Safety::start(cfg.safety.clone(), slot.clone());
        let store = approve::Shared::default();
        let prompts = Prompts::start(store.clone(), safety.device_keys.clone(), safety.monitor.is_some());
        let gcfg = GateCfg {
            mode: cfg.approvals,
            store,
            stop: safety.stop.clone(),
            prompts: Some(prompts),
            epochs: approve::Epochs::default(),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(safety.stop.generation())),
        };
        let notes = Arc::new(Mutex::new(Vec::new()));
        let worker: link::Shared = Arc::new(Mutex::new(Link::start(cfg.link, Some(safety.stop.clone()))?));
        let guides = crate::guide::Hub::default();
        let mut marks = Marks::new(notes.clone(), worker.clone());
        marks.spoke = guides.spoke.clone();
        Ok(Engine {
            session: Session::default(),
            worker: worker.clone(),
            log,
            pointer: Pointer::new(cfg.pointer, slot.clone()),
            keys: Keys::new(safety.stop.clone(), gcfg.generation.clone(), safety.monitor.as_ref()),
            safety,
            gcfg,
            guide: Arc::new(AtomicBool::new(cfg.guide)),
            marks,
            notes,
            undo: Vec::new(),
            preview: cfg.preview,
            cursor: Arc::new(crate::cursor::Ring::default()),
            guides,
            voice_direct: false,
            settle_watch: None,
            last_outcome: None,
            last_draw: None,
            ov_slot: slot.clone(),
            voice: crate::voiceops::Voice::default(),
            grid_point: None,
        })
    }

    pub fn guide_mode(&self) -> bool {
        self.guide.load(Ordering::SeqCst)
    }

    /// Starts a unit of work (a tool call, a control message, a guide action) under stop generation
    /// `generation`: every step of it checks that no stop has come since, so a resume never revives it.
    pub fn begin(&mut self, generation: u64) {
        self.gcfg.generation.store(generation, Ordering::SeqCst);
        self.voice_direct = false;
        self.last_outcome = None;
        self.grid_point = None;
        // R4-4: every window change winops makes for this operation (placements, focus, close,
        // restore, launch, in its launch thread too) checks first that no stop or cancel came.
        let stop = self.safety.stop.clone();
        skyclimb_winops::install_guard(Some(std::sync::Arc::new(move || stop.current(generation))));
    }

    pub(crate) fn record(&mut self, fields: &[(&str, V)]) {
        if let Some(l) = self.log.as_mut() {
            l.record(fields);
            l.flush();
        }
    }

    pub fn windows(&mut self, filter: Option<&str>) -> String {
        let t = Instant::now();
        let f = filter.map(|s| s.to_lowercase()).filter(|s| !s.is_empty());
        // Test runs (the voice end-to-end check) see only their own test window's process.
        let only: Option<u32> = std::env::var("SKYCLIMB_TEST_ONLY_PID").ok().and_then(|v| v.trim().parse().ok());
        let mut out = String::new();
        let mut count = 0u64;
        for h in win32::top_level_windows() {
            let w = win32::info(h);
            if !w.is_app_window() || w.title_len == 0 || only.is_some_and(|p| p != w.pid) {
                continue;
            }
            let title = win32::title(h);
            let process = win32::app_process(&w);
            if let Some(f) = &f
                && !title.to_lowercase().contains(f)
                && !process.to_lowercase().contains(f)
            {
                continue;
            }
            let n = self.session.register(WinId::of(h));
            let _ = writeln!(out, "w{n} {} {process}", quote(&title));
            count += 1;
        }
        if out.is_empty() {
            out.push_str("no windows\n");
        }
        let _ = crate::screen::feed_windows(&mut self.session);
        self.record(&[
            ("op", V::S("windows")),
            ("lines", V::U(count)),
            ("us", V::U(t.elapsed().as_micros() as u64)),
        ]);
        out
    }

    pub fn snapshot(&mut self, window: &str) -> Result<String, String> {
        let t = Instant::now();
        let shared = self.worker.clone();
        let mut link = link::lock(&shared)?;
        let win = self.session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        let (mut acq, thin) = read_ready(&mut link, win.id.hwnd, win.id.pid)?;
        // A tree that is still building is not a complete read: it must not retire refs.
        acq.partial |= thin.is_some();
        let lines = outline::lines(&acq.nodes);
        let (refs, _) = win.refs.assign(&lines, !acq.partial);
        crate::screen::feed_read(win.n, win.id.hwnd, &lines, &refs, &acq.nodes, !acq.partial);
        win.rev += 1;
        win.last = Some(ref_lines(&lines, &refs));
        win.revalidate = false;
        let mut out = header(win, &win32::title(win.id.hwnd), acq.partial);
        out.push_str(&outline::render_refs(&lines, &refs));
        if let Some(why) = thin {
            let _ = writeln!(
                out,
                "note: the accessibility tree is not ready ({why} after {} ms); snapshot again shortly",
                crate::ready::LIMIT.as_millis()
            );
        }
        let (n_lines, partial) = (lines.len() as u64, acq.partial);
        let (wpid, restarts) = (link.worker_pid(), link.restarts());
        drop(link);
        self.record(&[
            ("op", V::S("snapshot")),
            ("nodes", V::U(acq.nodes.len() as u64)),
            ("lines", V::U(n_lines)),
            ("partial", V::B(partial)),
            ("acquire_us", V::U(acq.total_us)),
            ("thin", V::B(thin.is_some())),
            ("worker_pid", wpid.map_or(V::Null, |p| V::U(p as u64))),
            ("worker_restarts", V::U(restarts)),
            ("us", V::U(t.elapsed().as_micros() as u64)),
        ]);
        Ok(out)
    }

    pub fn act(
        &mut self,
        window: &str,
        eref: Option<&str>,
        op: &str,
        value: Option<String>,
        approval: Option<String>,
    ) -> Result<String, String> {
        let t0 = Instant::now();
        let op = Op::parse(op)?;
        if self.guide_mode() {
            return Err(GUIDE_REFUSAL.into());
        }
        let presented = match approval.as_deref() {
            Some(a) => Some(approve::parse_id(a).ok_or_else(|| format!("bad approval id {a:?}: expected aN"))?),
            None => None,
        };
        // A double or right click is mouse input on the click's owner: the batch executor's mouse path.
        let mouse_click = op == Op::Click && value.as_deref().is_some_and(|v| !v.trim().is_empty());
        if mouse_click {
            crate::keys::ClickHow::parse(value.as_deref())?;
        } else if op == Op::Click && value.is_some() {
            return Err("click takes no value other than \"double\" or \"right\"".into());
        }
        // Keyboard, drag and mouse steps share the batch executor; the result is a one-step batch.
        if matches!(op, Op::Type | Op::Press | Op::Drag) || mouse_click {
            let mut step = json!({"op": match op { Op::Type => "type", Op::Press => "press", Op::Click => "click", _ => "drag" }});
            if let Some(r) = eref.filter(|r| !r.trim().is_empty()) {
                step["ref"] = json!(r);
            }
            match (op, value) {
                (Op::Drag, Some(v)) => step["to"] = json!(v),
                (Op::Drag, None) => return Err("drag needs value: the destination ref".into()),
                (_, v) => {
                    if let Some(v) = v {
                        step["value"] = json!(v);
                    }
                }
            }
            return self.batch(window, &[step], None, approval);
        }
        let eref = eref.ok_or_else(|| format!("{op:?} needs ref").to_lowercase())?;
        let r = parse_ref(eref)?;
        let op_name: &'static str = match op {
            Op::Click => "click",
            Op::SetValue => "set",
            Op::Toggle => "toggle",
            Op::Select => "select",
            Op::Expand => "expand",
            Op::Collapse => "collapse",
            _ => "focus",
        };
        let shared = self.worker.clone();
        let mut guard = link::lock(&shared)?;
        let worker = &mut *guard;
        let Engine {
            session,
            pointer,
            safety,
            gcfg,
            settle_watch,
            ..
        } = self;
        let win = session.win(window)?;
        let wn = win.n;
        if !win.id.alive() {
            return Err(format!("w{wn} is gone"));
        }
        // Events from the window's process tell when it has settled after the action (one hook,
        // kept while the same process is acted on).
        if settle_watch.as_ref().is_none_or(|(p, _)| *p != win.id.pid) {
            *settle_watch = crate::sys::winevent::watch(win.id.pid).map(|w| (win.id.pid, w));
        }
        let events_before = settle_watch.is_some().then(crate::sys::winevent::count);
        if win.revalidate {
            return Err(format!(
                "refs in w{wn} need re-validation after a timed-out act: snapshot w{wn} first"
            ));
        }
        let key = match win.refs.lookup(r) {
            Lookup::Live(k) => k.clone(),
            Lookup::Retired => return Err(format!("stale e{r}")),
            Lookup::Unknown => return Err(format!("unknown e{r} in w{wn}: snapshot first")),
        };
        if key.0.is_empty() {
            return Err(format!("e{r} has no RuntimeId, so it cannot be re-found safely"));
        }
        let h = win.id.hwnd;
        let pid = win.id.pid;
        let windows_before: HashSet<Hwnd> = win32::top_level_windows().into_iter().collect();
        let rev0 = win.rev;
        // The user is busy: wait for a quiet moment, or give the window back to them.
        let quiet_note = match safety.wait_quiet(t0 + Duration::from_secs(3)) {
            Ok(d) if d > Duration::from_millis(5) => Some(format!("waited {} ms for the user to stop", d.as_millis())),
            Ok(_) => None,
            Err(why) if why.starts_with("by user") => {
                return Ok(format!("w{wn} r{rev0} STOPPED {why}\nnothing was sent\n"));
            }
            Err(why) => {
                win.last = None;
                return Ok(format!(
                    "w{wn} r{rev0} not run: {why}\nnothing was sent; the next act or batch shows the whole window\n"
                ));
            }
        };
        let mut gate = gcfg.gate(win, op_name, value.as_deref(), presented);
        let dialog = crate::gating::wants_dialog(op_name, crate::gating::cached_name(win, &key).as_deref());
        crate::gating::fresh_dialogs(&mut gate, worker, h, pid, &key);
        crate::gating::fresh_context(&mut gate, worker, h, &key, dialog);
        if presented.is_some() {
            crate::gating::bind_live_selection(&mut gate, worker, h);
        }

        // The pointer starts toward the last known rect now, in parallel with the fresh read below.
        let (plan, mut ap) = match win.refs.meta(r) {
            Some(m) => pointer.begin(Some(m.rect), &m.label),
            None => pointer.begin(None, ""),
        };
        // Engine time excludes anything the pointer held the act up for (first start, deliberate wait).
        let eng = |ap: &ActPointer| ms(t0.elapsed().saturating_sub(ap.block));

        let v = value.clone();
        let g = gate.clone();
        // The pattern first, then the gate on what that pattern does (a select that becomes
        // Value.SetValue is a set). `last`: the check right before the dispatch, which uses an
        // approval up; an earlier one (before the pointer moves) only looks.
        let expect = skyclimb_input::stop::running_word(gate.generation);
        let job = dispatch_key(worker, h, surfaces(h, pid, None), key.clone(), plan, expect, move |n, last| {
            let p = choose(op, v.as_deref(), n).map_err(|e| if op == Op::Click && mouse_ok(n) { TAG_MOUSE.to_string() } else { e })?;
            g.check_pattern(n, &p, last)?;
            Ok(p)
        });
        let sent = match job {
            Ok(Ok(mut sent)) => {
                let pulse = matches!(&sent.dispatch, Dispatch::Sent { pattern, result, .. }
                    if click_like(pattern) && !matches!(result, Err((_, true))));
                pointer.after(&mut ap, sent.hook.take().flatten(), pulse);
                pointer.outcome(&ap, matches!(&sent.dispatch, Dispatch::Sent { result: Ok(_), .. }));
                sent
            }
            Ok(Err(e)) => {
                pointer.after(&mut ap, None, false);
                pointer.outcome(&ap, false);
                return Err(e);
            }
            Err(e) => {
                pointer.after(&mut ap, None, false);
                let note = respawn(worker);
                win.revalidate = true;
                let why = why_unanswered(&e, "act");
                return Ok(format!(
                    "w{wn} r{rev0} unknown {}ms\n{why}; the call may still take effect{note}. Refs in w{wn} need re-validation: snapshot before the next act.\n",
                    eng(&ap)
                ));
            }
        };
        // A full read made to resolve the ref also refreshes the ref table.
        let fast = sent.pre.is_none();
        if let Some(pre) = &sent.pre {
            let pre_lines = outline::lines(&pre.nodes);
            win.refs.assign(&pre_lines, !pre.partial);
        }

        if let Dispatch::NotSent(why) = &sent.dispatch {
            if why == TAG_MOUSE {
                let step = json!({"op":"click","ref":format!("e{r}")});
                drop(guard);
                return self.batch(window, &[step], None, approval);
            }
            if let Some(g) = approve::gated(why) {
                let head = format!("w{wn} r{rev0}");
                return Ok(match g {
                    Gated::Stop => {
                        format!("{head} STOPPED {}\nnothing was sent\n", safety.stop_reason())
                    }
                    Gated::Refuse(m) => format!("{head} failed {}ms\nrefused: {m}; nothing was sent\n", eng(&ap)),
                    Gated::NotApproved(m) => format!("{head} failed {}ms\n{m}; nothing was sent\n", eng(&ap)),
                    Gated::Ask(_) | Gated::Void(_) => {
                        let el = sent.node.as_ref().map(|n| (n.control_type, n.name.as_str(), key.clone(), n.rect));
                        crate::gating::bind_live_selection(&mut gate, worker, h);
                        let line = gcfg.ask(pointer, win, &gate, el, value.as_deref());
                        let void = if matches!(g, Gated::Void(_)) {
                            format!(
                                "not approved: {} is void (the step differs from what was approved)\n",
                                approval.as_deref().unwrap_or("")
                            )
                        } else {
                            String::new()
                        };
                        format!("{void}{line}\n")
                    }
                });
            }
        }
        let (pattern, sent_err, dispatch_us) = match sent.dispatch {
            Dispatch::Stale => return Err(format!("stale e{r}")),
            Dispatch::Ambiguous(k) => return Err(format!("e{r} is ambiguous now ({k} elements match); snapshot again")),
            Dispatch::NotSent(why) => {
                return Ok(format!(
                    "w{wn} r{rev0} failed {}ms\n{why}; nothing was sent; {}\n",
                    eng(&ap),
                    crate::keys::NEXT_ROUTE
                ));
            }
            Dispatch::Sent {
                pattern,
                result: Err((msg, true)),
                ..
            } => {
                return Ok(format!(
                    "w{wn} r{rev0} failed {}ms\n{} refused: {msg}; nothing happened in the app; {}\n",
                    eng(&ap),
                    pattern.route(),
                    crate::keys::NEXT_ROUTE
                ));
            }
            Dispatch::Sent {
                pattern,
                result,
                dispatch_us,
            } => (pattern, result.err().map(|(m, _)| m), dispatch_us),
        };
        let pre_node = sent.node.unwrap_or_default();
        let t_dispatch = Instant::now();

        let mut notes: Vec<String> = Vec::new();
        let mut last: Option<(Acquired, Vec<Line>)> = None;
        let mut reads = 0u64;
        let mut refreshes = 0u64;
        // A readable postcondition is checked on the element alone; then one full read gives the diff.
        // Nothing to read back (a click): bounded full re-reads until two in a row are equal.
        let readable = sent_err.is_none() && postcondition(&pattern, &pre_node, &pre_node).is_some();
        let mut verified_early = None;
        if readable {
            for &off in VERIFY_MS {
                if let Some(wait) = Duration::from_millis(off).checked_sub(t_dispatch.elapsed()) {
                    thread::sleep(wait);
                }
                refreshes += 1;
                match refresh(worker, h, &key) {
                    Fresh::Node(n) => {
                        if postcondition(&pattern, &pre_node, &n) == Some(true) {
                            verified_early = Some(true);
                            break;
                        }
                    }
                    Fresh::Error(e) => {
                        notes.push(format!("re-read failed: {e}"));
                        break;
                    }
                    // Gone or not remembered: the full read below decides.
                    Fresh::Gone | Fresh::NotCached => break,
                }
            }
            if win32::is_window(h) {
                match read(worker, h, surfaces(h, pid, None)) {
                    Ok(acq) => {
                        reads += 1;
                        let lines = outline::lines(&acq.nodes);
                        last = Some((acq, lines));
                    }
                    Err(e) => notes.push(format!("read after dispatch failed: {e}")),
                }
            }
        } else if let Some(mut seen) = events_before {
            // Read once the process is quiet; again only if it changed during the read.
            let cap = t_dispatch + SETTLE_CAP;
            let mut since = t_dispatch;
            while reads < SETTLE_MAX_READS {
                seen = quiet_after(seen, since, t_dispatch + SETTLE_MIN, cap);
                if !win32::is_window(h) {
                    break;
                }
                match read(worker, h, surfaces(h, pid, None)) {
                    Ok(acq) => {
                        reads += 1;
                        let lines = outline::lines(&acq.nodes);
                        last = Some((acq, lines));
                    }
                    Err(e) => {
                        notes.push(format!("settle read failed: {e}"));
                        break;
                    }
                }
                if crate::sys::winevent::count() == seen || Instant::now() >= cap {
                    break;
                }
                since = Instant::now();
            }
        } else {
            let mut prev_sig = None;
            for &off in SETTLE_MS {
                let due = Duration::from_millis(off);
                if let Some(wait) = due.checked_sub(t_dispatch.elapsed()) {
                    thread::sleep(wait);
                }
                if !win32::is_window(h) {
                    break;
                }
                let acq = match read(worker, h, surfaces(h, pid, None)) {
                    Ok(a) => a,
                    Err(e) => {
                        notes.push(format!("settle read failed: {e}"));
                        break;
                    }
                };
                reads += 1;
                let lines = outline::lines(&acq.nodes);
                let sig = signature(&acq, &lines);
                let stable = prev_sig.as_ref() == Some(&sig);
                prev_sig = Some(sig);
                last = Some((acq, lines));
                if stable {
                    break;
                }
            }
        }
        let settle = t_dispatch.elapsed();
        pointer.finish(&mut ap);

        if !win.id.alive() {
            let status = if sent_err.is_some() { "unknown" } else { "dispatched" };
            return Ok(format!(
                "w{wn} r{rev0} {status} {}ms{} closed\nthe window closed after {}\n",
                eng(&ap),
                ptr_note(&ap),
                pattern.route()
            ));
        }
        let Some((acq, lines)) = last else {
            notes.push("no read after dispatch".into());
            return Ok(format!("w{wn} r{rev0} unknown {}ms\n{}\n", eng(&ap), notes.join("\n")));
        };

        let now = find(&acq.nodes, &key);
        let post = verified_early.or_else(|| now.and_then(|n| postcondition(&pattern, &pre_node, n)));
        let status = match (&sent_err, post) {
            (Some(e), _) => {
                notes.push(format!("{} returned an error: {e}", pattern.route()));
                "unknown"
            }
            (None, Some(true)) => "verified",
            (None, Some(false)) => "failed",
            (None, None) => {
                if now.is_none() && postcondition(&pattern, &pre_node, &pre_node).is_some() {
                    notes.push(format!("e{r} is gone after the action; postcondition not checked"));
                }
                "dispatched"
            }
        };

        let (refs, _) = win.refs.assign(&lines, !acq.partial);
        crate::screen::feed_read(win.n, win.id.hwnd, &lines, &refs, &acq.nodes, !acq.partial);
        let cur = ref_lines(&lines, &refs);
        let prev: Option<Vec<RefLine>> = win.last.take();
        win.rev += 1;
        let rev1 = win.rev;
        let d = prev.as_ref().map(|p| diff::diff(p, &cur, !acq.partial));
        win.last = Some(cur);

        let full = d.as_ref().is_none_or(|d| d.len() > MAX_DIFF_LINES);
        let mut out = format!(
            "w{wn} r{rev0}\u{2192}r{rev1} {status} {}ms{}{}{}\n",
            eng(&ap),
            ptr_note(&ap),
            if acq.partial { " partial" } else { "" },
            if full { " full" } else { "" }
        );
        let changed = d.as_ref().map_or(lines.len(), |d| d.len());
        match (&d, full) {
            (Some(d), false) => {
                let mut marks: Vec<(usize, char)> = d.added.iter().map(|&i| (i, '+')).collect();
                marks.extend(d.changed.iter().map(|&i| (i, '~')));
                marks.sort_unstable();
                for (i, m) in marks {
                    let _ = writeln!(out, "{m} e{} {}", refs[i], lines[i].shown);
                }
                if !d.removed.is_empty() {
                    let refs: Vec<String> = d.removed.iter().map(|r| format!("e{r}")).collect();
                    let _ = writeln!(out, "- {}", refs.join(" "));
                }
            }
            _ => {
                let (text, left) = outline::render_refs_capped(&lines, &refs, outline::RESULT_CAP);
                out.push_str(&text);
                if left > 0 {
                    let _ = writeln!(
                        out,
                        "\u{2026} {left} more lines (text and layout); snapshot w{wn} only if you need them"
                    );
                }
            }
        }
        // New top-level windows of the same process (a dialog opened by the action). Owned ones are in the read.
        let owned = surfaces(h, pid, None);
        let mut opened_one = false;
        for nh in win32::top_level_windows() {
            if windows_before.contains(&nh) || win32::window_pid(nh) != pid || owned.contains(&nh) {
                continue;
            }
            let info = win32::info(nh);
            if !info.visible || info.cloaked || info.tool || info.title_len == 0 {
                continue;
            }
            let title = win32::title(nh);
            let process = win32::app_process(&info);
            let n = session.register(WinId::of(nh));
            let _ = writeln!(out, "+ w{n} {} {process} (new window)", quote(&title));
            if !opened_one {
                opened_one = true;
                out.push_str(&new_window_outline(worker, session, n));
            }
        }
        if let Some(q) = quiet_note {
            notes.push(q);
        }
        for n in &notes {
            let _ = writeln!(out, "note: {n}");
        }
        self.record(&[
            ("op", V::S("act")),
            ("pattern", V::S(pattern.route())),
            ("status", V::S(status)),
            ("changed", V::U(changed as u64)),
            ("full", V::B(full)),
            ("dispatch_us", V::U(dispatch_us)),
            ("settle_reads", V::U(reads)),
            ("refreshes", V::U(refreshes)),
            ("fast_resolve", V::B(fast)),
            ("settle_us", V::U(settle.as_micros() as u64)),
            // Engine time (pointer holds excluded) and the whole call, so engine latency stays comparable.
            ("us", V::U(t0.elapsed().saturating_sub(ap.block).as_micros() as u64)),
            ("wall_us", V::U(t0.elapsed().as_micros() as u64)),
            ("ptr", V::S(self.pointer.mode().name())),
            ("ptr_calls", V::U(ap.calls)),
            ("ptr_block_us", V::U(ap.block.as_micros() as u64)),
            ("ptr_anim_us", ap.anim_ms.map_or(V::Null, |a| V::U((a * 1000.0) as u64))),
            ("ptr_superseded", V::B(ap.superseded)),
            ("ptr_corrected", V::B(ap.corrected)),
            ("ptr_wait_timeout", V::B(ap.wait_timed_out)),
            ("ptr_hit", ap.hit.map_or(V::Null, V::B)),
            ("ptr_off_px", ap.off_px.map_or(V::Null, V::U)),
            ("ptr_errors", V::U(ap.errors)),
            ("ptr_errors_total", V::U(self.pointer.errors)),
        ]);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(ct: i32) -> Node {
        Node {
            control_type: ct,
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn click_picks_proper_pattern() {
        let mut cb = node(CHECKBOX);
        cb.has_toggle = true;
        cb.has_invoke = true;
        assert_eq!(choose(Op::Click, None, &cb), Ok(Pattern::Toggle));
        let mut b = node(50000);
        b.has_invoke = true;
        assert_eq!(choose(Op::Click, None, &b), Ok(Pattern::Invoke));
        let mut li = node(LISTITEM);
        li.has_selection_item = true;
        assert_eq!(choose(Op::Click, None, &li), Ok(Pattern::Select));
        let mut combo = node(COMBOBOX);
        combo.has_expand = true;
        combo.expand = Some(0);
        assert_eq!(choose(Op::Click, None, &combo), Ok(Pattern::Expand));
        assert!(choose(Op::Click, None, &node(50020)).is_err());
        assert!(choose(Op::SetValue, Some("x"), &b).is_err());
    }

    #[test]
    fn postconditions() {
        let mut pre = node(CHECKBOX);
        pre.toggle = Some(0);
        let mut now = pre.clone();
        assert_eq!(postcondition(&Pattern::Toggle, &pre, &now), Some(false));
        now.toggle = Some(1);
        assert_eq!(postcondition(&Pattern::Toggle, &pre, &now), Some(true));
        assert_eq!(postcondition(&Pattern::Invoke, &pre, &now), None);
        let mut e = node(50004);
        e.value = Some("a\r\nb".into());
        assert_eq!(postcondition(&Pattern::SetValue("a\nb".into()), &pre, &e), Some(true));
        e.password = true;
        assert_eq!(postcondition(&Pattern::SetValue("a\nb".into()), &pre, &e), None);
    }
}
