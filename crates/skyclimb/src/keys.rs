//! Keyboard and fallback mouse for `act` and `batch`, through skyclimb-input's guarded injector.
//!
//! Every send names its target: the top-level window that must be in the foreground and, for keys, the
//! control that must hold keyboard focus. The input crate checks that before every chunk, together with
//! the stop flag and integrity levels. The engine classifies a step for approval before it gets
//! here; the policy below is a second line: skyclimb's own control chords never go out, and at the
//! stricter approval levels neither do chords that act outside the window.
//!
//! Keys also carry a check of what will receive them: before every chunk of typing and every key
//! press, the element with keyboard focus must be the one the step was classified on; before a
//! fallback mouse click, and before a drag presses and releases the button, the element under the
//! point must be the one the step resolved. These checks run on a small UI Automation thread of
//! this process with a short time limit. In bypass (the default) they only make sure the input
//! lands where the step meant: the user's activity is not a refusal (a drag the user is doing is
//! waited out for a moment), keys may go into a password field, and a click may land on a control
//! that does nothing of its own (a document page, a picture).

use std::time::{Duration, Instant};

use skyclimb_input::{
    Action, Button, Consequence, DragOptions, Injector, Outcome, Point, RefuseReason, Status, StopSignal, TakeoverMonitor, Target,
    TypeOptions, Verdict,
};

use crate::outline::Key;
use crate::sys::uia::{Node, Worker};
use crate::sys::win32::{self, Hwnd};
use skyclimb_input::injector::{FocusCheck, PointCheck};
use std::sync::Mutex;

/// How a mouse click goes down. Only a left single click has a pattern equivalent; a double click
/// and a right click (a context menu) are always mouse input on the click's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickHow {
    Single,
    Double,
    Right,
}

impl ClickHow {
    /// The click step's `value`: none for a plain click, `double` or `right`.
    pub fn parse(value: Option<&str>) -> Result<ClickHow, String> {
        match value.map(str::trim) {
            None | Some("") => Ok(ClickHow::Single),
            Some("double") => Ok(ClickHow::Double),
            Some("right") => Ok(ClickHow::Right),
            Some(v) => Err(format!("bad click value {v:?}: none, \"double\" or \"right\"")),
        }
    }
}

/// Time limit of one focus or hit-test check.
const CHECK_LIMIT: Duration = Duration::from_millis(400);

/// The UIA thread for input checks, started on first use and replaced after a timeout.
static CHECKER: Mutex<Option<Worker>> = Mutex::new(None);

fn with_checker<R: Send + 'static>(f: impl FnOnce(&crate::sys::uia::Uia) -> R + Send + 'static) -> Result<R, String> {
    with_checker_for(CHECK_LIMIT, f)
}

/// `with_checker` with its own time limit (a selection read may take longer than a focus check).
pub(crate) fn with_checker_for<R: Send + 'static>(
    limit: Duration,
    f: impl FnOnce(&crate::sys::uia::Uia) -> R + Send + 'static,
) -> Result<R, String> {
    let w = {
        let mut g = CHECKER.lock().map_err(|_| "input check unavailable".to_string())?;
        if g.is_none() {
            *g = Some(Worker::spawn(300, 300)?);
        }
        g.clone().ok_or("input check unavailable")?
    };
    match w.run(limit, f) {
        Ok(r) => Ok(r),
        Err(_) => {
            if let Ok(mut g) = CHECKER.lock() {
                *g = None;
            }
            Err("UI Automation did not say where input would land in time".into())
        }
    }
}

/// Whether keys may go to the element with focus (`focused`, None when it cannot be found): it
/// must be exactly `want` and never a password field. With no `want` only the password rule applies,
/// but focus must still be known.
#[cfg(test)]
pub fn focus_ok(focused: Option<&Node>, want: Option<&Key>) -> Result<(), String> {
    focus_ok_in(focused, want, false)
}

/// `focus_ok`; `bypass`: a password field may take keys (the user asked for it; nothing is read
/// back), an element that could not be fully read is fine when it is the one decided on, and keys
/// sent to the window as a whole go out even when UI Automation shows no focused element.
pub fn focus_ok_in(focused: Option<&Node>, want: Option<&Key>, bypass: bool) -> Result<(), String> {
    if bypass {
        return match (focused, want) {
            (Some(n), Some(k)) if (n.runtime_id.clone(), n.control_type) == *k => Ok(()),
            (Some(_), Some(_)) => Err(format!(
                "keyboard focus moved to another element; nothing more was sent; {NEXT_ROUTE}"
            )),
            (None, Some(_)) => Err(format!("keyboard focus left the element; nothing more was sent; {NEXT_ROUTE}")),
            (_, None) => Ok(()),
        };
    }
    match (focused, want) {
        (Some(n), _) if n.password => Err("keyboard focus is on a password field; skyclimb never types there".into()),
        // R4-6: a focused element whose role, name or capabilities could not be read is not known
        // to be the one decided on.
        (Some(n), _) if !n.caps_ok || n.props_failed => {
            Err("the focused element could not be fully read (role, name or capabilities); nothing more was sent".into())
        }
        (Some(n), Some(k)) if (n.runtime_id.clone(), n.control_type) == *k => Ok(()),
        (Some(_), Some(_)) => Err("keyboard focus moved to another element; nothing more was sent".into()),
        (Some(_), None) => Ok(()),
        (None, _) => Err("keyboard focus is not on an element of the window skyclimb can see; nothing more was sent".into()),
    }
}

/// R5-1: what keys were decided on besides the element's identity, checked again right before each
/// send. For a press, its name and the properties that decide what a key does there; for typing,
/// only the properties that established that it takes text (a name may follow the text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sig {
    name: Option<String>,
    /// Value pattern, IsReadOnly, Text pattern, keyboard focusable.
    edit: (bool, Option<bool>, bool, bool),
    /// Invoke, Toggle, SelectionItem, ExpandCollapse; None for typing.
    acts: Option<[bool; 4]>,
}

impl Sig {
    /// For a key press on `n`.
    pub fn press(n: &Node) -> Sig {
        Sig {
            name: Some(n.name.clone()),
            edit: (n.has_value, n.read_only, n.has_text, n.focusable),
            acts: Some([n.has_invoke, n.has_toggle, n.has_selection_item, n.has_expand]),
        }
    }

