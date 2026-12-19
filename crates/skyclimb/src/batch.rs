//! `find` and `batch` on the engine.
//!
//! A batch does not re-read the whole window after every step. Between steps it does the least that
//! answers the next question: a targeted re-read of the acted-on element for its postcondition, a read
//! of only the named dialog or container for the next selector, a Win32 window list for dialog
//! conditions. Each wait polls with a short backoff. One full read at the end gives the diff against
//! what the agent saw before the batch.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::act::{
    self, Engine, GUIDE_REFUSAL, JOB_TIMEOUT, LIMITS, MAX_DIFF_LINES, Op, TAG_MOUSE, choose, dispatch_key, mouse_ok, postcondition,
    respawn, surfaces, why_unanswered,
};
use crate::approve::{self, Gate, Gated};
use crate::diff::{self, RefLine};
use crate::gating::GateCfg;
use crate::keys::{self, Keys};
use crate::link::Link;
use crate::log::V;
use crate::outline::{self, Key, quote, role};
use crate::pointer::Pointer;
use crate::safety::Safety;
use crate::session::{Lookup, Win, WinId, ref_lines};
use crate::steps::{
    self, Action, Cond, Ev, Found, Item, Kind, Mark, Selector, Step, StepLine, Subject, View, cond_label, describe, eval, item_lines,
    named_dialogs, names_dialog, resolve, short,
};
use crate::sys::uia::{Dispatch, Fresh, Node, Part, Pattern, RunError, normalize_newlines};
use crate::sys::win32::{self, Hwnd};
use skyclimb_overlay::{AnnotOptions, HighlightStyle};

/// Sleep before each successive poll, in ms. Starts short: most UI answers within a frame or two.
const BACKOFF_MS: &[u64] = &[15, 15, 20, 30, 45, 70, 100, 150, 200];
/// `decide` result for a check/select/expand/collapse that is already in the wanted state.
const ALREADY: &str = "already in that state";
const FIND_LIMIT: usize = 20;
/// Overlay group of the step badges drawn with `--preview on`.
const PREVIEW_GROUP: &str = "preview";
/// Error strings from polling that mean a stop came, not a failure.
const STOP_PREFIX: &str = "\u{1}stopped:";

/// A polling error as a stop: a user stop stays a user stop.
fn err_stop(e: String, mark: Mark, text: &str) -> Stop {
    match e.strip_prefix(STOP_PREFIX) {
        Some(why) => Stop::new(Mark::NotRun, why),
        None if text.is_empty() => Stop::new(mark, e),
        None => Stop::new(mark, format!("{text}: {e}")),
    }
}
const FIND_MAX: usize = 100;
const COMBOBOX_CT: i32 = 50003;
const WINDOW_CT: i32 = 50032;
/// A step's name that matches nothing exactly is tried as a guess after this long (the real control
/// may still be on its way in a dialog that is opening).
const LOOSE_AFTER: Duration = Duration::from_millis(400);

/// A resolved target: an element (key, ref, rect, label), or the closed list (ref) that holds the
/// named item.
enum Hit {
    El(Key, u64, [i32; 4], String),
    List(u64, String),
}

/// The items inside the last window nested in a read (the newest dialog), when there is one.
fn newest_dialog(v: &View) -> Option<Vec<bool>> {
    let d = v.items.iter().rposition(|it| it.ct == WINDOW_CT && it.parent.is_some())?;
    let mut inside = vec![false; v.items.len()];
    for i in 0..v.items.len() {
        if let Some(p) = v.items[i].parent {
            inside[i] = p == d || inside[p];
        }
    }
    Some(inside)
}

/// The one pattern call for a batch action, chosen from the element's fresh state.
pub fn decide(action: Action, value: Option<&str>, n: &Node) -> Result<Pattern, String> {
    if action == Action::Click {
        // A double or right click has no pattern: it is the mouse path, with its owner rules.
        if keys::ClickHow::parse(value)? != keys::ClickHow::Single {
            return Err(if mouse_ok(n) {
                TAG_MOUSE.to_string()
            } else {
                "the element cannot be clicked by mouse (disabled, off screen, no size or a password field)".to_string()
            });
        }
        return choose(Op::Click, None, n).map_err(|e| if mouse_ok(n) { TAG_MOUSE.to_string() } else { e });
    }
    let want = |ok: bool, what: &str| {
        if ok {
            Ok(())
        } else {
            Err(format!("no {what} pattern on this element"))
        }
    };
    Ok(match action {
        Action::Click => choose(Op::Click, None, n)?,
        Action::Set => choose(Op::SetValue, value, n)?,
        Action::Check | Action::Uncheck => {
            want(n.has_toggle, "Toggle")?;
            let goal = if action == Action::Check { 1 } else { 0 };
            if n.toggle == Some(goal) {
                return Err(ALREADY.into());
            }
            Pattern::Toggle
        }
        // "select PDF" on a combo box with a Value pattern: the item's name becomes its value.
        Action::Select if n.control_type == COMBOBOX_CT && !n.has_selection_item && n.has_value && value.is_some() => {
            if n.value.as_deref() == value {
                return Err(ALREADY.into());
            }
            Pattern::SetValue(value.unwrap_or_default().to_string())
        }
        Action::Select => {
            want(n.has_selection_item, "SelectionItem")?;
            if n.selected {
                return Err(ALREADY.into());
            }
            Pattern::Select
        }
        Action::Expand | Action::Collapse => {
            want(n.has_expand, "ExpandCollapse")?;
            let goal = if action == Action::Expand { 1 } else { 0 };
            if n.expand == Some(goal) {
                return Err(ALREADY.into());
            }
            if goal == 1 { Pattern::Expand } else { Pattern::Collapse }
        }
        Action::Focus => Pattern::Focus,
        Action::Scroll(None) => {
            want(n.has_scroll_item, "ScrollItem")?;
            Pattern::ScrollIntoView
        }
        Action::Scroll(Some(d)) => {
            want(n.has_scroll, "Scroll")?;
            Pattern::Scroll(d)
        }
        // Typing into an empty field that takes a value is a full replacement: one Value.SetValue,
        // read back. Anything else, and any text with a control character, is typed at the caret
        // after a UIA focus.
        Action::Type => {
            // Bypass types a password the user asked for (it is never read back); the stricter
            // levels do not.
            if n.password && !keys::bypass_on() {
                return Err("refused: password field: never typed into at this approval level".into());
            }
            let text = value.unwrap_or_default();
            segments(text)?;
            // R5-1: text with control characters is always typed, so each one goes as its key and
            // meets the press rules; a SetValue would put them into the field as characters.
            // A field that already has keyboard focus is typed at its caret: a SetValue puts the
            // caret back at the start, so the next dictated phrase would land before this one.
            if n.has_value && !n.focused && n.value.as_deref() == Some("") && !text.chars().any(char::is_control) {
                Pattern::SetValue(value.unwrap_or_default().to_string())
            } else {
                Pattern::Focus
            }
        }
        // Whether keys can be sent at all (a locked session) is found out after the gate, so a
        // step is refused or asked about the same way whatever the session's state.
        Action::Press => Pattern::Focus,
        Action::Drag => return Err("drag has no pattern".into()),
    })
}

/// A piece of typed text: characters, or a control character sent as its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seg {
    Text(String),
    Key(&'static str),
}

/// Splits typed text into runs of characters and the control characters in it, each sent as a key
/// press and classified like one: a newline is Enter, a tab is Tab, backspace and escape are those
/// keys. Any other control character is refused.
pub fn segments(text: &str) -> Result<Vec<Seg>, String> {
    let mut out = Vec::new();
    let mut run = String::new();
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        let key = match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                "enter"
            }
            '\n' => "enter",
            '\t' => "tab",
            '\u{8}' => "backspace",
            '\u{1b}' => "escape",
            c if c.is_control() => return Err(format!("the text holds control character U+{:04X}; it is not typed", c as u32)),
            c => {
                run.push(c);
                continue;
            }
        };
        if !run.is_empty() {
            out.push(Seg::Text(std::mem::take(&mut run)));
        }
        out.push(Seg::Key(key));
    }
    if !run.is_empty() {
        out.push(Seg::Text(run));
    }
    Ok(out)
}

/// Keys need an unlocked session; found out before UIA moves focus, not after.
fn keys_possible() -> Result<(), String> {
    if win32::session_locked() {
        return Err("the session is locked: synthetic input is impossible".into());
    }
    Ok(())
}

/// What to read to answer a condition or resolve a selector.
enum Probe {
    /// Only the Win32 window list (dialog conditions).
    Windows,
    Refs(Vec<u64>),
    Part(Part),
    Full,
}

/// One full read, with refs assigned.
#[derive(Clone)]
struct FullRead {
    view: View,
    lines: Vec<outline::Line>,
    refs: Vec<u64>,
    partial: bool,
}

#[derive(Default, Clone, Copy)]
struct Counts {
    full: u64,
    part: u64,
    refresh: u64,
}

/// Why a batch stopped, and what to print under the step lines.
struct Stop {
    why: String,
    mark: Mark,
    /// Candidates or the dialog outline.
    detail: String,
    shown: Vec<u64>,
}

impl Stop {
    fn new(mark: Mark, why: impl Into<String>) -> Stop {
        Stop {
            why: why.into(),
            mark,
            detail: String::new(),
            shown: Vec::new(),
        }
    }
}

struct Run<'a> {
    worker: &'a mut Link,
    win: &'a mut Win,
    pointer: &'a mut Pointer,
    safety: &'a Safety,
    keys: &'a mut Keys,
    gcfg: &'a GateCfg,
    /// The approval id this call presented.
    presented: Option<u32>,
    /// The stop generation the call started under: a stop since then (even one already resumed)
    /// ends it.
    gen0: u64,
    /// Badge each step's target as it runs (`--preview on`).
    preview: bool,
    /// The user was active when a step was due: the window is stale afterwards.
    took_over: bool,
    h: Hwnd,
    pid: u32,
    /// Top-level windows before the batch started.
    before: HashSet<Hwnd>,
    /// Surfaces open when the batch started, and dialogs a step has named: never "unexpected".
    known: HashSet<Hwnd>,
    /// Look at new unowned windows of the process too. Off for ApplicationFrameHost, which hosts other apps.
    unowned: bool,
    n: Counts,
    /// The newest full read, while nothing has been dispatched since: the final diff can use it.
    fresh: Option<FullRead>,
    /// The call is an instant voice command the user just spoke (no quiet wait for its scroll).
    voice_direct: bool,
    /// A grid click (`voiceops`): its click steps are mouse clicks at this point, on the owner of
    /// the element under it, with the mouse-fallback rules.
    grid_point: Option<(i32, i32)>,
    /// The name a step asked for when its control was found by a loose match (a guessed name).
    matched: Option<String>,
}

impl Run<'_> {
    /// Sleeps until `next`, in short slices, returning early on a stop.
    fn nap(&self, next: Instant) -> Result<(), Stop> {
        loop {
            if !self.safety.stop.current(self.gen0) {
                return Err(Stop::new(Mark::NotRun, self.safety.stop_reason()));
            }
            let now = Instant::now();
            if now >= next {
                return Ok(());
            }
            thread::sleep((next - now).min(Duration::from_millis(20)));
        }
    }

    fn surfaces(&self) -> Vec<Hwnd> {
        surfaces(self.h, self.pid, self.unowned.then_some(&self.before))
    }

    fn titled_surfaces(&self) -> Vec<(Hwnd, String)> {
        self.surfaces().into_iter().map(|w| (w, win32::title(w))).collect()
    }

    fn view_of(&mut self, acq: &crate::sys::uia::Acquired, complete: bool) -> (View, Vec<outline::Line>, Vec<u64>) {
        let lines = outline::lines(&acq.nodes);
        let (refs, _) = self.win.refs.assign(&lines, complete && !acq.partial);
        crate::screen::feed_read(self.win.n, self.h, &lines, &refs, &acq.nodes, complete && !acq.partial);
        let mut v = View::build(&lines, &acq.nodes, &refs, complete && !acq.partial);
        v.partial = acq.partial;
        (v, lines, refs)
    }

    fn full(&mut self) -> Result<FullRead, String> {
        let extra = self.surfaces();
        let acq = act::read(self.worker, self.h, extra)?;
        self.n.full += 1;
        let (view, lines, refs) = self.view_of(&acq, true);
        let f = FullRead {
            view,
            lines,
            refs,
            partial: acq.partial,
        };
        self.fresh = Some(f.clone());
        Ok(f)
    }

    /// A read of one dialog or container. None when it cannot be done (the caller reads everything).
    fn part(&mut self, p: Part) -> Result<Option<View>, String> {
        let h = self.h;
        let got = match self.worker.read_part(h, p, LIMITS, JOB_TIMEOUT) {
            Ok(r) => r?,
            Err(e) => return Err(format!("read failed: {e:?}{}", respawn(self.worker))),
        };
        let Some(acq) = got else { return Ok(None) };
        self.n.part += 1;
        Ok(Some(self.view_of(&acq, false).0))
    }

    /// Fresh state of these refs alone. None when one of them cannot be re-read on its own.
    fn refs_view(&mut self, rs: &[u64]) -> Option<View> {
        let mut v = View {
            complete: true,
            ..Default::default()
        };
        for &r in rs {
            let Lookup::Live(k) = self.win.refs.lookup(r) else {
                continue; // retired or unknown: absent
            };
            let k = k.clone();
            self.n.refresh += 1;
            match act::refresh(self.worker, self.h, &k) {
                Fresh::Node(n) => {
                    let line = outline::line_of(&n);
                    v.items.push(Item::of(&line, &n, r, None));
                }
                Fresh::Gone => {}
                Fresh::NotCached | Fresh::Error(_) => return None,
            }
        }
        Some(v)
    }

    /// The narrowest read that can answer for `sel`.
    fn probe_sel(&self, sel: &Selector) -> Probe {
        let Some(w) = sel.within.as_deref() else { return Probe::Full };
        if let Ok(r) = crate::session::parse_ref(w) {
            return match self.win.refs.lookup(r) {
                Lookup::Live(k) if !k.0.is_empty() => Probe::Part(Part::Key(k.clone())),
                _ => Probe::Full,
            };
        }
        let want = steps::norm(w);
        let hits: Vec<Hwnd> = self
            .titled_surfaces()
            .into_iter()
            .filter(|(_, t)| steps::norm(t) == want)
            .map(|(h, _)| h)
            .collect();
        match hits.as_slice() {
            [one] => Probe::Part(Part::Hwnd(*one)),
            _ => Probe::Full,
        }
    }

    fn probe_cond(&self, c: &Cond) -> Probe {
        if c.dialog.is_some() {
            return Probe::Windows;
        }
        match &c.subject {
            Some(Subject::Ref(r)) => Probe::Refs(vec![*r]),
            // Absence needs the whole window.
            Some(Subject::Sel(s)) if c.exists != Some(false) => self.probe_sel(s),
            _ => Probe::Full,
        }
    }

    fn read_for(&mut self, p: Probe) -> Result<View, String> {
        match p {
            Probe::Windows => Ok(View {
                complete: true,
                ..Default::default()
            }),
            Probe::Refs(rs) => match self.refs_view(&rs) {
                Some(v) => Ok(v),
                None => Ok(self.full()?.view),
            },
            Probe::Part(part) => match self.part(part)? {
                Some(v) => Ok(v),
                None => Ok(self.full()?.view),
            },
            Probe::Full => Ok(self.full()?.view),
        }
    }

    fn dialog_titles(&self) -> Vec<String> {
        self.titled_surfaces().into_iter().map(|(_, t)| t).collect()
    }

    /// Evaluates `c` once, from the narrowest read that answers it.
    fn check(&mut self, c: &Cond) -> Result<(Ev, View), String> {
        let p = self.probe_cond(c);
        let v = self.read_for(p)?;
        let dialogs = self.dialog_titles();
        Ok((eval(c, &v, &dialogs), v))
    }

    /// Polls `c` until it holds or `until` passes. Ok(Ev::True) or the last answer seen.
    fn wait(&mut self, c: &Cond, until: Instant) -> Result<(Ev, View), String> {
        let mut k = 0;
        loop {
            let (ev, v) = self.check(c)?;
            if matches!(ev, Ev::True | Ev::Ambiguous(_)) || Instant::now() >= until {
                return Ok((ev, v));
            }
            let pause = Duration::from_millis(BACKOFF_MS[k.min(BACKOFF_MS.len() - 1)]);
            k += 1;
            if let Err(s) = self.nap((Instant::now() + pause).min(until)) {
                return Err(format!("{STOP_PREFIX}{}", s.why));
            }
        }
    }

    /// Resolves a step's target to (key, ref, rect, label), strictly: the exact name only (a drag).
    fn target(&mut self, s: &Subject, until: Instant) -> Result<(Key, u64, [i32; 4], String), Stop> {
        match self.target_hit(s, until, None)? {
            Hit::El(k, r, rect, l) => Ok((k, r, rect, l)),
            Hit::List(..) => Err(Stop::new(Mark::Failed, "not_found: an item of a closed list")),
        }
    }

    /// Resolves a step's target. Selectors poll until exactly one element matches or `until` passes;
    /// several matches stop at once. For an action (`loose`), a name that matches nothing exactly may
    /// be a guess: after LOOSE_AFTER, or at the end of the wait, the one close match is taken (and named
    /// in `self.matched`), or, for a click or select, the one combo box in the newest dialog is taken as
    /// the closed list the item is in. Nothing found: the stop lists what is there to act on, with refs.
    fn target_hit(&mut self, s: &Subject, until: Instant, loose: Option<Action>) -> Result<Hit, Stop> {
        let t0 = Instant::now();
        let sel = match s {
            Subject::Ref(r) => {
                return match self.win.refs.lookup(*r) {
                    Lookup::Live(k) => {
                        let k = k.clone();
                        let (rect, label) = self.win.refs.meta(*r).map(|m| (m.rect, m.label.clone())).unwrap_or_default();
                        Ok(Hit::El(k, *r, rect, label))
                    }
                    Lookup::Retired => Err(Stop::new(Mark::Failed, format!("stale e{r}"))),
                    Lookup::Unknown => Err(Stop::new(Mark::Failed, format!("unknown e{r}: snapshot or find first"))),
                };
            }
            Subject::Sel(sel) => sel,
            Subject::Window => return Err(Stop::new(Mark::Failed, "this op needs a ref or target")),
            // Bound to a ref when the call starts; never reaches a step.
            Subject::Cursor => return Err(Stop::new(Mark::Failed, "the pointer target was not resolved")),
        };
        let mut k = 0;
        let mut partial;
        loop {
            let p = self.probe_sel(sel);
            let v = self.read_for(p).map_err(|e| Stop::new(Mark::Failed, e))?;
            match resolve(&v, sel) {
                Found::One(i) if !v.partial => {
                    let it = &v.items[i];
                    return Ok(Hit::El(it.key.clone(), it.r, it.rect, it.label.clone()));
                }
                Found::Many(m) => {
                    let mut st = Stop::new(Mark::Failed, format!("ambiguous target ({} matches)", m.len()));
                    st.detail = item_lines(&v, &m[..m.len().min(8)]);
                    st.shown = m.iter().map(|&i| v.items[i].r).collect();
                    return Err(st);
                }
                Found::One(_) | Found::None => partial = v.partial,
            }
            let last = Instant::now() >= until;
            if let Some(action) = loose
                && !v.partial
                && (last || t0.elapsed() >= LOOSE_AFTER)
            {
                // The newest dialog of the read, when the read holds one: where a guessed item is.
                let newest = newest_dialog(&v);
                if let Some(i) = steps::loose(&v, sel, &|_| true) {
                    let it = &v.items[i];
                    self.matched = sel.name.clone();
                    return Ok(Hit::El(it.key.clone(), it.r, it.rect, it.label.clone()));
                }
                if matches!(action, Action::Click | Action::Select)
                    && let Some(c) = steps::closed_list(&v, sel, &|i| newest.as_ref().is_some_and(|m| m[i]) || sel.within.is_some())
                {
                    return Ok(Hit::List(v.items[c].r, sel.name.clone().unwrap_or_default()));
                }
            }
            if last {
                let mut st = Stop::new(
                    Mark::Failed,
                    if partial {
                        "not_found: the read was partial, so a single match cannot be proven".into()
                    } else {
                        format!("not_found: {}", steps::selector_label(sel))
                    },
                );
                // What is there instead, closest first, so the next call can use refs.
                if !partial {
                    let newest = newest_dialog(&v);
                    let allow = |i: usize| newest.as_ref().is_none_or(|m| m[i]);
                    let _ = writeln!(
                        st.detail,
                        "on screen: {}",
                        steps::on_screen(&v, sel.name.as_deref(), &allow, 10, u64::MAX)
                    );
                }
                return Err(st);
            }
            let pause = Duration::from_millis(BACKOFF_MS[k.min(BACKOFF_MS.len() - 1)]);
            k += 1;
            self.nap((Instant::now() + pause).min(until))?;
        }
    }

    /// A modal dialog that is new since the batch started and that none of `rest` names. A dialog
    /// named once stays expected (it may still be closing when the next check runs).
    fn unexpected(&mut self, rest: &[Step]) -> Option<(Hwnd, String)> {
        if win32::is_enabled(self.h) {
            return None; // nothing modal on the window
        }
        let names: Vec<String> = rest.iter().flat_map(named_dialogs).collect();
        for (w, t) in self.titled_surfaces() {
            if self.known.contains(&w) {
                continue;
            }
            if names_dialog(&names, &t) {
                self.known.insert(w);
            } else {
                return Some((w, t));
            }
        }
        None
    }

    fn unexpected_stop(&mut self, w: Hwnd, title: &str) -> Stop {
        let mut st = Stop::new(Mark::NotRun, format!("unexpected_dialog {}", quote(title)));
        let h = self.h;
        if let Ok(Ok(Some(acq))) = self.worker.read_part(h, Part::Hwnd(w), LIMITS, JOB_TIMEOUT) {
            self.n.part += 1;
            let lines = outline::lines(&acq.nodes);
            let (refs, _) = self.win.refs.assign(&lines, false);
            st.detail = outline::render_refs(&lines, &refs);
            st.shown = refs;
        }
        st
    }

    /// Waits for the user to be quiet before a step that changes state. A stop or a takeover stops the batch.
    fn quiet(&mut self, until: Instant) -> Result<(), Stop> {
        match self.safety.wait_quiet(until) {
            Ok(_) => Ok(()),
            Err(why) if why.starts_with("by user") => Err(Stop::new(Mark::NotRun, why)),
            Err(why) => {
                self.took_over = true;
                Err(Stop::new(Mark::NotRun, why))
            }
        }
    }

    /// The stop for a gate refusal; opens an approval request when the step needs one.
    fn gate_stop(&mut self, g: Gated, gate: &Gate, el: Option<(i32, &str, Key, [i32; 4])>, value: Option<&str>, text: &str) -> Stop {
        match g {
            Gated::Stop => Stop::new(Mark::NotRun, self.safety.stop_reason()),
            Gated::Refuse(m) => Stop::new(Mark::Failed, format!("{text}: refused: {m}; nothing was sent")),
            Gated::NotApproved(m) => Stop::new(Mark::NotRun, format!("{text}: {m}")),
            Gated::Ask(_) | Gated::Void(_) => {
                // R3-6: the question is bound to the selection read live now.
                let mut gate = gate.clone();
                crate::gating::bind_live_selection(&mut gate, self.worker, self.h);
                let line = self.gcfg.ask(self.pointer, self.win, &gate, el, value);
                let mut st = Stop::new(Mark::NotRun, line);
                if matches!(g, Gated::Void(_)) {
                    st.detail = format!(
                        "not approved: a{} is void (the step differs from what was approved)\n",
                        self.presented.unwrap_or(0)
                    );
                }
                st
            }
        }
    }

    /// Shows the step's target with a numbered badge (`--preview on`).
    fn preview(&mut self, idx: usize, rect: [i32; 4]) {
        if !self.preview {
            return;
        }
        if let (Some(ov), Some(r)) = (self.pointer.annotations(), crate::marks::rect(rect)) {
            let o = AnnotOptions::group(PREVIEW_GROUP).ttl(4000);
            let _ = ov.highlight(r, HighlightStyle::Outline, o.clone());
            let _ = ov.badge(idx as u32 + 1, r, o);
        }
    }

    /// The step text after the action: `type e5 "hello"`, `click "OK"`.
    fn step_text(action: Action, r: u64, label: &str, value: Option<&str>) -> String {
        let mut text = format!(
            "{} {}",
            action.name(),
            if label.is_empty() { format!("e{r}") } else { short(label) }
        );
        if let Some(v) = value {
            text.push_str(&match action {
                Action::Set => format!(" = {}", short(v)),
                // Typed text can be long or private: its length only.
                Action::Type => format!(" ({} chars)", v.chars().count()),
                _ => format!(" {}", short(v)),
            });
        }
        text
    }

    /// Runs one action step. Ok(text for the step line, mark) or a stop.
    #[allow(clippy::too_many_arguments)]
    fn action(
        &mut self,
        idx: usize,
        rest: &[Step],
        action: Action,
        subject: &Subject,
        value: Option<&str>,
        expect: Option<&Cond>,
        to: Option<&Subject>,
        until: Instant,
    ) -> Result<(Mark, String), Stop> {
        if action == Action::Drag {
            return self.drag(idx, rest, subject, to, expect, until);
        }
        let picked;
        let subject = if *subject == Subject::Window && matches!(action, Action::Scroll(Some(_))) {
            // A scroll without a ref: the largest scrollable element of the window.
            let v = self.read_for(Probe::Full).map_err(|e| Stop::new(Mark::Failed, e))?;
            let area = |r: &[i32; 4]| i64::from((r[2] - r[0]).max(0)) * i64::from((r[3] - r[1]).max(0));
            match v
                .items
                .iter()
                .filter(|i| i.scroll && i.enabled && !i.password)
                .max_by_key(|i| area(&i.rect))
            {
                Some(i) => {
                    picked = Subject::Ref(i.r);
                    &picked
                }
                None => return Err(Stop::new(Mark::Failed, "nothing in the window can scroll")),
            }
        } else {
            subject
        };
        if *subject == Subject::Window {
            return self.press_window(value.unwrap_or_default(), expect, until);
        }
        self.matched = None;
        let (key, r, rect, label) = match self.target_hit(subject, until, Some(action))? {
            Hit::El(k, r, rect, l) => (k, r, rect, l),
            // "select PDF" with no PDF control: the closed list it is in, as a select on that list.
            Hit::List(list, item) => {
                let (mark, text) = self.action(idx, rest, Action::Select, &Subject::Ref(list), Some(&item), expect, None, until)?;
                return Ok((mark, format!("{text} (the list that holds {})", short(&item))));
            }
        };
        let guessed = self.matched.take();
        // Checked again right before acting: resolving may have taken long enough for a dialog to open.
        if let Some((w, title)) = self.unexpected(rest) {
            return Err(self.unexpected_stop(w, &title));
        }
        if key.0.is_empty() {
            return Err(Stop::new(
                Mark::Failed,
                format!("e{r} has no RuntimeId, so it cannot be re-found safely"),
            ));
        }
        let mut text = Self::step_text(action, r, &label, value);
        if let Some(g) = guessed {
            // The agent learns the real name: `click "Export…" (for "Export as PDF")`.
            let _ = write!(text, " (for {})", short(&g));
        }
        self.preview(idx, rect);
        // R4-17: scrolling waits for a quiet moment too, except a scroll the user just asked for
        // by voice (their own act).
        if !(matches!(action, Action::Scroll(_)) && self.voice_direct) {
            self.quiet(until)?;
        }
        let op: &'static str = match action {
            Action::Scroll(_) => "scroll",
            a => a.name(),
        };
        let mut gate = self.gcfg.gate(self.win, op, value, self.presented);
        // R5-1: keys are decided after the UIA focus and the foreground, on the element and its form
        // as they are then (`keyboard`); before the focus only a stop or a refusal ends the step. In a
        // locked session nothing can be sent, so the step is decided here on what is there now, and
        // asks or is refused the same way whatever the session's state.
        let keyed = matches!(action, Action::Type | Action::Press);
        let early = !keyed || win32::session_locked();
        if early {
            let dialog = crate::gating::wants_dialog(op, crate::gating::cached_name(self.win, &key).as_deref());
            crate::gating::fresh_dialogs(&mut gate, self.worker, self.h, self.pid, &key);
            crate::gating::fresh_context(&mut gate, self.worker, self.h, &key, dialog);
        }
        if self.presented.is_some() {
            crate::gating::bind_live_selection(&mut gate, self.worker, self.h);
        }
        let (plan, mut ap) = self.pointer.begin(Some(rect), &label);
        self.fresh = None;
        let v = value.map(str::to_string);
        let extra = self.surfaces();
        let g = gate.clone();
        // The pattern first, then the gate on what it does; `last` marks the check right before the
        // dispatch, the only one that uses an approval up.
        let stop_word = skyclimb_input::stop::running_word(gate.generation);
        // A grid click is a coordinate action: always the mouse path, never a pattern.
        let at_point = action == Action::Click && self.grid_point.is_some();
        let job = dispatch_key(self.worker, self.h, extra, key.clone(), plan, stop_word, move |n, last| {
            if at_point {
                keys::ClickHow::parse(v.as_deref())?;
                return Err(if mouse_ok(n) {
                    TAG_MOUSE.to_string()
                } else {
                    "the element under the grid point cannot be clicked by mouse".to_string()
                });
            }
            let p = decide(action, v.as_deref(), n)?;
            if p == Pattern::Focus && keyed {
                if early {
                    g.check_pattern(n, &p, false)?;
                } else {
                    g.prepare(n, &p)?;
                }
                // Keys need an unlocked session: found out before UIA moves focus. No approval is
                // used here: that happens after focus, on what the keys will reach.
                keys_possible()?;
                return Ok(p);
            }
            g.check_pattern(n, &p, last)?;
            Ok(p)
        });
        let sent = match job {
            Ok(Ok(mut sent)) => {
                let pulse = matches!(&sent.dispatch, Dispatch::Sent { pattern, result, .. }
                    if act::click_like(pattern) && !matches!(result, Err((_, true))));
                self.pointer.after(&mut ap, sent.hook.take().flatten(), pulse);
                self.pointer
                    .outcome(&ap, matches!(&sent.dispatch, Dispatch::Sent { result: Ok(_), .. }));
                sent
            }
            Ok(Err(e)) => {
                self.pointer.after(&mut ap, None, false);
                self.pointer.outcome(&ap, false);
                return Err(Stop::new(Mark::Failed, format!("{text}: {e}")));
            }
            Err(e) => {
                self.pointer.after(&mut ap, None, false);
                let note = respawn(self.worker);
                self.win.revalidate = true;
                if matches!(e, RunError::Stopped) {
                    // Starts with "by user" so the batch reports and clears the stop.
                    return Err(Stop::new(
                        Mark::Unknown,
                        format!(
                            "{} while UI Automation was busy; the call may still take effect{note}",
                            self.safety.stop_reason()
                        ),
                    ));
                }
                let why = match e {
                    RunError::Timeout => format!("timed out after {} s; the call may still take effect{note}", JOB_TIMEOUT.as_secs()),
                    e => format!("{}; the call may still take effect{note}", why_unanswered(&e, "step")),
                };
                return Err(Stop::new(Mark::Unknown, format!("unknown delivery: {why}")));
            }
        };
        if let Some(pre) = &sent.pre {
            self.n.full += 1;
            let lines = outline::lines(&pre.nodes);
            self.win.refs.assign(&lines, !pre.partial);
        }
        let node = sent.node.clone().unwrap_or_default();
        let el = || (node.control_type, node.name.as_str(), key.clone(), node.rect);
        let pattern = match sent.dispatch {
            Dispatch::Stale => return Err(Stop::new(Mark::Failed, format!("{text}: element is gone"))),
            Dispatch::Ambiguous(k) => return Err(Stop::new(Mark::Failed, format!("{text}: ambiguous now ({k} elements match)"))),
            Dispatch::NotSent(why) if why == ALREADY => return Ok((Mark::Verified, format!("{text} (already)"))),
            Dispatch::NotSent(why) if why == TAG_MOUSE => {
                let bypass = self.gcfg.mode == approve::Mode::Bypass;
                // No pattern to call: the one input path left is a mouse click on the element. R3-4:
                // the click operates the element's owner (itself when it acts, else the nearest acting
                // ancestor with only text or image parts between), so the owner is classified, named
                // in any approval, bound, and must be what is under the point. No owner, no click.
                // Bypass: when the walk up cannot be read, the click operates the element itself.
                let owner = match self.owner_of_click(&key, &text) {
                    Err(_) if bypass && !node.runtime_id.is_empty() => node.clone(),
                    r => r?,
                };
                let okey: Key = (owner.runtime_id.clone(), owner.control_type);
                let el = approve::El::of(&owner);
                // R4-7: an affirmative or unnamed owner is judged by its dialog as read now.
                if crate::gating::wants_dialog("click", Some(&owner.name)) {
                    crate::gating::fresh_context(&mut gate, self.worker, self.h, &okey, true);
                }
                let named = || Some((owner.control_type, owner.name.as_str(), okey.clone(), owner.rect));
                if let Err(why) = gate.check_el(&el, "click", false)
                    && let Some(g) = approve::gated(&why)
                {
                    return Err(self.gate_stop(g, &gate, named(), value, &text));
                }
                let at = match self.grid_point {
                    // The grid's point, which must still be on the element read now.
                    Some((x, y)) if x >= node.rect[0] && x < node.rect[2] && y >= node.rect[1] && y < node.rect[3] => (x, y),
                    Some(_) => {
                        return Err(Stop::new(
                            Mark::Failed,
                            format!(
                                "{text}: the point is no longer on that element (it moved); nothing was clicked; take a fresh picture and click again"
                            ),
                        ));
                    }
                    None => keys::center(node.rect).ok_or_else(|| Stop::new(Mark::Failed, format!("{text}: no rectangle to click")))?,
                };
                let fg = self.front()?;
                // R6-2: bringing the window forward can change the owner. It is read again now and
                // must be the control that was classified, unchanged.
                if !bypass && keys::PointSig::of(&self.owner_of_click(&key, &text)?) != keys::PointSig::of(&owner) {
                    return Err(Stop::new(
                        Mark::Failed,
                        format!("{text}: refused: what the click would operate changed when the window came forward; nothing was clicked"),
                    ));
                }
                // Its dialog too, for an affirmative or unnamed owner: an unread dialog asks (R4-7).
                if crate::gating::wants_dialog("click", Some(&owner.name)) {
                    crate::gating::fresh_context(&mut gate, self.worker, self.h, &okey, true);
                }
                let how = keys::ClickHow::parse(value).map_err(|e| Stop::new(Mark::Failed, format!("{text}: {e}")))?;
                // V-7: a double click opens what it lands on (a file, a shortcut, a desktop icon):
                // judged as an open, which asks like a launch.
                let op = if how == keys::ClickHow::Double { "open" } else { "click" };
                if let Err(why) = gate.check_el(&el, op, true)
                    && let Some(g) = approve::gated(&why)
                {
                    return Err(self.gate_stop(g, &gate, named(), value, &text));
                }
                if owner.runtime_id != node.runtime_id {
                    text.push_str(&format!(" (operates {} {})", role(owner.control_type), quote(&owner.name)));
                }
                // The owner, or a text or image part of it, must be under the point when the button goes down.
                match self.keys.click(fg, at, how, keys::point_check(keys::PointSig::of(&owner), None)) {
                    keys::Sent::Done(_) => {
                        text.push_str(match how {
                            keys::ClickHow::Single => " (clicked by mouse)",
                            keys::ClickHow::Double => " (double-clicked by mouse)",
                            keys::ClickHow::Right => " (right-clicked by mouse)",
                        });
                        return self.expect_after(Mark::Dispatched, text, expect, until);
                    }
                    other => return Err(self.input_stop(other, &text, "clicked")),
                }
            }
            Dispatch::NotSent(why) => {
                if let Some(g) = approve::gated(&why) {
                    return Err(self.gate_stop(g, &gate, Some(el()), value, &text));
                }
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: {why}; nothing was sent; {}", keys::NEXT_ROUTE),
                ));
            }
            Dispatch::Sent {
                pattern,
                result: Err((msg, true)),
                ..
            } => {
                return Err(Stop::new(
                    Mark::Failed,
                    format!(
                        "{text}: {} refused: {msg}; nothing happened in the app; {}",
                        pattern.route(),
                        keys::NEXT_ROUTE
                    ),
                ));
            }
            Dispatch::Sent {
                pattern,
                result: Err((msg, false)),
                ..
            } => {
                return Err(Stop::new(
                    Mark::Unknown,
                    format!("unknown delivery: {} returned an error: {msg}", pattern.route()),
                ));
            }
            Dispatch::Sent { pattern, .. } => pattern,
        };
        let pre = node.clone();
        // Typing or a chord into a field: UIA focused it; now the keys.
        if keyed && pattern == Pattern::Focus {
            return self.keyboard(action, &node, value.unwrap_or_default(), text, expect, until, gate);
        }
        let mut mark = Mark::Dispatched;
        // The op's own postcondition, read back from the element alone.
        if postcondition(&pattern, &pre, &pre).is_some() {
            let mut k = 0;
            let mut last = String::new();
            loop {
                self.n.refresh += 1;
                match act::refresh(self.worker, self.h, &key) {
                    Fresh::Node(n) => match postcondition(&pattern, &pre, &n) {
                        Some(true) => {
                            mark = Mark::Verified;
                            break;
                        }
                        _ => {
                            last = if action == Action::Type {
                                "value differs".into()
                            } else {
                                outline::line_of(&n).shown
                            }
                        }
                    },
                    Fresh::Gone => {
                        last = "element gone after the action".into();
                        break;
                    }
                    Fresh::Error(e) => {
                        last = format!("re-read failed: {e}");
                        break;
                    }
                    Fresh::NotCached => break,
                }
                if Instant::now() >= until {
                    break;
                }
                let pause = Duration::from_millis(BACKOFF_MS[k.min(BACKOFF_MS.len() - 1)]);
                k += 1;
                self.nap((Instant::now() + pause).min(until))?;
            }
            if mark != Mark::Verified && expect.is_none() {
                let seen = if last.is_empty() {
                    String::new()
                } else {
                    format!(" (now: {last})")
                };
                return Err(Stop::new(Mark::Failed, format!("{text}: did not take effect{seen}")));
            }
            if mark == Mark::Verified && matches!(action, Action::Set | Action::Type) {
                text.push_str(" (read back)");
            }
        }
        self.expect_after(mark, text, expect, until)
    }

    /// The `expect` part of an action step.
    fn expect_after(&mut self, mut mark: Mark, mut text: String, expect: Option<&Cond>, until: Instant) -> Result<(Mark, String), Stop> {
        if let Some(c) = expect {
            match self.wait(c, until) {
                Ok((Ev::True, _)) => {
                    mark = Mark::Verified;
                    text.push_str(&format!(" \u{2192} {}", cond_label(c)));
                }
                Ok((Ev::Ambiguous(m), v)) => {
                    let mut st = Stop::new(Mark::Failed, format!("expect is ambiguous ({} matches)", m.len()));
                    st.detail = item_lines(&v, &m[..m.len().min(8)]);
                    st.shown = m.iter().map(|&i| v.items[i].r).collect();
                    return Err(st);
                }
                Ok((Ev::False(why), _)) => {
                    return Err(Stop::new(Mark::Failed, format!("{text}: expected {} ({why})", cond_label(c))));
                }
                Err(e) => return Err(err_stop(e, Mark::Failed, &text)),
            }
        }
        Ok((mark, text))
    }

    /// The window (main or one of its dialogs) in the foreground, brought there by winops if needed.
    fn front(&mut self) -> Result<Hwnd, Stop> {
        let also = self.surfaces();
        self.keys.foreground(self.h, &also).map(|(fg, _)| fg).map_err(|e| {
            let next = if e.contains("skyclimb's own") || e.contains("locked") {
                String::new()
            } else {
                format!("; bring it forward with desk focus, then {}", keys::NEXT_ROUTE)
            };
            Stop::new(Mark::Failed, format!("refused: {e}; nothing was sent{next}"))
        })
    }

    /// A refused, partial or stopped send, as a stop.
    fn input_stop(&mut self, s: keys::Sent, text: &str, verb: &str) -> Stop {
        match s {
            keys::Sent::Done(_) => Stop::new(Mark::Dispatched, text.to_string()),
            keys::Sent::Refused(r) => Stop::new(
                Mark::Failed,
                format!("{text}: refused: {r}; nothing was {verb}; {}", keys::NEXT_ROUTE),
            ),
            keys::Sent::Partial(r) => Stop::new(Mark::Unknown, format!("unknown delivery: {text}: {r}")),
            keys::Sent::Stopped { sent, total } => {
                self.keys.release_all();
                Stop::new(
                    Mark::Unknown,
                    format!("{} after {sent} of {total} {verb}", self.safety.stop_reason()),
                )
            }
        }
    }

    /// After a UIA focus: bring the window forward, check focus landed, then decide the keys (R5-1) on
    /// the element and its form as they are now, and only then type or press. Every chunk checks
    /// that focus is still on this element, that it is not a password field and that it still is
    /// what the keys were decided on. Control characters in typed text go as their keys; before each
    /// one the element is read again, and after each one focus is looked up again: a new element must
    /// take text and pass the gate on its own before anything more is sent.
    #[allow(clippy::too_many_arguments)]
    fn keyboard(
        &mut self,
        action: Action,
        node: &Node,
        value: &str,
        text: String,
        expect: Option<&Cond>,
        until: Instant,
        mut gate: Gate,
    ) -> Result<(Mark, String), Stop> {
        let key: Key = (node.runtime_id.clone(), node.control_type);
        self.front()?;
        // The element as it is after focus and foreground: what the keys are decided on.
        let (worker, h) = (&mut *self.worker, self.h);
        let k2 = key.clone();
        let now = keys::poll(Duration::from_millis(500), || match act::refresh(worker, h, &k2) {
            Fresh::Node(n) if n.focused => Some(Some(n)),
            Fresh::Node(_) => None,
            _ => Some(None),
        });
        let Some(Some(mut cur_node)) = now else {
            return Err(Stop::new(
                Mark::Failed,
                format!(
                    "{text}: focus did not land on the field; nothing was typed; click into it first (or at its point on a picture), then try again"
                ),
            ));
        };
        let bypass = self.gcfg.mode == approve::Mode::Bypass;
        // The window in front once focus has landed: focusing a field in an owned dialog activates
        // that dialog, which can come after the first look. It must still be the window or one of
        // its own surfaces (`front`), and the focused control must sit in it.
        let fg = self.front()?;
        let mut control = skyclimb_input::sys::gui_focus(fg)
            .filter(|&c| win32::root_of(c) == fg)
            .ok_or_else(|| Stop::new(Mark::Failed, format!("{text}: no keyboard focus in the window; nothing was typed")))?;
        if !self.safety.stop.current(self.gen0) {
            return Err(Stop::new(Mark::NotRun, self.safety.stop_reason()));
        }
        // R5-13: the chord as the keys that go down on the layout of the window now in front; the
        // same chord is classified, bound and sent.
        // A key plan: parsed against the field's text now; the gate classifies its most
        // consequential key and binds the whole plan's text.
        let plan = if action == Action::Press && crate::keyplan::is_plan(value) {
            if cur_node.password {
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: no key plans in a password field; nothing was sent"),
                ));
            }
            let p = crate::keyplan::parse(value, cur_node.value.as_deref())
                .map_err(|e| Stop::new(Mark::Failed, format!("{text}: {e}; nothing was sent")))?;
            Some(p)
        } else {
            None
        };
        let chord = match (&plan, action == Action::Press) {
            (Some(p), _) => {
                let c = self.gcfg.rechord(&mut gate, &crate::keyplan::representative(p));
                gate.value = approve::value_hash(Some(value.trim()));
                c
            }
            (None, true) => self.gcfg.rechord(&mut gate, value),
            (None, false) => None,
        };
        gate.title = win32::title(self.win.id.hwnd);
        // R5-1: the form and dialog read fresh now, after focus (one read, as Enter always had).
        crate::gating::fresh_dialogs(&mut gate, self.worker, self.h, self.pid, &key);
        crate::gating::fresh_context(&mut gate, self.worker, self.h, &key, false);
        let el = approve::El::of(&cur_node);
        if let Err(why) = gate.check_el(&el, gate.op, true)
            && let Some(g) = approve::gated(&why)
        {
            let named = Some((cur_node.control_type, cur_node.name.as_str(), key.clone(), cur_node.rect));
            let mut st = self.gate_stop(g, &gate, named, Some(value), &text);
            if st.mark == Mark::NotRun && st.why.contains("NEEDS_APPROVAL") {
                st.detail.push_str("focus was moved to the element; no key was sent\n");
            }
            return Err(st);
        }
        let approved = gate.granted.load(std::sync::atomic::Ordering::SeqCst);
        let mut text = text;
        if action == Action::Press {
            let Some(chord) = chord else {
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: the chord has no key on this keyboard layout; nothing was sent"),
                ));
            };
            if let Some(p) = &plan {
                let check = keys::focus_check(self.h, Some(key.clone()), Some(keys::Sig::press(&cur_node)));
                return match self.keys.plan(fg, Some(control), p, check) {
                    keys::Sent::Done(_) => {
                        let text = format!("{text} ({})", crate::keyplan::summary(p));
                        self.expect_after(Mark::Dispatched, text, expect, until)
                    }
                    other => Err(self.input_stop(other, &text, "keys pressed")),
                };
            }
            return match self.keys.press(
                fg,
                Some(control),
                &chord,
                keys::focus_check(self.h, Some(key.clone()), Some(keys::Sig::press(&cur_node))),
            ) {
                keys::Sent::Done(_) => self.expect_after(Mark::Dispatched, text, expect, until),
                other => Err(self.input_stop(other, &text, "keys pressed")),
            };
        }
        let segs = segments(value).map_err(|e| Stop::new(Mark::Failed, format!("{text}: refused: {e}; nothing was typed")))?;
        let total = value.chars().count();
        let mut sent = 0usize;
        let mut cur = key.clone();
        let mut moved = false;
        for (i, seg) in segs.iter().enumerate() {
            // R3-7: a key split out of the text meets the same press rules as a press step, on the
            // element that has focus now, read again right before it (R5-1). An approval of the whole
            // text covers its asks.
            if let Seg::Key(k) = seg {
                let fresh = match act::refresh(self.worker, self.h, &cur) {
                    Fresh::Node(n) if n.focused => Ok(n),
                    Fresh::Node(_) => Err("keyboard focus moved".to_string()),
                    Fresh::Gone => Err("the element is gone".to_string()),
                    Fresh::NotCached | Fresh::Error(_) => Err("the element could not be read again".to_string()),
                };
                let ok = fresh.and_then(|n| {
                    // R6-4: the field must still say it takes text as it did when typing began;
                    // the baseline is never replaced by changed evidence (not checked in bypass).
                    if !bypass && keys::Sig::typing(&n) != keys::Sig::typing(&cur_node) {
                        return Err("the field no longer says it takes text as it did".to_string());
                    }
                    self.split_key_ok(k, &n, &cur, approved)?;
                    cur_node = n;
                    Ok(())
                });
                if let Err(why) = ok {
                    let mark = if sent == 0 { Mark::Failed } else { Mark::Unknown };
                    let head = if sent == 0 {
                        String::new()
                    } else {
                        "unknown delivery: ".to_string()
                    };
                    return Err(Stop::new(
                        mark,
                        format!(
                            "{head}{text}: {sent} of {total} characters typed, then the {k} key was not sent ({why}); the rest was not typed"
                        ),
                    ));
                }
            }
            // R6-4: every text segment goes only into an element that takes text (in bypass, into
            // whatever the model picked: a Word page has no Value pattern).
            if !bypass && matches!(seg, Seg::Text(_)) && !approve::editable_node(&cur_node) {
                let (mark, head) = if sent == 0 {
                    (Mark::Failed, String::new())
                } else {
                    (Mark::Unknown, "unknown delivery: ".to_string())
                };
                return Err(Stop::new(
                    mark,
                    format!(
                        "{head}{text}: {sent} of {total} characters typed, then the field no longer said it takes text; the rest was not typed"
                    ),
                ));
            }
            let out = match seg {
                Seg::Text(s) => self.keys.type_text(
                    fg,
                    control,
                    s,
                    keys::focus_check(self.h, Some(cur.clone()), Some(keys::Sig::typing(&cur_node))),
                ),
                Seg::Key(k) => self.keys.press(
                    fg,
                    Some(control),
                    k,
                    keys::focus_check(self.h, Some(cur.clone()), Some(keys::Sig::press(&cur_node))),
                ),
            };
            match out {
                keys::Sent::Done(note) => {
                    if let Some(n) = note {
                        text.push_str(&format!(" ({n})"));
                    }
                }
                other if sent == 0 => return Err(self.input_stop(other, &text, "characters typed")),
                other => {
                    let why = match other {
                        keys::Sent::Refused(r) | keys::Sent::Partial(r) => r,
                        keys::Sent::Stopped { .. } => {
                            self.keys.release_all();
                            self.safety.stop_reason()
                        }
                        keys::Sent::Done(_) => String::new(),
                    };
                    return Err(Stop::new(
                        Mark::Unknown,
                        format!("unknown delivery: {text}: {sent} of {total} characters typed, then {why}"),
                    ));
                }
            }
            sent += match seg {
                Seg::Text(s) => s.chars().count(),
                Seg::Key(_) => 1,
            };
            if !matches!(seg, Seg::Key(_)) || i + 1 == segs.len() {
                continue;
            }
            // A key can move focus (Tab) or open something (Enter): look again before the rest.
            let now = match self.worker.focused(self.h, JOB_TIMEOUT) {
                Ok(Some(n)) => n,
                Ok(None) | Err(_) => {
                    return Err(Stop::new(
                        Mark::Unknown,
                        format!(
                            "unknown delivery: {text}: {sent} of {total} characters typed, then keyboard focus could not be found; the rest was not typed"
                        ),
                    ));
                }
            };
            let now_key: Key = (now.runtime_id.clone(), now.control_type);
            if now_key == cur {
                // The same element: what the rest is typed against is what it is now.
                if !bypass && keys::Sig::typing(&now) != keys::Sig::typing(&cur_node) {
                    return Err(Stop::new(
                        Mark::Unknown,
                        format!(
                            "unknown delivery: {text}: {sent} of {total} characters typed, then the field no longer said it takes text; the rest was not typed"
                        ),
                    ));
                }
                cur_node = now;
                continue;
            }
            if now_key.0.is_empty() {
                return Err(Stop::new(
                    Mark::Unknown,
                    format!(
                        "unknown delivery: {text}: {sent} of {total} characters typed, then focus moved to an element with no RuntimeId; the rest was not typed"
                    ),
                ));
            }
            let el = approve::El::of(&now);
            // The rest is classified as typing into the new element, its newlines as Enter there.
            let gate = self.gcfg.gate(self.win, "type", Some(value), None);
            let mut gate = approve::Gate {
                newline: segs[i + 1..].contains(&Seg::Key("enter")),
                ..gate
            };
            gate.needs_context = gate.newline;
            gate.context_known = !gate.newline;
            crate::gating::fresh_context(&mut gate, self.worker, self.h, &now_key, false);
            if let Err(why) = gate.check_el(&el, "type", true) {
                let what = approve::gated(&why).map_or(why.clone(), |g| match g {
                    approve::Gated::Ask(m) | approve::Gated::Refuse(m) | approve::Gated::NotApproved(m) | approve::Gated::Void(m) => m,
                    approve::Gated::Stop => self.safety.stop_reason(),
                });
                return Err(Stop::new(
                    Mark::Unknown,
                    format!(
                        "unknown delivery: {text}: {sent} of {total} characters typed, then focus moved to {} {}; the rest was not typed ({what})",
                        crate::outline::role(now.control_type),
                        quote(&now.name)
                    ),
                ));
            }
            control = skyclimb_input::sys::gui_focus(fg)
                .filter(|&c| win32::root_of(c) == fg)
                .unwrap_or(control);
            cur = now_key;
            cur_node = now;
            moved = true;
        }
        let mut mark = Mark::Dispatched;
        if !moved {
            // Read back what the control shows, when it shows a value.
            let want = normalize_newlines(value);
            let (worker, h) = (&mut *self.worker, self.h);
            let seen = keys::poll(Duration::from_millis(400), || match act::refresh(worker, h, &key) {
                Fresh::Node(n) if !n.password => n.value.map(|v| normalize_newlines(&v).contains(&want)).filter(|ok| *ok),
                _ => Some(false),
            });
            if seen == Some(true) {
                mark = Mark::Verified;
                text.push_str(" (read back)");
            }
        } else {
            text.push_str(" (focus moved part way)");
        }
        self.expect_after(mark, text, expect, until)
    }

    /// A key split out of typed text (enter, tab, backspace, escape), classified as a press of that
    /// key on the element with focus, with its form read fresh when the key can submit. An Ask passes
    /// only when the type step itself was approved (that approval covered this exact text).
    fn split_key_ok(&mut self, k: &str, node: &Node, key: &Key, approved: bool) -> Result<(), String> {
        let mut gate = self.gcfg.gate(self.win, "press", Some(k), None);
        crate::gating::fresh_context(&mut gate, self.worker, self.h, key, false);
        let v = gate.verdict_of(&approve::El::of(node), "press");
        match v {
            approve::Verdict::Allow => Ok(()),
            approve::Verdict::Ask(_) if approved => Ok(()),
            approve::Verdict::Ask(m) | approve::Verdict::Refuse(m) => Err(m),
        }
    }

    /// A chord to the window itself (no ref): the window must be in the foreground. The chord goes to
    /// whatever has keyboard focus, so the gate classifies it against that element: Space or Enter on a
    /// button is a click on it, and nothing is typed into a password field. When the element with
    /// focus cannot be found, nothing is sent.
    fn press_window(&mut self, chord: &str, expect: Option<&Cond>, until: Instant) -> Result<(Mark, String), Stop> {
        let text = format!("press {}", short(chord));
        // R5-7: a key the user just spoke (an instant voice command) does not wait for quiet, like
        // their spoken scroll; any other key does.
        if !self.voice_direct {
            self.quiet(until)?;
        }
        self.fresh = None;
        let mut gate = self.gcfg.gate(self.win, "press", Some(chord), self.presented);
        if self.presented.is_some() {
            crate::gating::bind_live_selection(&mut gate, self.worker, self.h);
        }
        // A first look before the window comes forward, with no approval used: a refusal ends the
        // step now; when the window cannot come forward, the step asks or is refused on what this
        // look says, bound to the window (its focused element cannot be known then).
        let first = gate.verdict_quiet(&approve::El::window(), "press");
        if matches!(first, approve::Verdict::Refuse(_))
            && let Err(why) = gate.check_el(&approve::El::window(), "press", false)
            && let Some(g) = approve::gated(&why)
        {
            return Err(self.gate_stop(g, &gate, None, Some(chord), &text));
        }
        let fg = match self.front() {
            Ok(fg) => fg,
            Err(stop) => {
                let probe = if matches!(first, approve::Verdict::Allow) {
                    Ok(())
                } else {
                    gate.check_el(&approve::El::window(), "press", false)
                };
                return match probe.err().and_then(|w| approve::gated(&w)) {
                    Some(g) => Err(self.gate_stop(g, &gate, None, Some(chord), &text)),
                    None => Err(stop),
                };
            }
        };
        // R5-13: the chord again, on the layout of the window now in front: that exact chord is
        // classified, bound and sent.
        let plan = if crate::keyplan::is_plan(chord) {
            Some(crate::keyplan::parse(chord, None).map_err(|e| Stop::new(Mark::Failed, format!("{text}: {e}; nothing was sent")))?)
        } else {
            None
        };
        let sent_chord = match &plan {
            Some(p) => {
                let c = self.gcfg.rechord(&mut gate, &crate::keyplan::representative(p));
                gate.value = approve::value_hash(Some(chord.trim()));
                c
            }
            None => self.gcfg.rechord(&mut gate, chord),
        };
        let bypass = self.gcfg.mode == approve::Mode::Bypass;
        let found = self.worker.focused(self.h, JOB_TIMEOUT);
        let unseen = match &found {
            Ok(Some(n)) => n.runtime_id.is_empty(),
            _ => true,
        };
        let focused = match found {
            // Bypass: keys to the window go out even when UI Automation cannot say which element
            // has focus (drawn apps, games, some documents); the window must still be in front.
            other if bypass && unseen => {
                if other.is_err() {
                    respawn(self.worker);
                }
                if let Err(why) = gate.check_el(&approve::El::window(), "press", true)
                    && let Some(g) = approve::gated(&why)
                {
                    return Err(self.gate_stop(g, &gate, None, Some(chord), &text));
                }
                let Some(sent_chord) = sent_chord else {
                    return Err(Stop::new(
                        Mark::Failed,
                        format!("{text}: the chord has no key on this keyboard layout; nothing was sent"),
                    ));
                };
                if let Some(p) = &plan {
                    return match self.keys.plan(fg, None, p, keys::focus_check(self.h, None, None)) {
                        keys::Sent::Done(_) => {
                            let text = format!("{text} ({})", crate::keyplan::summary(p));
                            self.expect_after(Mark::Dispatched, text, expect, until)
                        }
                        other => Err(self.input_stop(other, &text, "keys pressed")),
                    };
                }
                return match self.keys.press(fg, None, &sent_chord, keys::focus_check(self.h, None, None)) {
                    keys::Sent::Done(_) => self.expect_after(Mark::Dispatched, text, expect, until),
                    other => Err(self.input_stop(other, &text, "keys pressed")),
                };
            }
            Ok(Some(n)) => n,
            Ok(None) => {
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: no element of this window has keyboard focus that skyclimb can see; nothing was sent"),
                ));
            }
            Err(_) => {
                respawn(self.worker);
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: could not tell which element has keyboard focus; nothing was sent"),
                ));
            }
        };
        if focused.runtime_id.is_empty() {
            // R3-9: keys need an element that can be told apart from every other one.
            return Err(Stop::new(
                Mark::Failed,
                format!(
                    "{text}: refused: the element with keyboard focus has no RuntimeId, so where the keys land cannot be checked; nothing was sent"
                ),
            ));
        }
        crate::gating::fresh_dialogs(
            &mut gate,
            self.worker,
            self.h,
            self.pid,
            &(focused.runtime_id.clone(), focused.control_type),
        );
        crate::gating::fresh_context(
            &mut gate,
            self.worker,
            self.h,
            &(focused.runtime_id.clone(), focused.control_type),
            false,
        );
        // R5-11: every key, a shortcut that asks whatever has focus included, is decided and bound
        // on the element with focus now.
        if let Err(why) = gate.check_node(&focused)
            && let Some(g) = approve::gated(&why)
        {
            let el = Some((
                focused.control_type,
                focused.name.as_str(),
                (focused.runtime_id.clone(), focused.control_type),
                focused.rect,
            ));
            return Err(self.gate_stop(g, &gate, el, Some(chord), &text));
        }
        let want = (focused.runtime_id.clone(), focused.control_type);
        let Some(sent_chord) = sent_chord else {
            return Err(Stop::new(
                Mark::Failed,
                format!("{text}: refused: the chord has no key on this keyboard layout; nothing was sent"),
            ));
        };
        if plan.is_some() {
            if focused.password {
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: no key plans in a password field; nothing was sent"),
                ));
            }
            // Parsed again against the text of the field that has focus (for "select \"t\"").
            let p = crate::keyplan::parse(chord, focused.value.as_deref())
                .map_err(|e| Stop::new(Mark::Failed, format!("{text}: {e}; nothing was sent")))?;
            let check = keys::focus_check(self.h, Some(want), Some(keys::Sig::press(&focused)));
            return match self.keys.plan(fg, None, &p, check) {
                keys::Sent::Done(_) => {
                    let text = format!("{text} ({})", crate::keyplan::summary(&p));
                    self.expect_after(Mark::Dispatched, text, expect, until)
                }
                other => Err(self.input_stop(other, &text, "keys pressed")),
            };
        }
        match self.keys.press(
            fg,
            None,
            &sent_chord,
            keys::focus_check(self.h, Some(want), Some(keys::Sig::press(&focused))),
        ) {
            keys::Sent::Done(_) => self.expect_after(Mark::Dispatched, text, expect, until),
            other => Err(self.input_stop(other, &text, "keys pressed")),
        }
    }

    /// Mouse drag from one element to another (or to a target that resolves when the step runs).
    fn drag(
        &mut self,
        idx: usize,
        rest: &[Step],
        subject: &Subject,
        to: Option<&Subject>,
        expect: Option<&Cond>,
        until: Instant,
    ) -> Result<(Mark, String), Stop> {
        let to = to.ok_or_else(|| Stop::new(Mark::Failed, "drag needs to"))?;
        let (key, r, rect, label) = self.target(subject, until)?;
        let (dkey, dr, _, dlabel) = self.target(to, until)?;
        if let Some((w, title)) = self.unexpected(rest) {
            return Err(self.unexpected_stop(w, &title));
        }
        let text = format!(
            "drag {} to {}",
            if label.is_empty() { format!("e{r}") } else { short(&label) },
            if dlabel.is_empty() { format!("e{dr}") } else { short(&dlabel) }
        );
        self.preview(idx, rect);
        self.quiet(until)?;
        self.fresh = None;
        let fresh = |run: &mut Self, k: &Key| match act::refresh(run.worker, run.h, k) {
            Fresh::Node(n) => Ok(n),
            Fresh::Gone => Err(Stop::new(Mark::Failed, "drag: an element is gone".to_string())),
            _ => Err(Stop::new(
                Mark::Failed,
                "drag: an element cannot be re-read on its own; snapshot first".to_string(),
            )),
        };
        let src = fresh(self, &key)?;
        let dst = fresh(self, &dkey)?;
        let bypass = self.gcfg.mode == approve::Mode::Bypass;
        if !bypass && (src.password || dst.password) {
            return Err(Stop::new(Mark::Failed, format!("{text}: refused: password field")));
        }
        // R4-1: what a press or release at each end would operate, found like a mouse click's owner.
        let src_owner = self.owner_of(&src, &key, &text)?;
        let dst_owner = self.owner_of(&dst, &dkey, &text)?;
        let (Some(a), Some(b)) = (keys::center(src.rect), keys::center(dst.rect)) else {
            return Err(Stop::new(Mark::Failed, format!("{text}: an element has no rectangle")));
        };
        // Closer than the system drag distance, the press and release are a click on the source.
        let (tx, ty) = win32::drag_threshold();
        if (a.0 - b.0).abs() <= tx && (a.1 - b.1).abs() <= ty {
            return Err(Stop::new(
                Mark::Failed,
                format!("{text}: refused: the two ends are within the system drag distance, so it would be a click; nothing was sent"),
            ));
        }
        let skey: Key = (src_owner.runtime_id.clone(), src_owner.control_type);
        let okey: Key = (dst_owner.runtime_id.clone(), dst_owner.control_type);
        let mut gate = self.gcfg.gate(self.win, "drag", None, self.presented);
        gate.drop = Some(dst_owner.name.clone());
        gate.drop_key = Some(okey.clone());
        // Each end is a potential click: an affirmative or unnamed one reads its dialog fresh.
        let src_el = approve::El::of(&src_owner);
        let dst_el = approve::El::of(&dst_owner);
        let (src_click, src_dialogs) = {
            let mut g = gate.clone();
            crate::gating::fresh_context(
                &mut g,
                self.worker,
                self.h,
                &skey,
                crate::gating::wants_dialog("click", Some(&src_owner.name)),
            );
            (g.verdict_of(&src_el, "click"), g.dialogs.clone())
        };
        let (dst_click, dst_texts) = {
            let mut g = gate.clone();
            crate::gating::fresh_context(
                &mut g,
                self.worker,
                self.h,
                &okey,
                crate::gating::wants_dialog("click", Some(&dst_owner.name)),
            );
            (g.verdict_of(&dst_el, "click"), g.dialogs.texts_for(Some(&okey)).to_vec())
        };
        // R5-9: both ends are bound as read now: the source's dialog through the gate's dialogs,
        // the target's through the bound value.
        gate.dialogs = src_dialogs;
        gate.value = approve::value_hash(Some(&dst_texts.join("\u{1f}")));
        let dropped = gate.verdict_of(&src_el, "drag");
        if self.presented.is_some() {
            crate::gating::bind_live_selection(&mut gate, self.worker, self.h);
        }
        // The strictest of the three holds; one approval covers the drag of this source onto this
        // target.
        let verdict = strictest([
            tag_verdict(src_click, "at the source"),
            tag_verdict(dst_click, "at the drop target"),
            dropped,
        ]);
        let named = Some((src_owner.control_type, src_owner.name.as_str(), skey.clone(), src_owner.rect));
        if let Err(why) = gate.settle(verdict.clone(), &src_el, "drag", false)
            && let Some(g) = approve::gated(&why)
        {
            return Err(self.gate_stop(g, &gate, named, None, &text));
        }
        let fg = self.front()?;
        // R6-2: both ends read again after the window came forward; a changed owner refuses.
        let src_again = self.owner_of(&src, &key, &text)?;
        let dst_again = self.owner_of(&dst, &dkey, &text)?;
        if !bypass
            && (keys::PointSig::of(&src_again) != keys::PointSig::of(&src_owner)
                || keys::PointSig::of(&dst_again) != keys::PointSig::of(&dst_owner))
        {
            return Err(Stop::new(
                Mark::Failed,
                format!("{text}: refused: what an end of the drag would operate changed when the window came forward; nothing was sent"),
            ));
        }
        if let Err(why) = gate.settle(verdict, &src_el, "drag", true)
            && let Some(g) = approve::gated(&why)
        {
            return Err(self.gate_stop(g, &gate, named, None, &text));
        }
        // The source owner (or an inert part of it) must be under the pointer when the button goes
        // down, and the target's when it comes up.
        match self.keys.drag(
            fg,
            a,
            b,
            src_owner.rect,
            keys::point_check(keys::PointSig::of(&src_owner), Some(keys::PointSig::of(&dst_owner))),
        ) {
            keys::Sent::Done(_) => self.expect_after(Mark::Dispatched, format!("{text} (by mouse)"), expect, until),
            other => Err(self.input_stop(other, &text, "drag steps sent")),
        }
    }

    /// R3-4: the control a mouse click on `key` operates, read now. Unreadable is a refusal.
    fn owner_of_click(&mut self, key: &Key, text: &str) -> Result<Node, Stop> {
        let chain = match self
            .worker
            .read_part(self.h, crate::sys::uia::Part::Ancestors(key.clone()), LIMITS, JOB_TIMEOUT)
        {
            Ok(Ok(Some(a))) if !a.partial => a.nodes,
            Ok(_) => {
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: what the click would operate cannot be read; nothing was clicked"),
                ));
            }
            Err(_) => {
                let note = respawn(self.worker);
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: what the click would operate could not be read in time{note}; nothing was clicked"),
                ));
            }
        };
        match keys::click_owner_in(&chain, self.gcfg.mode == approve::Mode::Bypass) {
            Ok(i) => Ok(chain[i].clone()),
            Err(why) => Err(Stop::new(
                Mark::Failed,
                format!("{text}: refused: {why}; nothing was clicked; {}", keys::NEXT_ROUTE),
            )),
        }
    }

    /// The control a press or release on `n` operates (R4-1): its click owner, or `n` itself when
    /// nothing above it acts. Unreadable is a refusal.
    fn owner_of(&mut self, n: &Node, key: &Key, text: &str) -> Result<Node, Stop> {
        let chain = match self
            .worker
            .read_part(self.h, crate::sys::uia::Part::Ancestors(key.clone()), LIMITS, JOB_TIMEOUT)
        {
            Ok(Ok(Some(a))) if !a.partial => a.nodes,
            Ok(_) => {
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: what a press there would operate cannot be read; nothing was sent"),
                ));
            }
            Err(_) => {
                let note = respawn(self.worker);
                return Err(Stop::new(
                    Mark::Failed,
                    format!("{text}: refused: what a press there would operate could not be read in time{note}; nothing was sent"),
                ));
            }
        };
        match keys::click_owner_in(&chain, self.gcfg.mode == approve::Mode::Bypass) {
            Ok(i) => Ok(chain[i].clone()),
            Err(why) if why.contains("cannot be read") => Err(Stop::new(Mark::Failed, format!("{text}: refused: {why}; nothing was sent"))),
            // Nothing between the element and its window acts: the element itself is what a press
            // there touches (a passive pane). R5-9: with anything acting above it (behind a part
            // that is not a text or image), the press could operate that, so it is refused.
            Err(_) if passive_chain(&chain) && n.caps_ok && !n.props_failed && !n.runtime_id.is_empty() => Ok(n.clone()),
            Err(why) => Err(Stop::new(Mark::Failed, format!("{text}: refused: {why}; nothing was sent"))),
        }
    }
}