    /// For typing into `n`.
    pub fn typing(n: &Node) -> Sig {
        Sig {
            name: None,
            edit: (n.has_value, n.read_only, n.has_text, n.focusable),
            acts: None,
        }
    }

    /// Why `n` is no longer what the keys were decided on, if it is not.
    pub fn differs(&self, n: &Node) -> Option<String> {
        let now = if self.acts.is_some() { Sig::press(n) } else { Sig::typing(n) };
        if self.name.is_some() && now.name != self.name {
            return Some("the focused element's name changed after the keys were decided on; nothing more was sent".into());
        }
        if now.edit != self.edit {
            return Some("the focused element no longer says what made it take text; nothing more was sent".into());
        }
        if now.acts != self.acts {
            return Some("what the focused element does changed after the keys were decided on; nothing more was sent".into());
        }
        None
    }
}

/// `focus_ok`, and with `sig` the element must still be what the keys were decided on.
#[cfg(test)]
pub fn focus_ok_sig(focused: Option<&Node>, want: Option<&Key>, sig: Option<&Sig>) -> Result<(), String> {
    focus_ok_sig_in(focused, want, sig, false)
}

/// `focus_ok_sig`; in bypass only where the keys land counts, not whether the element was renamed
/// or changed its patterns meanwhile (an app that renames a field on focus is not an attack there).
pub fn focus_ok_sig_in(focused: Option<&Node>, want: Option<&Key>, sig: Option<&Sig>, bypass: bool) -> Result<(), String> {
    focus_ok_in(focused, want, bypass)?;
    match (focused, sig) {
        (Some(n), Some(s)) if !bypass => s.differs(n).map_or(Ok(()), Err),
        _ => Ok(()),
    }
}

/// The focused element of `main` must be `want` exactly, checked before every chunk of keys (and,
/// at the stricter levels, never a password field; not knowing where focus is refuses). With `sig`
/// (R5-1) it must also still be what the keys were decided on, except in bypass.
pub fn focus_check(main: Hwnd, want: Option<Key>, sig: Option<Sig>) -> FocusCheck {
    let bypass = bypass_on();
    Box::new(move || {
        let n = with_checker(move |u| u.focused(main))?;
        focus_ok_sig_in(n.as_ref(), want.as_ref(), sig.as_ref(), bypass)
    })
}

/// Image and Text: the only parts a fallback click may land on for its owner (R3-4). Scroll bars,
/// thumbs, title bars and separators act on their own or move the window.
const INERT_ROLES: &[i32] = &[50006, 50020];

/// A part of a control that does nothing of its own: a text or image with no pattern that acts, no
/// keyboard focus of its own, and capability reads that all succeeded (unknown is not inert).
fn inert(n: &Node) -> bool {
    INERT_ROLES.contains(&n.control_type)
        && n.caps_ok
        && !n.has_invoke
        && !n.has_toggle
        && !n.has_selection_item
        && !n.has_value
        && !n.has_expand
        && !n.focusable
}

/// Roles that act when clicked even without a pattern saying so: button, menu item, link, list
/// item, tab item.
const ACTION_ROLES: &[i32] = &[50000, 50011, 50005, 50007, 50019];

/// A control that acts on its own when clicked: a pattern that acts, or an acting role.
pub fn actionable(n: &Node) -> bool {
    n.has_invoke || n.has_toggle || n.has_selection_item || n.has_expand || n.has_value || ACTION_ROLES.contains(&n.control_type)
}

/// R3-4: the control a fallback click on `chain[0]` really operates: the element itself when it acts,
/// else the nearest acting ancestor with only text or image parts between, stopping at a window.
/// Every element on the way needs a RuntimeId and capability reads that succeeded. The index into
/// `chain` (the element, then its ancestors), or why there is no such owner.
pub fn click_owner(chain: &[Node]) -> Result<usize, String> {
    for (i, n) in chain.iter().enumerate() {
        if n.runtime_id.is_empty() || !n.caps_ok || n.props_failed {
            return Err("what the click would operate cannot be read (no RuntimeId, or a failed role, name or capability read)".into());
        }
        if n.control_type == 50032 {
            break;
        }
        if actionable(n) {
            return Ok(i);
        }
        if i > 0 && !inert(n) {
            break;
        }
        if i == 0 && !inert(n) {
            return Err("the element does nothing of its own and is not a text or image part of a control".into());
        }
    }
    Err("no control that the click would operate was found above the element".into())
}

/// `click_owner`; in bypass a click that finds no acting owner operates the element itself (a
/// click into a document page to place the caret, a right click on a picture for its menu).
pub fn click_owner_in(chain: &[Node], bypass: bool) -> Result<usize, String> {
    match click_owner(chain) {
        Err(_) if bypass && !chain.is_empty() => Ok(0),
        r => r,
    }
}

/// Whether a click at a point hits `want`: `chain` is the element under the point, then its
/// ancestors. The hit element must be `want`, or sit inside it with only inert parts between;
/// anything that acts on its own (a button inside a list item) is a different target.
/// R6-2: what was classified and approved about a control a mouse press operates: its identity,
/// name, role, password flag and the patterns that make it act. The point check refuses when the
/// element under the pointer has the same identity but any of these changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointSig {
    pub key: Key,
    pub name: String,
    pub password: bool,
    pub acts: [bool; 5],
}

impl PointSig {
    pub fn of(n: &Node) -> PointSig {
        PointSig {
            key: (n.runtime_id.clone(), n.control_type),
            name: n.name.clone(),
            password: n.password,
            acts: [n.has_invoke, n.has_toggle, n.has_selection_item, n.has_expand, n.has_value],
        }
    }
}

#[cfg(test)]
pub fn hit_ok(chain: &[Node], want: &PointSig) -> Result<(), String> {
    hit_ok_in(chain, want, false)
}

/// `hit_ok`; in bypass the point only has to be on the element or anywhere inside it.
pub fn hit_ok_in(chain: &[Node], want: &PointSig, bypass: bool) -> Result<(), String> {
    let is = |n: &Node| (n.runtime_id.clone(), n.control_type) == want.key;
    if bypass {
        return match chain.iter().position(is) {
            Some(_) => Ok(()),
            None => Err(format!(
                "the element under the pointer is not the one the step resolved (something covers it, or it moved); nothing was clicked; {NEXT_ROUTE}"
            )),
        };
    }
    match chain.iter().position(is) {
        // R4-6: a direct hit needs its capabilities read too.
        Some(i) if !chain[i].caps_ok || chain[i].props_failed => {
            Err("the element under the pointer could not be fully read (role, name or capabilities); nothing was clicked".into())
        }
        Some(i) if PointSig::of(&chain[i]) != *want => Err(
            "the element under the pointer changed (name, password state or what it does) since it was checked; nothing was clicked".into(),
        ),
        Some(0) => Ok(()),
        Some(i) if chain[..i].iter().all(inert) => Ok(()),
        Some(_) => Err("the point is on another control inside the element; nothing was clicked (ambiguous target)".into()),
        None => Err("the element under the pointer is not the one the step resolved; nothing was clicked".into()),
    }
}

/// The element under the point must be `src` (or an inert part of it) before a button goes down,
/// and `dst` (or an inert part) before a drag releases it.
pub fn point_check(src: PointSig, dst: Option<PointSig>) -> PointCheck {
    let bypass = bypass_on();
    Box::new(move |p: Point, destination: bool| {
        let want = if destination { dst.clone() } else { Some(src.clone()) };
        let Some(want) = want else { return Ok(()) };
        let me = std::process::id();
        let at = with_checker(move |u| u.element_at(p.x, p.y, me, 0))??;
        hit_ok_in(&at.chain, &want, bypass).map_err(|e| if destination { e.replace("element", "drop target") } else { e })
    })
}

/// Bypass ("Never ask", the default) is on: set with `bypass_extras` whenever the level changes.
/// The reflex runtime's own injector, built the way `Keys::new` builds the engine's: the same stop
/// signal, policy and takeover monitor (and so the same own-window guard). No pointer restore: a
/// program that moves the pointer means it.
pub fn reflex_injector(stop: StopSignal, monitor: Option<&TakeoverMonitor>) -> Injector {
    let mut inj = Injector::live();
    inj.set_stop(stop).set_policy(policy()).set_restore_pointer(false);
    if let Some(m) = monitor {
        inj.attach(m);
    }
    inj
}

pub fn bypass_on() -> bool {
    BYPASS.load(std::sync::atomic::Ordering::Relaxed)
}

/// What a failure tells the model to do next, so it retries by itself instead of asking the user.
pub const NEXT_ROUTE: &str = "try another route yourself (a keyboard shortcut, the app's menu or a right click for its context menu, or a click at the point on a fresh picture: snapshot image, then act on cN with ref \"x,y\") before asking the user";

/// Why Windows drops input to an elevated app, and what lifts it.
pub const ELEVATED: &str = "Windows blocks input to this app because it runs as administrator and skyclimb does not; starting skyclimb as administrator lifts this";

/// How long a send waits for the user to let go of a mouse button or modifier before it goes ahead
/// (bypass) or reports it (the stricter levels).
pub const BUSY_WAIT: Duration = Duration::from_millis(1500);

/// Bypass's one takeover pause: while the user holds a mouse button (dragging something), wait up
/// to `BUSY_WAIT` for the release, then go ahead. Never a refusal; a stop ends the wait. Returns
/// how long it waited.
pub fn user_busy_wait(stop: &StopSignal) -> Duration {
    busy_wait_with(stop, BUSY_WAIT, || !skyclimb_input::sys::buttons_down().is_empty())
}

/// `user_busy_wait` with the button test given (unit tests).
fn busy_wait_with(stop: &StopSignal, limit: Duration, mut held: impl FnMut() -> bool) -> Duration {
    let t0 = Instant::now();
    while held() && t0.elapsed() < limit && !stop.is_set() {
        std::thread::sleep(Duration::from_millis(25));
    }
    t0.elapsed()
}

/// With `--paste-typing on`, text longer than this goes through the clipboard (saved and restored
/// around the paste). Off by default: clipboard managers and other programs can read it meanwhile.
pub const CLIPBOARD_CHARS: usize = 200;

/// `--drag on` (R4-1): drag is off by default.
pub static DRAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The refusal of a drag while it is off.
pub const DRAG_OFF: &str = "refused: drag is off (the user can start the engine with --drag on); nothing was sent";

/// `--paste-typing on`.
pub static PASTE_TYPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The user's own drag and paste-typing choices (the command line's, then the settings
/// window's), kept apart from bypass, so leaving bypass ("ask me again") puts them back.
static OWN_DRAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OWN_PASTE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OWN_INIT: std::sync::Once = std::sync::Once::new();
static BYPASS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn own_init() {
    use std::sync::atomic::Ordering::Relaxed;
    OWN_INIT.call_once(|| {
        OWN_DRAG.store(DRAG.load(Relaxed), Relaxed);
        OWN_PASTE.store(PASTE_TYPING.load(Relaxed), Relaxed);
    });
}

fn extras_apply() {
    use std::sync::atomic::Ordering::Relaxed;
    let (drag, paste) = extras_for(BYPASS.load(Relaxed), (OWN_DRAG.load(Relaxed), OWN_PASTE.load(Relaxed)));
    DRAG.store(drag, Relaxed);
    PASTE_TYPING.store(paste, Relaxed);
}

/// Bypass turns drag and paste typing on; leaving it restores the user's own values.
pub fn bypass_extras(on: bool) {
    own_init();
    BYPASS.store(on, std::sync::atomic::Ordering::Relaxed);
    extras_apply();
}

/// The settings window turned drag or paste typing on or off while the engine runs.
pub fn set_own(drag: Option<bool>, paste: Option<bool>) {
    use std::sync::atomic::Ordering::Relaxed;
    own_init();
    if let Some(d) = drag {
        OWN_DRAG.store(d, Relaxed);
    }
    if let Some(p) = paste {
        OWN_PASTE.store(p, Relaxed);
    }
    extras_apply();
}