/// R5-9: nothing from the element up to its window acts, and every node on the way was read.
fn passive_chain(chain: &[Node]) -> bool {
    chain
        .iter()
        .take_while(|n| n.control_type != 50032)
        .all(|n| n.caps_ok && !n.props_failed && !n.runtime_id.is_empty() && !keys::actionable(n))
}

/// An Ask or Refuse with where it applies, for a drag's end.
fn tag_verdict(v: approve::Verdict, at: &str) -> approve::Verdict {
    match v {
        approve::Verdict::Ask(m) => approve::Verdict::Ask(format!("{m} {at}")),
        approve::Verdict::Refuse(m) => approve::Verdict::Refuse(format!("{m} ({at})")),
        v => v,
    }
}

/// The strictest verdict: any refusal, else the first ask, else allow.
fn strictest(vs: [approve::Verdict; 3]) -> approve::Verdict {
    if let Some(r) = vs.iter().find(|v| matches!(v, approve::Verdict::Refuse(_))) {
        return r.clone();
    }
    vs.iter()
        .find(|v| matches!(v, approve::Verdict::Ask(_)))
        .cloned()
        .unwrap_or(approve::Verdict::Allow)
}

impl Engine {
    /// `find`: matching elements as outline lines with refs, from one full read.
    pub fn find(&mut self, window: &str, sel: Selector, limit: Option<usize>) -> Result<String, String> {
        let t = Instant::now();
        if sel.role.is_none() && sel.name.is_none() && sel.id.is_none() && sel.within.is_none() {
            return Err("give role, name or within".into());
        }
        if let Some(r) = &sel.role
            && r != "dialog"
            && !(50000..=50040).any(|ct| role(ct) == r)
        {
            return Err(format!("unknown role {r:?}"));
        }
        let shared = self.worker.clone();
        let mut link = crate::link::lock(&shared)?;
        let win = self.session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        let (h, pid) = (win.id.hwnd, win.id.pid);
        let acq = act::read(&mut link, h, surfaces(h, pid, None))?;
        drop(link);
        let lines = outline::lines(&acq.nodes);
        let (refs, _) = win.refs.assign(&lines, !acq.partial);
        crate::screen::feed_read(win.n, h, &lines, &refs, &acq.nodes, !acq.partial);
        let view = View::build(&lines, &acq.nodes, &refs, !acq.partial);
        // Later act and batch diffs need a baseline; keep the one the agent saw if there is one.
        if win.last.is_none() {
            win.rev += 1;
            win.last = Some(ref_lines(&lines, &refs));
        }
        win.revalidate = false;
        let hits = steps::matches(&view, &sel);
        let limit = limit.unwrap_or(FIND_LIMIT).clamp(1, FIND_MAX);
        let mut out = if hits.is_empty() {
            "none\n".to_string()
        } else {
            item_lines(&view, &hits[..hits.len().min(limit)])
        };
        if hits.len() > limit {
            let _ = writeln!(out, "+{} more", hits.len() - limit);
        }
        if acq.partial {
            out.push_str("note: partial read, some elements may be missing\n");
        }
        let n_hits = hits.len() as u64;
        self.record(&[
            ("op", V::S("find")),
            ("hits", V::U(n_hits)),
            ("partial", V::B(acq.partial)),
            ("us", V::U(t.elapsed().as_micros() as u64)),
        ]);
        Ok(out)
    }