/// Drag and paste typing while bypass is `on`, given the command line's own values.
fn extras_for(on: bool, own: (bool, bool)) -> (bool, bool) {
    (on || own.0, on || own.1)
}

#[cfg(test)]
mod bypass_tests {
    use super::extras_for;

    #[test]
    fn leaving_bypass_restores_drag_and_paste_typing() {
        // Off on the command line: bypass turns both on, "ask me again" turns both off.
        assert_eq!(extras_for(true, (false, false)), (true, true));
        assert_eq!(extras_for(false, (false, false)), (false, false));
        // Turned on by the user's own flags: they stay on after bypass ends.
        assert_eq!(extras_for(false, (true, false)), (true, false));
        assert_eq!(extras_for(false, (false, true)), (false, true));
    }
}

pub struct Keys {
    inj: Injector,
    /// The stop generation of the running operation (`Engine::begin`): every send is pinned to it,
    /// so a stop and a resume between two sends of one operation end the operation.
    generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// How one send ended, in the engine's terms.
#[derive(Debug, PartialEq, Eq)]
pub enum Sent {
    /// Everything went out.
    Done(Option<String>),
    /// Nothing went out.
    Refused(String),
    /// Some went out before a check refused the rest, or a stop came part way.
    Partial(String),
    Stopped {
        sent: usize,
        total: usize,
    },
}

pub fn reason(r: &RefuseReason) -> String {
    match r {
        RefuseReason::SecureDesktop => "the input desktop is not ours (locked session, UAC or sign-in screen)".into(),
        RefuseReason::NoForeground => "no foreground window".into(),
        RefuseReason::WrongForeground { .. } => "the target window is not in the foreground".into(),
        RefuseReason::WrongFocus { .. } => "keyboard focus is not on the target control".into(),
        RefuseReason::PointNotOnTarget { .. } => "another window covers the point".into(),
        RefuseReason::PointOffScreen { x, y } => format!("point {x},{y} is off screen"),
        RefuseReason::UserActive { kind, ms_ago } => format!("the user is active ({kind:?} {ms_ago} ms ago)").to_lowercase(),
        RefuseReason::HigherIntegrity { .. } => ELEVATED.into(),
        RefuseReason::UnknownIntegrity => {
            "the app's integrity level cannot be read (it may run as administrator or be protected); if it runs as administrator, starting skyclimb as administrator lifts this".into()
        }
        RefuseReason::ModifiersDown { .. } => "the user is holding a modifier key; try the step again in a moment".into(),
        RefuseReason::Policy { message } => message.clone(),
        RefuseReason::Blocked { error, .. } if error.contains("UIPI") => format!("input blocked: {error}. {ELEVATED}"),
        RefuseReason::Blocked { error, .. } => format!("input blocked: {error}"),
        RefuseReason::Invalid { message } => message.clone(),
        RefuseReason::Clipboard { message } => format!("clipboard: {message}"),
    }
}

fn sent(o: Outcome) -> Sent {
    match o.status {
        Status::Done => Sent::Done(o.note),
        Status::Refused(r) => Sent::Refused(reason(&r)),
        Status::Partial { sent, total, reason: r } => Sent::Partial(format!("{sent} of {total} sent, then {}", reason(&r))),
        Status::Stopped => Sent::Stopped {
            sent: o.sent,
            total: o.total,
        },
    }
}

/// The second line's decision for one chord: skyclimb's own control chords never go out; chords
/// that act outside the window go out only in bypass. Paste always may (the classifier asks first
/// where the level says so).
pub fn policy_verdict(c: Option<Consequence>, bypass: bool) -> Verdict {
    match c {
        Some(Consequence::SkyclimbControl) => Verdict::Deny("skyclimb's own control chords are never sent".into()),
        Some(c @ (Consequence::Shell | Consequence::SwitchesWindow | Consequence::LocksSession)) if !bypass => {
            Verdict::Deny(format!("{c:?} chords are not sent at this approval level").to_lowercase())
        }
        _ => Verdict::Allow,
    }
}

/// A second line behind the engine's classifier, read at every send (the level can change).
fn policy() -> skyclimb_input::injector::Policy {
    Box::new(|a: &Action| policy_verdict(a.consequence(), bypass_on()))
}

/// Why a window may not be brought forward by the engine at all: skyclimb's own interface (the
/// fence), and at the stricter levels a process at a higher integrity level (elevated), where input
/// would be dropped anyway. In bypass an elevated window comes forward (Windows allows that), and
/// its input or pattern calls say plainly if Windows blocks them.
pub fn activation_refusal(target: Hwnd) -> Option<String> {
    if win32::is_own_ui_window(target) {
        return Some("that is one of skyclimb's own windows".into());
    }
    if bypass_on() {
        return None;
    }
    let pid = win32::window_pid(target);
    match skyclimb_input::sys::process_integrity(pid) {
        Some(t) if t > skyclimb_input::sys::own_integrity() => Some(ELEVATED.into()),
        None if pid != 0 => Some(
            "the app's integrity level cannot be read (it may run as administrator or be protected); if it runs as administrator, starting skyclimb as administrator lifts this".into(),
        ),
        _ => None,
    }
}

impl Keys {
    /// Make `want` (or one of `also`) the foreground window and check it (see
    /// `skyclimb_winops::activate`): a plain request first, then one benign input event through
    /// this guarded injector (a zero mouse move, refused while the user is using the mouse or
    /// keyboard, on the secure desktop or after a stop), then thread input attachment. Returns the
    /// foreground window and how it got there.
    pub fn foreground(&mut self, want: Hwnd, also: &[Hwnd]) -> Result<(Hwnd, skyclimb_winops::Via), String> {
        self.bring_forward(want, also).map(|f| (f.hwnd, f.via))
    }