    pub fn batch(
        &mut self,
        window: &str,
        steps_json: &[Value],
        timeout_ms: Option<u64>,
        approval: Option<String>,
    ) -> Result<String, String> {
        self.batch_inner(window, steps_json, timeout_ms, approval, false)
    }

    /// `batch`; `for_guide`: a guide's do-step or do-rest the user asked for, which runs in guide mode too.
    pub fn batch_inner(
        &mut self,
        window: &str,
        steps_json: &[Value],
        timeout_ms: Option<u64>,
        approval: Option<String>,
        for_guide: bool,
    ) -> Result<String, String> {
        let t0 = Instant::now();
        // A grid click's point belongs to this call alone, whatever happens next.
        let grid_point = self.grid_point.take();
        let mut plan = steps::parse(steps_json)?;
        if self.guide_mode() && !for_guide {
            return Err(GUIDE_REFUSAL.into());
        }
        // `{"at":"cursor"}`: what the pointer is on now, resolved once for the whole call.
        if steps::uses_cursor(&mut plan) {
            let r = self.cursor_ref(window)?;
            steps::bind_cursor(&mut plan, r);
        }
        let presented = match approval.as_deref() {
            Some(a) => Some(approve::parse_id(a).ok_or_else(|| format!("bad approval id {a:?}: expected aN"))?),
            None => None,
        };
        // R4-1: drag is off unless the engine was started with --drag on.
        if !crate::keys::DRAG.load(std::sync::atomic::Ordering::Relaxed)
            && plan.iter().any(|s| matches!(s.kind, steps::Kind::Act { action: Action::Drag, .. }))
        {
            return Err(crate::keys::DRAG_OFF.into());
        }
        let deadline = t0 + Duration::from_millis(steps::total_ms(timeout_ms));
        let preview = self.preview;
        let voice_direct = self.voice_direct;
        let shared = self.worker.clone();
        let mut guard = crate::link::lock(&shared)?;
        let worker = &mut *guard;
        let Engine {
            session,
            pointer,
            safety,
            keys,
            gcfg,
            ..
        } = self;
        let win = session.win(window)?;
        let wn = win.n;
        if !win.id.alive() {
            return Err(format!("w{wn} is gone"));
        }
        if win.revalidate {
            return Err(format!(
                "refs in w{wn} need re-validation after a timed-out call: snapshot w{wn} first"
            ));
        }
        let (h, pid) = (win.id.hwnd, win.id.pid);
        let rev0 = win.rev;
        let before: HashSet<Hwnd> = win32::top_level_windows().into_iter().collect();
        let unowned = !win32::process_name(pid).eq_ignore_ascii_case("applicationframehost.exe");
        let known: HashSet<Hwnd> = surfaces(h, pid, None).into_iter().collect();
        let mut run = Run {
            worker,
            win,
            pointer,
            h,
            pid,
            before,
            known,
            unowned,
            n: Counts::default(),
            fresh: None,
            safety,
            keys,
            gen0: gcfg.generation.load(std::sync::atomic::Ordering::SeqCst),
            gcfg,
            presented,
            preview,
            took_over: false,
            voice_direct,
            grid_point,
            matched: None,
        };

        let mut lines: Vec<StepLine> = plan
            .iter()
            .map(|s| StepLine {
                mark: Mark::NotRun,
                text: describe(s),
                check: matches!(s.kind, Kind::Wait(_) | Kind::Assert(_) | Kind::Act { expect: Some(_), .. }),
                skipped: false,
            })
            .collect();
        let mut stop: Option<(usize, Stop)> = None;
        let mut step_log: Vec<(usize, &'static str, Mark, u64, Counts)> = Vec::new();
        for (i, st) in plan.iter().enumerate() {
            let ts = Instant::now();
            let n0 = run.n;
            if !run.safety.stop.current(run.gen0) {
                stop = Some((i, Stop::new(Mark::NotRun, run.safety.stop_reason())));
                break;
            }
            if ts >= deadline {
                stop = Some((
                    i,
                    Stop::new(
                        Mark::NotRun,
                        format!("batch time limit ({} ms) reached", steps::total_ms(timeout_ms)),
                    ),
                ));
                break;
            }
            if !win32::is_window(h) {
                stop = Some((i, Stop::new(Mark::NotRun, "the window closed")));
                break;
            }
            let default = if matches!(st.kind, Kind::Assert(_)) {
                steps::ASSERT_MS
            } else {
                steps::DEFAULT_STEP_MS
            };
            let until = (ts + Duration::from_millis(st.timeout_ms.unwrap_or(default))).min(deadline);
            let surf0: HashSet<Hwnd> = run.surfaces().into_iter().collect();

            // A modal dialog nobody asked for: stop before acting behind it.
            if let Some((w, title)) = run.unexpected(&plan[i..]) {
                stop = Some((i, run.unexpected_stop(w, &title)));
                break;
            }
            if let Some(c) = &st.when {
                // Evaluated now, or polled up to the step's own timeout when one is given.
                let when_until = if st.timeout_ms.is_some() { until } else { Instant::now() };
                match run.wait(c, when_until) {
                    Ok((Ev::True, _)) => {}
                    Ok((Ev::Ambiguous(m), v)) => {
                        let mut s = Stop::new(Mark::Failed, format!("when is ambiguous ({} matches)", m.len()));
                        s.detail = item_lines(&v, &m[..m.len().min(8)]);
                        s.shown = m.iter().map(|&i| v.items[i].r).collect();
                        stop = Some((i, s));
                        break;
                    }
                    Ok((Ev::False(_), _)) => {
                        lines[i].skipped = true;
                        lines[i].text.push_str(" (skipped: when false)");
                        step_log.push((i, "skipped", Mark::NotRun, ts.elapsed().as_micros() as u64, Counts::default()));
                        continue;
                    }
                    Err(e) => {
                        stop = Some((i, err_stop(e, Mark::Failed, "")));
                        break;
                    }
                }
            }
            let outcome: Result<(Mark, String), Stop> = match &st.kind {
                Kind::Wait(c) | Kind::Assert(c) => {
                    let wait = matches!(st.kind, Kind::Wait(_));
                    match run.wait(c, until) {
                        Ok((Ev::True, _)) => Ok((Mark::Verified, lines[i].text.clone())),
                        Ok((Ev::Ambiguous(m), v)) => {
                            let mut s = Stop::new(Mark::Failed, format!("ambiguous ({} matches)", m.len()));
                            s.detail = item_lines(&v, &m[..m.len().min(8)]);
                            s.shown = m.iter().map(|&i| v.items[i].r).collect();
                            Err(s)
                        }
                        Ok((Ev::False(why), _)) => Err(Stop::new(
                            Mark::Failed,
                            format!(
                                "{} {} ({why}{})",
                                if wait { "wait timed out:" } else { "assert failed:" },
                                cond_label(c),
                                if wait {
                                    format!(", {} ms", ts.elapsed().as_millis())
                                } else {
                                    String::new()
                                }
                            ),
                        )),
                        Err(e) => Err(err_stop(e, Mark::Failed, "")),
                    }
                }
                Kind::Act {
                    action,
                    subject,
                    value,
                    expect,
                    to,
                } => run.action(
                    i,
                    &plan[i..],
                    *action,
                    subject,
                    value.as_deref(),
                    expect.as_ref(),
                    to.as_deref(),
                    until,
                ),
            };
            let delta = Counts {
                full: run.n.full - n0.full,
                part: run.n.part - n0.part,
                refresh: run.n.refresh - n0.refresh,
            };
            let kind = match &st.kind {
                Kind::Wait(_) => "wait",
                Kind::Assert(_) => "assert",
                Kind::Act { action, .. } => action.name(),
            };
            match outcome {
                Ok((mark, mut text)) => {
                    // Dialogs that opened or closed during the step.
                    let surf1: Vec<(Hwnd, String)> = run.titled_surfaces();
                    let opened: Vec<&String> = surf1.iter().filter(|(w, _)| !surf0.contains(w)).map(|(_, t)| t).collect();
                    let closed = surf0.iter().any(|w| !surf1.iter().any(|(x, _)| x == w));
                    if !text.contains('\u{2192}') && !matches!(st.kind, Kind::Wait(_) | Kind::Assert(_)) {
                        if let Some(t) = opened.iter().find(|t| !t.is_empty()) {
                            let _ = write!(text, " \u{2192} dialog {}", short(t));
                        } else if closed {
                            text.push_str(" \u{2192} dialog closed");
                        }
                    }
                    lines[i].mark = mark;
                    lines[i].text = text;
                    step_log.push((i, kind, mark, ts.elapsed().as_micros() as u64, delta));
                }
                Err(s) => {
                    lines[i].mark = s.mark;
                    step_log.push((i, kind, s.mark, ts.elapsed().as_micros() as u64, delta));
                    stop = Some((i, s));
                    break;
                }
            }
            // A modal dialog that opened during this step and that no later step names.
            if i + 1 < plan.len()
                && let Some((w, title)) = run.unexpected(&plan[i + 1..])
            {
                stop = Some((i + 1, run.unexpected_stop(w, &title)));
                break;
            }
        }
        // One full read for the diff against what the agent saw before the batch.
        let t_final = Instant::now();
        let closed = !win32::is_window(h);
        // A full read made after the last dispatch (a final wait or assert) already shows the end state.
        let reused = !closed && run.fresh.is_some();
        let fin = if closed {
            None
        } else {
            Some(match run.fresh.take() {
                Some(f) => Ok(f),
                None => run.full(),
            })
        };
        let final_us = t_final.elapsed().as_micros() as u64;
        let counts = run.n;
        let took_over = run.took_over;
        let win = run.win;
        let mut body = String::new();
        let mut rev1 = rev0;
        let mut partial = false;
        let mut full_outline = false;
        let mut shown: HashSet<u64> = stop.as_ref().map(|(_, s)| s.shown.iter().copied().collect()).unwrap_or_default();
        match fin {
            None => body.push_str("the window closed\n"),
            Some(Err(e)) => {
                let _ = writeln!(body, "note: final read failed: {e}");
            }
            Some(Ok(f)) => {
                partial = f.partial;
                let cur: Vec<RefLine> = ref_lines(&f.lines, &f.refs);
                let prev = win.last.take();
                win.rev += 1;
                rev1 = win.rev;
                let d = prev.as_ref().map(|p| diff::diff(p, &cur, !f.partial));
                win.last = Some(cur);
                match d {
                    Some(d) if d.len() <= MAX_DIFF_LINES => {
                        let mut marks: Vec<(usize, char)> = d.added.iter().map(|&i| (i, '+')).collect();
                        marks.extend(d.changed.iter().map(|&i| (i, '~')));
                        marks.sort_unstable();
                        for (i, m) in marks {
                            // Lines inside an outline printed above (a dialog) are not repeated.
                            let in_shown = f.lines[i].parent.is_some_and(|p| shown.contains(&f.refs[p]));
                            if !in_shown && shown.insert(f.refs[i]) {
                                let _ = writeln!(body, "{m} e{} {}", f.refs[i], f.lines[i].shown);
                            }
                        }
                        if !d.removed.is_empty() {
                            let refs: Vec<String> = d.removed.iter().map(|r| format!("e{r}")).collect();
                            let _ = writeln!(body, "- {}", refs.join(" "));
                        }
                    }
                    _ => {
                        full_outline = true;
                        let (text, left) = outline::render_refs_capped(&f.lines, &f.refs, outline::RESULT_CAP);
                        body.push_str(&text);
                        if left > 0 {
                            let _ = writeln!(
                                body,
                                "\u{2026} {left} more lines (text and layout); snapshot w{wn} only if you need them"
                            );
                        }
                    }
                }
            }
        }
        // New windows of the process that are not part of the read (not owned by this window).
        let owned = surfaces(h, pid, None);
        let mut new_windows = Vec::new();
        for nh in win32::top_level_windows() {
            if run.before.contains(&nh) || win32::window_pid(nh) != pid || owned.contains(&nh) {
                continue;
            }
            let info = win32::info(nh);
            if !info.visible || info.cloaked || info.tool || info.title_len == 0 {
                continue;
            }
            new_windows.push((nh, info));
        }
        let total = t0.elapsed();
        let done = stop.as_ref().map_or(plan.len(), |(at, _)| *at);
        let head = steps::headline(&lines, stop.as_ref().map(|(at, s)| (*at, s.why.as_str())));
        self.last_outcome = Some(steps::outcome(&lines, stop.as_ref().map(|(at, s)| (*at, s.why.as_str()))));
        let mut out = format!(
            "{head} \u{b7} w{wn} r{rev0}\u{2192}r{rev1} \u{b7} {}ms{}{}\n",
            total.as_millis(),
            if partial { " partial" } else { "" },
            if full_outline { " full" } else { "" }
        );
        out.push_str(&steps::render_lines(&lines));
        if let Some((_, s)) = &stop
            && !s.detail.is_empty()
        {
            out.push_str(&s.detail);
        }
        out.push_str(&body);
        if took_over {
            // What the agent saw may no longer hold: the next act or batch shows the whole window.
            win.last = None;
            let _ = writeln!(out, "note: the user took over w{wn}; it is marked stale");
        }
        for (k, (nh, info)) in new_windows.into_iter().enumerate() {
            let n = session.register(WinId::of(nh));
            let _ = writeln!(
                out,
                "+ w{n} {} {} (new window)",
                quote(&win32::title(nh)),
                win32::app_process(&info)
            );
            // The first new window comes with its controls, so the next step needs no snapshot.
            if k == 0 {
                out.push_str(&crate::act::new_window_outline(worker, session, n));
            }
        }

        let status = head.split(' ').next().unwrap_or("").to_string();
        for (i, kind, mark, us, c) in &step_log {
            self.record(&[
                ("op", V::S("batch_step")),
                ("step", V::U(*i as u64 + 1)),
                ("kind", V::S(kind)),
                ("status", V::S(mark.name())),
                ("us", V::U(*us)),
                ("full_reads", V::U(c.full)),
                ("part_reads", V::U(c.part)),
                ("refreshes", V::U(c.refresh)),
            ]);
        }
        self.record(&[
            ("op", V::S("batch")),
            ("status", V::S(&status)),
            ("steps", V::U(plan.len() as u64)),
            ("done", V::U(done as u64)),
            ("full_reads", V::U(counts.full)),
            ("part_reads", V::U(counts.part)),
            ("refreshes", V::U(counts.refresh)),
            ("final_read_us", V::U(final_us)),
            ("final_read_reused", V::B(reused)),
            ("us", V::U(total.as_micros() as u64)),
        ]);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guessed_items_are_looked_for_in_the_newest_dialog() {
        let it = |ct: i32, parent: Option<usize>, name: &str| Item {
            ct,
            parent,
            name: name.into(),
            enabled: true,
            ..Default::default()
        };
        let v = View {
            items: vec![
                it(WINDOW_CT, None, "Main"),
                it(COMBOBOX_CT, Some(0), "City:"),
                it(WINDOW_CT, Some(0), "Export"),
                it(COMBOBOX_CT, Some(2), "Format:"),
                it(50000, Some(2), "Save"),
            ],
            complete: true,
            partial: false,
        };
        let m = newest_dialog(&v).expect("a dialog");
        assert_eq!(m, vec![false, false, false, true, true]);
        let sel = Selector {
            name: Some("PDF".into()),
            ..Default::default()
        };
        // In the dialog the item's list is Format, not the main window's City.
        assert_eq!(steps::closed_list(&v, &sel, &|i| m[i]), Some(3));
        assert_eq!(steps::closed_list(&v, &sel, &|_| true), None, "two lists: no guess");
        let flat = View {
            items: v.items[..2].to_vec(),
            complete: true,
            partial: false,
        };
        assert!(newest_dialog(&flat).is_none());
    }

    #[test]
    fn r5_9_a_drag_end_falls_back_to_itself_only_when_nothing_above_acts() {
        let n = |ct: i32, id: i32| Node {
            control_type: ct,
            runtime_id: vec![id],
            caps_ok: true,
            ..Default::default()
        };
        // A passive pad in a pane in the window: the pad itself is what a press touches.
        assert!(passive_chain(&[n(50033, 1), n(50033, 2), n(50032, 3)]));
        // A text inside a plain pane inside a button: the button acts above, so no fallback.
        let mut button = n(50000, 6);
        button.has_invoke = true;
        assert!(!passive_chain(&[n(50020, 4), n(50033, 5), button, n(50032, 7)]));
        // An unread node on the way: no fallback.
        let mut unread = n(50033, 8);
        unread.caps_ok = false;
        assert!(!passive_chain(&[n(50033, 1), unread, n(50032, 3)]));
    }

    fn node(ct: i32) -> Node {
        Node {
            control_type: ct,
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn control_characters_in_typed_text_become_keys() {
        // CR-2: a newline in typed text is an Enter press, classified like one; a tab is Tab.
        assert_eq!(
            segments("hi\r\nthere\tx\n").unwrap(),
            vec![
                Seg::Text("hi".into()),
                Seg::Key("enter"),
                Seg::Text("there".into()),
                Seg::Key("tab"),
                Seg::Text("x".into()),
                Seg::Key("enter")
            ]
        );
        assert_eq!(
            segments("a\u{8}\u{1b}").unwrap(),
            vec![Seg::Text("a".into()), Seg::Key("backspace"), Seg::Key("escape")]
        );
        // Other control characters are refused before anything is typed.
        assert!(segments("x\u{3}y").is_err());
        let mut e = node(50004);
        e.has_value = true;
        e.value = Some("old".into());
        assert!(decide(Action::Type, Some("a\u{7}"), &e).is_err());
    }

    #[test]
    fn check_and_uncheck_never_toggle_twice() {
        let mut cb = node(50002);
        cb.has_toggle = true;
        cb.toggle = Some(0);
        assert_eq!(decide(Action::Check, None, &cb), Ok(Pattern::Toggle));
        assert_eq!(decide(Action::Uncheck, None, &cb), Err(ALREADY.into()));
        cb.toggle = Some(1);
        assert_eq!(decide(Action::Check, None, &cb), Err(ALREADY.into()));
        // Indeterminate: one toggle, then the read-back decides.
        cb.toggle = Some(2);
        assert_eq!(decide(Action::Uncheck, None, &cb), Ok(Pattern::Toggle));
        assert!(decide(Action::Check, None, &node(50000)).is_err());
    }

    #[test]
    fn scroll_uses_scroll_patterns_only() {
        let mut li = node(50007);
        assert!(decide(Action::Scroll(None), None, &li).is_err());
        li.has_scroll_item = true;
        assert_eq!(decide(Action::Scroll(None), None, &li), Ok(Pattern::ScrollIntoView));
        let mut list = node(50008);
        list.has_scroll = true;
        assert_eq!(
            decide(Action::Scroll(Some(crate::sys::uia::ScrollDir::Down)), None, &list),
            Ok(Pattern::Scroll(crate::sys::uia::ScrollDir::Down))
        );
    }

    #[test]
    fn select_on_a_value_combo_sets_it() {
        let mut c = node(50003);
        c.has_value = true;
        c.value = Some("PNG".into());
        assert_eq!(decide(Action::Select, Some("PDF"), &c), Ok(Pattern::SetValue("PDF".into())));
        assert!(decide(Action::Select, None, &c).is_err());
        c.value = Some("PDF".into());
        assert_eq!(decide(Action::Select, Some("PDF"), &c), Err(ALREADY.into()));
    }

    #[test]
    fn set_and_expand() {
        let mut e = node(50004);
        e.has_value = true;
        assert_eq!(decide(Action::Set, Some("x"), &e), Ok(Pattern::SetValue("x".into())));
        let mut c = node(50003);
        c.has_expand = true;
        c.expand = Some(1);
        assert_eq!(decide(Action::Expand, None, &c), Err(ALREADY.into()));
        assert_eq!(decide(Action::Collapse, None, &c), Ok(Pattern::Collapse));
    }

    #[test]
    fn typing_into_a_focused_empty_field_goes_at_the_caret() {
        let mut e = node(50004);
        e.has_value = true;
        e.value = Some(String::new());
        assert_eq!(decide(Action::Type, Some("hello"), &e), Ok(Pattern::SetValue("hello".into())));
        // Dictation: the field has focus, so the caret ends after the text and the next phrase follows.
        e.focused = true;
        assert_eq!(decide(Action::Type, Some("hello"), &e), Ok(Pattern::Focus));
    }
}