    /// `foreground` with the placement saved before it (for `desk undo`) and its time.
    pub fn bring_forward(&mut self, want: Hwnd, also: &[Hwnd]) -> Result<Front, String> {
        let t0 = std::time::Instant::now();
        let ok = |fg: Hwnd| fg == want || also.contains(&fg);
        let fg = win32::foreground();
        if ok(fg) {
            return Ok(Front {
                hwnd: fg,
                via: skyclimb_winops::Via::Already,
                saved: Vec::new(),
                us: t0.elapsed().as_micros() as u64,
            });
        }
        if win32::session_locked() {
            return Err("the session is locked: no window can come to the foreground".into());
        }
        // A window that a modal dialog has disabled cannot take input; its enabled owned surface (the
        // dialog) is what comes forward, as a click on the owner would do.
        let target = if win32::is_enabled(want) {
            want
        } else {
            also.iter()
                .copied()
                .find(|&w| win32::is_enabled(w) && win32::owner(w) == want)
                .unwrap_or(want)
        };
        if let Some(why) = activation_refusal(target) {
            return Err(format!("not brought forward: {why}"));
        }
        let g = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        self.inj.pin_generation(Some(g));
        let inj = &mut self.inj;
        let mut nudge = || -> Result<(), String> {
            let o = inj.nudge();
            match o.status {
                Status::Done => Ok(()),
                Status::Stopped => Err(skyclimb_winops::STOPPED.into()),
                Status::Refused(r) | Status::Partial { reason: r, .. } => Err(reason(&r)),
            }
        };
        let r = skyclimb_winops::activate(target, &mut nudge);
        let fg = win32::foreground();
        if ok(fg) {
            return Ok(Front {
                hwnd: fg,
                via: r.value.unwrap_or(skyclimb_winops::Via::Plain),
                saved: r.saved,
                us: t0.elapsed().as_micros() as u64,
            });
        }
        Err(match r.status {
            skyclimb_winops::Status::Refused(e) => format!("Windows refused to bring the window forward ({e})"),
            _ => "Windows refused to bring the window forward".into(),
        })
    }
}

/// A window brought to the foreground: which one, how, the placement before it and the time it took.
pub struct Front {
    pub hwnd: Hwnd,
    pub via: skyclimb_winops::Via,
    pub saved: Vec<skyclimb_winops::Saved>,
    pub us: u64,
}

/// Words for how a window came forward, for replies and logs.
pub fn via_name(v: skyclimb_winops::Via) -> &'static str {
    match v {
        skyclimb_winops::Via::Already => "already in front",
        skyclimb_winops::Via::Plain => "granted",
        skyclimb_winops::Via::Input => "granted after one input event",
        skyclimb_winops::Via::Attach => "granted with input attached",
    }
}

impl Keys {
    pub fn new(stop: StopSignal, generation: std::sync::Arc<std::sync::atomic::AtomicU64>, monitor: Option<&TakeoverMonitor>) -> Keys {
        let mut inj = Injector::live();
        inj.set_stop(stop).set_policy(policy()).set_restore_pointer(true);
        if let Some(m) = monitor {
            inj.attach(m);
        }
        Keys { inj, generation }
    }

    /// Locked session, or the operation's generation for the send. Also sets the input guard for the
    /// level now: in bypass the user's recent activity is no refusal (a drag the user is doing is
    /// waited out first, `user_busy_wait`) and an app whose integrity level cannot be read is tried.
    fn locked(&mut self) -> Option<Sent> {
        let g = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        self.inj.pin_generation(Some(g));
        let bypass = bypass_on();
        let defaults = skyclimb_input::guard::GuardConfig::default();
        let guard = self.inj.guard_mut();
        guard.quiet_ms = if bypass { 0 } else { defaults.quiet_ms };
        guard.allow_unknown_integrity = bypass || defaults.allow_unknown_integrity;
        if bypass {
            user_busy_wait(&self.inj.stop_signal());
        }
        win32::session_locked().then(|| Sent::Refused("the session is locked: synthetic input is impossible".into()))
    }

    /// Runs one send; in bypass, a send the input layer held back because the user was holding a
    /// key or button is tried again for a moment instead of failing at once.
    fn send(&mut self, mut f: impl FnMut(&mut Injector) -> Outcome) -> Sent {
        let t0 = Instant::now();
        loop {
            let o = f(&mut self.inj);
            let busy = matches!(
                &o.status,
                Status::Refused(RefuseReason::ModifiersDown { .. } | RefuseReason::UserActive { .. })
            );
            if busy && bypass_on() && t0.elapsed() < BUSY_WAIT && !self.inj.stop_signal().is_set() {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            return sent(o);
        }
    }

    /// Types `text` into `control` of `window`, checking before every chunk that `check` passes.
    /// Long text is pasted through the clipboard (skyclimb's own text, never the user's).
    pub fn type_text(&mut self, window: Hwnd, control: Hwnd, text: &str, check: FocusCheck) -> Sent {
        if let Some(s) = self.locked() {
            return s;
        }
        self.inj.set_target(Target::Focus { window, control });
        self.inj.set_focus_check(Some(check));
        let opts = TypeOptions {
            via_clipboard: PASTE_TYPING.load(std::sync::atomic::Ordering::Relaxed) && text.chars().count() > CLIPBOARD_CHARS,
            ..TypeOptions::default()
        };
        let r = self.send(|inj| inj.type_text(text, &opts));
        self.inj.set_focus_check(None);
        r
    }

    pub fn press(&mut self, window: Hwnd, control: Option<Hwnd>, chord: &str, check: FocusCheck) -> Sent {
        if let Some(s) = self.locked() {
            return s;
        }
        self.inj.set_target(match control {
            Some(control) => Target::Focus { window, control },
            None => Target::Window(window),
        });
        self.inj.set_focus_check(Some(check));
        let r = self.send(|inj| inj.press(chord));
        self.inj.set_focus_check(None);
        r
    }

    /// A left click, a double click or a right click (`how`), with `check` before the button goes down.
    pub fn click(&mut self, window: Hwnd, at: (i32, i32), how: ClickHow, check: PointCheck) -> Sent {
        if let Some(s) = self.locked() {
            return s;
        }
        self.inj.set_target(Target::Window(window));
        self.inj.set_point_check(Some(check));
        let (button, count) = match how {
            ClickHow::Single => (Button::Left, 1),
            ClickHow::Double => (Button::Left, 2),
            ClickHow::Right => (Button::Right, 1),
        };
        let r = self.send(|inj| inj.click(Point::new(at.0, at.1), button, count));
        self.inj.set_point_check(None);
        r
    }

    /// `source`: the source owner's rectangle; an aborted drag lets go outside it (R4-14).
    pub fn drag(&mut self, window: Hwnd, from: (i32, i32), to: (i32, i32), source: [i32; 4], check: PointCheck) -> Sent {
        if let Some(s) = self.locked() {
            return s;
        }
        self.inj.set_target(Target::Window(window));
        self.inj.set_point_check(Some(check));
        let opts = DragOptions {
            min_distance: win32::drag_threshold(),
            source: Some((source[0], source[1], source[2], source[3])),
            ..DragOptions::default()
        };
        let r = self.send(|inj| inj.drag(Point::new(from.0, from.1), Point::new(to.0, to.1), &opts));
        self.inj.set_point_check(None);
        r
    }

    /// Sends a key plan (`keyplan`) to the focused control, each key behind `check` like a press.
    /// Waits run on the high-resolution timer in slices that watch the stop. Every key still down at
    /// the end, a stop or a refusal is let go.
    pub fn plan(&mut self, window: Hwnd, control: Option<Hwnd>, steps: &[crate::keyplan::KStep], check: FocusCheck) -> Sent {
        use crate::keyplan::KStep;
        if let Some(s) = self.locked() {
            return s;
        }
        self.inj.set_target(match control {
            Some(control) => Target::Focus { window, control },
            None => Target::Window(window),
        });
        self.inj.set_focus_check(Some(check));
        let stop = self.inj.stop_signal();
        let mut timer = skyclimb_input::sys::timer::HiResTimer::new();
        let mut held: Vec<String> = Vec::new();
        let total = steps.len();
        let mut result = Sent::Done(None);
        for (i, s) in steps.iter().enumerate() {
            if stop.is_set() {
                result = Sent::Stopped { sent: i, total };
                break;
            }
            let o = match s {
                KStep::Wait(ms) => {
                    let end = Instant::now() + Duration::from_millis(*ms);
                    while Instant::now() < end && !stop.is_set() {
                        timer.wait_until((Instant::now() + Duration::from_millis(10)).min(end));
                    }
                    continue;
                }
                KStep::Press(c) if i == 0 => self.first(|inj| inj.press(c)),
                KStep::Press(c) => self.inj.press(c),
                KStep::Down(c) => {
                    let o = if i == 0 { self.first(|inj| inj.hold(c)) } else { self.inj.hold(c) };
                    if matches!(o.status, Status::Done) {
                        held.push(c.clone());
                    }
                    o
                }
                KStep::Up(c) => {
                    held.retain(|h| h != c);
                    self.inj.release(c)
                }
                KStep::Type(t) => {
                    let opts = TypeOptions::default();
                    if i == 0 {
                        self.first(|inj| inj.type_text(t, &opts))
                    } else {
                        self.inj.type_text(t, &opts)
                    }
                }
            };
            match sent(o) {
                Sent::Done(_) => {}
                Sent::Refused(r) if i > 0 => {
                    result = Sent::Partial(format!("{i} of {total} steps sent, then {r}"));
                    break;
                }
                Sent::Stopped { .. } => {
                    result = Sent::Stopped { sent: i, total };
                    break;
                }
                other => {
                    result = other;
                    break;
                }
            }
        }
        for c in held.iter().rev() {
            let _ = self.inj.release(c);
        }
        self.inj.set_focus_check(None);
        result
    }

    /// The first send of a sequence: waited out like `send` while the user is busy in bypass.
    fn first(&mut self, mut f: impl FnMut(&mut Injector) -> Outcome) -> Outcome {
        let t0 = Instant::now();
        loop {
            let o = f(&mut self.inj);
            let busy = matches!(
                &o.status,
                Status::Refused(RefuseReason::ModifiersDown { .. } | RefuseReason::UserActive { .. })
            );
            if busy && bypass_on() && t0.elapsed() < BUSY_WAIT && !self.inj.stop_signal().is_set() {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            return o;
        }
    }

    /// Draws a timed pointer path in `window` with the button held (a gesture on a picture), through
    /// the engine's one injector: same stop, pinned generation, policy, takeover monitor and guard.
    /// `check` runs at the press. Err: refused before anything was sent.
    pub fn gesture(&mut self, window: Hwnd, spec: &skyclimb_input::GestureSpec, check: PointCheck) -> Result<Outcome, Sent> {
        if let Some(s) = self.locked() {
            return Err(s);
        }
        self.inj.set_target(Target::Window(window));
        self.inj.set_point_check(Some(check));
        let t0 = Instant::now();
        let o = loop {
            let o = self.inj.gesture(spec);
            let busy = matches!(
                &o.status,
                Status::Refused(RefuseReason::ModifiersDown { .. } | RefuseReason::UserActive { .. })
            );
            if busy && bypass_on() && t0.elapsed() < BUSY_WAIT && !self.inj.stop_signal().is_set() {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            break o;
        };
        self.inj.set_point_check(None);
        Ok(o)
    }

    /// Release anything still held (after a stop).
    pub fn release_all(&mut self) -> usize {
        self.inj.release_all()
    }
}

/// Centre of a UIA rect (left, top, right, bottom).
pub fn center(r: [i32; 4]) -> Option<(i32, i32)> {
    (r[2] > r[0] && r[3] > r[1]).then(|| ((r[0] + r[2]) / 2, (r[1] + r[3]) / 2))
}

/// Polls `f` until it returns Some or `limit` passes.
pub fn poll<T>(limit: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let t = Instant::now();
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if t.elapsed() >= limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(ct: i32, id: i32) -> Node {
        Node {
            control_type: ct,
            runtime_id: vec![id],
            caps_ok: true,
            ..Default::default()
        }
    }

    #[test]
    fn typing_keeps_off_the_clipboard_unless_asked() {
        // CR-6: only serve --paste-typing on turns the clipboard path on.
        assert!(!PASTE_TYPING.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn unknown_focus_refuses_every_keyboard_route() {
        // HN-1: focus that cannot be found is a refusal, with or without a wanted element.
        let want: Key = (vec![1], 50004);
        assert!(focus_ok(None, Some(&want)).is_err());
        assert!(focus_ok(None, None).is_err());
        assert!(focus_ok(Some(&n(50004, 1)), Some(&want)).is_ok());
        // HN-8: exact identity, not "inside the rectangle".
        let mut part = n(50004, 2);
        part.rect = [0, 0, 1, 1];
        assert!(focus_ok(Some(&part), Some(&want)).is_err());
        let mut pw = n(50004, 1);
        pw.password = true;
        assert!(focus_ok(Some(&pw), Some(&want)).is_err());
        assert!(focus_ok(Some(&n(50000, 3)), None).is_ok());
    }

    #[test]
    fn r5_1_the_last_check_compares_what_the_keys_were_decided_on() {
        let want: Key = (vec![1], 50000);
        let mut next = n(50000, 1);
        next.name = "Next".into();
        next.has_invoke = true;
        next.focusable = true;
        let sig = Sig::press(&next);
        assert!(focus_ok_sig(Some(&next), Some(&want), Some(&sig)).is_ok());
        // Same RuntimeId and role, renamed on focus: refused.
        let mut renamed = next.clone();
        renamed.name = "Delete account".into();
        assert!(focus_ok_sig(Some(&renamed), Some(&want), Some(&sig)).is_err());
        // Same name, but now it toggles instead of invoking: refused.
        let mut other = next.clone();
        other.has_invoke = false;
        other.has_toggle = true;
        assert!(focus_ok_sig(Some(&other), Some(&want), Some(&sig)).is_err());
        // Typing: the name may change, what made it take text may not.
        let ew: Key = (vec![2], 50004);
        let mut edit = n(50004, 2);
        edit.has_value = true;
        edit.read_only = Some(false);
        edit.focusable = true;
        let ts = Sig::typing(&edit);
        let mut named = edit.clone();
        named.name = "hello".into();
        assert!(focus_ok_sig(Some(&named), Some(&ew), Some(&ts)).is_ok());
        let mut ro = edit.clone();
        ro.read_only = Some(true);
        assert!(focus_ok_sig(Some(&ro), Some(&ew), Some(&ts)).is_err());
        let mut gone = edit.clone();
        gone.has_value = false;
        assert!(focus_ok_sig(Some(&gone), Some(&ew), Some(&ts)).is_err());
    }

    #[test]
    fn r4_6_unreadable_focus_or_hit_refuses() {
        // Keyboard initial and final checks, and a direct hit, need every capability read.
        let want: Key = (vec![1], 50004);
        let mut f = n(50004, 1);
        f.caps_ok = false;
        assert!(focus_ok(Some(&f), Some(&want)).is_err());
        let mut f = n(50004, 1);
        f.props_failed = true;
        assert!(focus_ok(Some(&f), Some(&want)).is_err());
        let mut b = n(50000, 7);
        let bs = PointSig::of(&b);
        assert!(hit_ok(std::slice::from_ref(&b), &bs).is_ok());
        b.caps_ok = false;
        assert!(hit_ok(std::slice::from_ref(&b), &bs).is_err());
        // An owner further up than three parents is found (eight are read).
        let mut chain = vec![n(50020, 1)];
        for i in 0..5 {
            chain.push(n(50006, 2 + i));
        }
        chain.push(n(50000, 20));
        assert_eq!(click_owner(&chain), Ok(6));
        const { assert!(crate::sys::uia::OWNER_HOPS >= 8) };
    }

    #[test]
    fn drag_is_off_by_default() {
        assert!(!DRAG.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn a_click_lands_only_on_the_approved_control_or_its_inert_parts() {
        // CR-3: the fallback click must hit the element the gate approved.
        let item = n(50007, 10);
        let want = PointSig::of(&item);
        assert!(hit_ok(std::slice::from_ref(&item), &want).is_ok());
        let label = n(50020, 11);
        assert!(hit_ok(&[label.clone(), item.clone()], &want).is_ok(), "the item's own text");
        let mut button = n(50000, 12);
        button.has_invoke = true;
        button.focusable = true;
        let e = hit_ok(&[button.clone(), item.clone()], &want).unwrap_err();
        assert!(e.contains("ambiguous"), "a Delete button inside the item: {e}");
        // Text that takes focus or acts is not inert either.
        let mut link_text = n(50020, 13);
        link_text.has_invoke = true;
        assert!(hit_ok(&[link_text, item.clone()], &want).is_err());
        let mut focus_text = n(50020, 14);
        focus_text.focusable = true;
        assert!(hit_ok(&[focus_text, item.clone()], &want).is_err());
        // Something else altogether.
        assert!(hit_ok(&[n(50000, 99), n(50033, 98)], &want).is_err());
        // Inert text inside a button inside the item: the button is in between.
        assert!(hit_ok(&[label, button, item], &want).is_err());
    }

    #[test]
    fn r3_4_a_fallback_click_operates_and_binds_the_owner() {
        // A Delete button with an image child: the click on the image operates the button.
        let img = n(50006, 20);
        let mut del = n(50000, 21);
        del.name = "Delete".into();
        let win = n(50032, 22);
        assert_eq!(click_owner(&[img.clone(), del.clone(), win.clone()]), Ok(1));
        // A button without patterns is its own owner.
        assert_eq!(click_owner(&[del.clone(), win.clone()]), Ok(0));
        // A failed capability read or a missing RuntimeId: no owner, no click.
        let mut unknown = img.clone();
        unknown.caps_ok = false;
        assert!(click_owner(&[unknown, del.clone()]).is_err());
        let mut anon = img.clone();
        anon.runtime_id.clear();
        assert!(click_owner(&[anon, del.clone()]).is_err());
        // Nothing acts below the window: refuse.
        assert!(click_owner(&[img.clone(), win.clone()]).is_err());
        // A pane in between is not a text or image part.
        assert!(click_owner(&[img.clone(), n(50033, 30), del.clone()]).is_err());
        // Scroll bars, thumbs and title bars are not inert parts.
        for ct in [50014, 50027, 50037, 50038] {
            assert!(hit_ok(&[n(ct, 40), del.clone()], &PointSig::of(&del)).is_err(), "{ct}");
        }
        // The image under the point is an inert part of the bound owner.
        assert!(hit_ok(&[img, del.clone()], &PointSig::of(&del)).is_ok());
    }

    #[test]
    fn r6_2_a_changed_owner_under_the_point_refuses() {
        // Same RuntimeId and role, but the control changed after it was classified: renamed,
        // turned into a password field, or given a pattern that acts.
        let mut owner = n(50000, 21);
        owner.name = "Open".into();
        let want = PointSig::of(&owner);
        assert!(hit_ok(std::slice::from_ref(&owner), &want).is_ok());
        let mut renamed = owner.clone();
        renamed.name = "Delete account".into();
        assert!(hit_ok(&[renamed], &want).unwrap_err().contains("changed"));
        let mut secret = owner.clone();
        secret.password = true;
        assert!(hit_ok(&[secret], &want).is_err());
        let mut acts = owner.clone();
        acts.has_toggle = true;
        assert!(hit_ok(&[acts], &want).is_err());
        // Through an inert part too.
        let mut renamed = owner.clone();
        renamed.name = "Send".into();
        assert!(hit_ok(&[n(50006, 20), renamed], &want).is_err());
    }

    #[test]
    fn centres() {
        assert_eq!(center([0, 0, 10, 20]), Some((5, 10)));
        assert_eq!(center([5, 5, 5, 9]), None);
    }

    #[test]
    fn bypass_sends_paste_and_every_chord_but_skyclimbs_own() {
        let allow = |c, b| matches!(policy_verdict(Some(c), b), Verdict::Allow);
        for b in [false, true] {
            assert!(allow(Consequence::Pastes, b), "paste is never held back here");
            assert!(!allow(Consequence::SkyclimbControl, b), "skyclimb's own chords never");
            assert!(matches!(policy_verdict(None, b), Verdict::Allow));
        }
        for c in [Consequence::Shell, Consequence::SwitchesWindow, Consequence::LocksSession] {
            assert!(allow(c, true), "{c:?} in bypass");
            assert!(!allow(c, false), "{c:?} at the stricter levels");
        }
    }

    #[test]
    fn bypass_keys_go_where_the_step_meant_password_fields_included() {
        let want: Key = (vec![1], 50004);
        let mut pw = n(50004, 1);
        pw.password = true;
        assert!(
            focus_ok_in(Some(&pw), Some(&want), true).is_ok(),
            "a password the user asked to type"
        );
        let mut unread = n(50004, 1);
        unread.caps_ok = false;
        assert!(focus_ok_in(Some(&unread), Some(&want), true).is_ok());
        // Still exactly the element decided on.
        let e = focus_ok_in(Some(&n(50004, 2)), Some(&want), true).unwrap_err();
        assert!(e.contains("another route"), "{e}");
        assert!(focus_ok_in(None, Some(&want), true).is_err());
        // Keys to the window as a whole go out even when UI Automation shows no focus.
        assert!(focus_ok_in(None, None, true).is_ok());
        // A rename on focus is no reason to stop in bypass.
        let mut b = n(50000, 1);
        b.name = "Next".into();
        let sig = Sig::press(&b);
        let mut renamed = b.clone();
        renamed.name = "Other".into();
        let bk: Key = (vec![1], 50000);
        assert!(focus_ok_sig_in(Some(&renamed), Some(&bk), Some(&sig), true).is_ok());
        assert!(focus_ok_sig_in(Some(&renamed), Some(&bk), Some(&sig), false).is_err());
    }

    #[test]
    fn bypass_clicks_on_controls_that_do_nothing_of_their_own() {
        // A Word page (a document with only a Text pattern) and a picture in a chat: no acting
        // owner, so the stricter levels refuse; bypass clicks the element itself.
        let page = n(50030, 1);
        let win = n(50032, 2);
        assert!(click_owner(&[page.clone(), win.clone()]).is_err());
        assert_eq!(click_owner_in(&[page.clone(), win.clone()], true), Ok(0));
        let pic = n(50006, 3);
        let pane = n(50033, 4);
        let mut item = n(50007, 5);
        item.has_selection_item = true;
        assert!(click_owner(&[pic.clone(), pane.clone(), item.clone()]).is_err());
        assert_eq!(click_owner_in(&[pic.clone(), pane, item.clone()], true), Ok(0));
        // An acting owner is still preferred when there is one.
        assert_eq!(click_owner_in(&[pic.clone(), item.clone()], true), Ok(1));
        // The point only has to be on the element or inside it.
        let want = PointSig::of(&page);
        let mut para = n(50033, 9);
        para.has_invoke = true;
        assert!(hit_ok(&[para.clone(), page.clone()], &want).is_err());
        assert!(hit_ok_in(&[para, page.clone()], &want, true).is_ok());
        let mut renamed = page.clone();
        renamed.name = "Document1".into();
        assert!(hit_ok_in(&[renamed], &want, true).is_ok());
        let e = hit_ok_in(&[n(50000, 77)], &want, true).unwrap_err();
        assert!(e.contains("another route"), "{e}");
    }

    #[test]
    fn a_held_mouse_button_is_a_short_wait_never_a_refusal() {
        let stop = StopSignal::new();
        let t = busy_wait_with(&stop, Duration::from_millis(120), || true);
        assert!(t >= Duration::from_millis(120) && t < Duration::from_secs(2));
        assert!(busy_wait_with(&stop, Duration::from_secs(5), || false) < Duration::from_millis(50));
        stop.trip(skyclimb_input::StopSource::Programmatic);
        assert!(busy_wait_with(&stop, Duration::from_secs(5), || true) < Duration::from_millis(50));
    }

    #[test]
    fn reasons_read_plainly() {
        assert!(
            reason(&RefuseReason::HigherIntegrity {
                target: 0x3000,
                ours: 0x2000
            })
            .contains("administrator")
        );
        assert!(
            reason(&RefuseReason::Blocked {
                requested: 2,
                inserted: 0,
                error: "fewer events inserted than sent (UIPI: ...)".into()
            })
            .contains("starting skyclimb as administrator")
        );
        assert!(reason(&RefuseReason::SecureDesktop).contains("locked"));
        assert_eq!(
            sent(Outcome {
                status: Status::Refused(RefuseReason::NoForeground),
                sent: 0,
                total: 1,
                elapsed_us: 0,
                note: None
            }),
            Sent::Refused("no foreground window".into())
        );
    }
}
