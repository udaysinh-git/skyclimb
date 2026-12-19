//! The public entry point: guarded typing, shortcuts, mouse fallback and paste.

use crate::backend::{Backend, DryRun, DryRunLog, Live};
use crate::chord::{self, Chord, Consequence, KeySpec, Modifier, parse_chord};
use crate::event::InputEvent;
use crate::gesture::{self, GestureSpec, Shape};
use crate::guard::{self, GuardConfig, GuardKind, RefuseReason, Target};
use crate::mouse::{self, Button, Point};
use crate::stop::StopSignal;
use crate::takeover::{ActivityHandle, TakeoverMonitor};
use crate::text::{self, Newline};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Default characters per `SendInput` call. Some apps (the Windows 11 Notepad among them) reorder
/// or drop large batches, so the default stays small; it also bounds how far typing runs on after
/// a stop (one chunk). Not yet tuned by measurement: `skyclimb-input selftest` sweeps chunk sizes
/// and delays on its own test window and reports the fastest exact setting, and could not run
/// when this was written because the session was locked.
pub const DEFAULT_CHUNK_CHARS: usize = 16;
/// Default pause between chunks.
pub const DEFAULT_CHUNK_DELAY_MS: u64 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypeOptions {
    pub chunk_chars: usize,
    pub chunk_delay_ms: u64,
    pub newline: Newline,
    /// Send '\t' as the Tab key (moves focus in dialogs) instead of a tab character.
    pub tab_as_key: bool,
    /// Paste through the clipboard instead of typing: saves the clipboard, sets the text (marked
    /// so clipboard history, cloud clipboard and clipboard managers skip it), sends ctrl+v and
    /// restores the previous contents after `restore_delay_ms`.
    pub via_clipboard: bool,
    pub restore_delay_ms: u64,
    pub exclude_from_history: bool,
}

impl Default for TypeOptions {
    fn default() -> Self {
        TypeOptions {
            chunk_chars: DEFAULT_CHUNK_CHARS,
            chunk_delay_ms: DEFAULT_CHUNK_DELAY_MS,
            newline: Newline::Enter,
            tab_as_key: false,
            via_clipboard: false,
            restore_delay_ms: 300,
            exclude_from_history: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DragOptions {
    /// Intermediate moves between press and release.
    pub steps: u32,
    /// Time spread over the moves.
    pub duration_ms: u64,
    /// Pause after the press, so the source registers a drag start.
    pub hold_ms: u64,
    /// Pause over the target before release, so it registers the hover.
    pub drop_ms: u64,
    pub button: Button,
    /// The ends must be further apart than this (the system drag threshold, SM_CXDRAG and
    /// SM_CYDRAG): a press and release closer together is a click on the source (R4-1).
    #[serde(default = "default_threshold")]
    pub min_distance: (i32, i32),
    /// The source's owner rectangle (left, top, right, bottom). An aborted drag releases the
    /// button outside it, so the abort cannot click the source (R4-14).
    #[serde(default)]
    pub source: Option<(i32, i32, i32, i32)>,
}

fn default_threshold() -> (i32, i32) {
    (4, 4)
}

impl Default for DragOptions {
    fn default() -> Self {
        DragOptions {
            steps: 20,
            duration_ms: 300,
            hold_ms: 80,
            drop_ms: 80,
            button: Button::Left,
            min_distance: default_threshold(),
            source: None,
        }
    }
}

/// Where an aborted drag lets go: `at` when it is outside `source`, else the nearest point just
/// outside it in the direction of `to` (or above it when `to` is inside as well).
pub fn release_point(at: Point, to: Point, source: Option<(i32, i32, i32, i32)>) -> Point {
    let Some((l, t, r, b)) = source else { return at };
    let inside = |p: Point| p.x >= l && p.x < r && p.y >= t && p.y < b;
    if !inside(at) {
        return at;
    }
    let (dx, dy) = (to.x - at.x, to.y - at.y);
    if inside(to) || (dx == 0 && dy == 0) {
        return Point::new(at.x, t - 2);
    }
    // Step along the line toward `to` until it leaves the rectangle.
    let n = dx.abs().max(dy.abs()).max(1);
    for k in 1..=n {
        let p = Point::new(at.x + dx * k / n, at.y + dy * k / n);
        if !inside(p) {
            return p;
        }
    }
    to
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    Done,
    Refused(RefuseReason),
    Stopped,
    /// Some of the work went out before a guard check or SendInput refused the rest.
    Partial {
        sent: usize,
        total: usize,
        reason: RefuseReason,
    },
}

/// Result of one operation. `sent` and `total` count characters for text, keys for chords and
/// steps for drags. `sent` is a lower bound when SendInput inserted part of a chunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Outcome {
    #[serde(flatten)]
    pub status: Status,
    pub sent: usize,
    pub total: usize,
    pub elapsed_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Outcome {
    pub fn is_done(&self) -> bool {
        self.status == Status::Done
    }
}

/// What is about to be sent, shown to the policy callback before anything goes out.
#[derive(Debug)]
pub enum Action<'a> {
    Text {
        text: &'a str,
        chars: usize,
        via_clipboard: bool,
        consequence: Option<Consequence>,
    },
    Chord {
        chord: &'a Chord,
        canonical: String,
        hold: bool,
        consequence: Option<Consequence>,
    },
    Click {
        point: Point,
        button: Button,
        count: u32,
    },
    Move {
        point: Point,
    },
    Scroll {
        point: Point,
        dx: i32,
        dy: i32,
    },
    Drag {
        from: Point,
        to: Point,
    },
    /// A relative mouse move of zero: no motion, no button, no key (see `Injector::nudge`).
    Nudge,
    /// A timed path with a button held (see `Injector::gesture`).
    Gesture {
        from: Point,
        to: Point,
        points: usize,
        duration_ms: u64,
    },
    /// Caret keys in the focused field: to `index` grapheme steps from its start, then `select`
    /// steps with shift held (see `Injector::caret`).
    Caret {
        index: usize,
        select: usize,
    },
}

impl Action<'_> {
    pub fn consequence(&self) -> Option<Consequence> {
        match self {
            Action::Text { consequence, .. } | Action::Chord { consequence, .. } => *consequence,
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny(String),
}

pub type Policy = Box<dyn FnMut(&Action) -> Verdict + Send>;

/// Run before every keyboard chunk and before the paste keystroke: the caller checks that the
/// focused element is still the one it meant (and not a password field). Err stops the operation.
pub type FocusCheck = Box<dyn FnMut() -> Result<(), String> + Send>;

/// Run right before a click, before a drag's button goes down (`false`) and before it comes up at
/// the destination (`true`): the caller checks what is under the point. Err cancels.
pub type PointCheck = Box<dyn FnMut(Point, bool) -> Result<(), String> + Send>;

/// A policy that denies everything the crate flags as consequential. The engine will usually
/// install its own that asks the user instead.
pub fn deny_consequential() -> Policy {
    Box::new(|a: &Action| match a.consequence() {
        Some(c) => Verdict::Deny(format!("{c:?} needs approval")),
        None => Verdict::Allow,
    })
}

pub struct Injector {
    backend: Box<dyn Backend>,
    stop: StopSignal,
    target: Target,
    guard: GuardConfig,
    policy: Option<Policy>,
    focus_check: Option<FocusCheck>,
    point_check: Option<PointCheck>,
    activity: Option<ActivityHandle>,
    restore_pointer: bool,
    progress: Arc<AtomicUsize>,
    /// The stop generation the caller's whole operation started at. When set, every check compares
    /// against it, so a stop and resume between two calls of one operation ends the operation.
    pinned: Option<u64>,
}

fn us(t0: Instant) -> u64 {
    t0.elapsed().as_micros() as u64
}

impl Injector {
    pub fn new(backend: impl Backend + 'static) -> Self {
        Injector {
            backend: Box::new(backend),
            stop: StopSignal::new(),
            target: Target::Any,
            guard: GuardConfig::default(),
            policy: None,
            focus_check: None,
            point_check: None,
            activity: None,
            restore_pointer: false,
            progress: Arc::new(AtomicUsize::new(0)),
            pinned: None,
        }
    }

    /// Binds the following calls to the stop generation an operation started at (None: each call
    /// samples its own).
    pub fn pin_generation(&mut self, g: Option<u64>) -> &mut Self {
        self.pinned = g;
        self
    }

    fn gen0(&self) -> u64 {
        self.pinned.unwrap_or_else(|| self.stop.generation())
    }

    /// Injector for the real desktop.
    pub fn live() -> Self {
        Self::new(Live)
    }

    /// Injector that records INPUT structures instead of sending them.
    pub fn dry_run() -> (Self, Arc<Mutex<DryRunLog>>) {
        let d = DryRun::new();
        let log = d.log();
        (Self::new(d), log)
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    pub fn set_target(&mut self, t: Target) -> &mut Self {
        self.target = t;
        self
    }

    pub fn target(&self) -> Target {
        self.target
    }

    pub fn guard_mut(&mut self) -> &mut GuardConfig {
        &mut self.guard
    }

    pub fn set_policy(&mut self, p: Policy) -> &mut Self {
        self.policy = Some(p);
        self
    }

    /// See [`FocusCheck`]. Set per operation; `None` turns it off.
    pub fn set_focus_check(&mut self, f: Option<FocusCheck>) -> &mut Self {
        self.focus_check = f;
        self
    }

    /// See [`PointCheck`]. Set per operation; `None` turns it off.
    pub fn set_point_check(&mut self, f: Option<PointCheck>) -> &mut Self {
        self.point_check = f;
        self
    }

    fn focus_ok(&mut self) -> Result<(), RefuseReason> {
        match self.focus_check.as_mut() {
            Some(f) => f().map_err(|message| RefuseReason::Policy { message }),
            None => Ok(()),
        }
    }

    fn point_ok(&mut self, p: Point, destination: bool) -> Result<(), RefuseReason> {
        match self.point_check.as_mut() {
            Some(f) => f(p, destination).map_err(|message| RefuseReason::Policy { message }),
            None => Ok(()),
        }
    }

    pub fn clear_policy(&mut self) -> &mut Self {
        self.policy = None;
        self
    }

    pub fn set_stop(&mut self, s: StopSignal) -> &mut Self {
        self.stop = s;
        self
    }

    pub fn stop_signal(&self) -> StopSignal {
        self.stop.clone()
    }

    /// Use a takeover monitor for the quiet-period check.
    pub fn attach(&mut self, m: &TakeoverMonitor) -> &mut Self {
        self.activity = Some(m.activity());
        self
    }

    pub fn set_activity(&mut self, a: Option<ActivityHandle>) -> &mut Self {
        self.activity = a;
        self
    }

    /// Put the pointer back where it was after mouse actions.
    pub fn set_restore_pointer(&mut self, on: bool) -> &mut Self {
        self.restore_pointer = on;
        self
    }

    /// Characters (or steps) sent so far by the running operation; readable from other threads.
    pub fn progress(&self) -> Arc<AtomicUsize> {
        self.progress.clone()
    }

    /// Run the guard now without sending anything.
    pub fn check(&mut self, kind: GuardKind, point: Option<Point>) -> Result<(), RefuseReason> {
        let snap = self.backend.snapshot(&self.target, point);
        let last = self.activity.as_ref().and_then(|a| a.last_user_input());
        guard::evaluate(&self.target, &self.guard, &snap, kind, last, point)
    }

    fn ask(&mut self, a: &Action) -> Result<(), RefuseReason> {
        match self.policy.as_mut().map(|p| p(a)) {
            Some(Verdict::Deny(message)) => Err(RefuseReason::Policy { message }),
            _ => Ok(()),
        }
    }

    fn send(&mut self, events: &[InputEvent]) -> Result<(), RefuseReason> {
        match self.backend.send(events) {
            Ok(n) if n == events.len() => Ok(()),
            Ok(n) => {
                self.backend.release_all();
                Err(RefuseReason::Blocked {
                    requested: events.len(),
                    inserted: n,
                    error: "fewer events inserted than sent (UIPI: target runs at a higher integrity level, or input is blocked)".into(),
                })
            }
            Err(error) => {
                self.backend.release_all();
                Err(RefuseReason::Blocked {
                    requested: events.len(),
                    inserted: 0,
                    error,
                })
            }
        }
    }

    /// Sleep in small slices; true if the stop flag was set meanwhile.
    fn pause(&mut self, d: Duration) -> bool {
        let slice = Duration::from_millis(5);
        let mut left = d;
        while !left.is_zero() {
            if self.stop.is_set() {
                return true;
            }
            let s = left.min(slice);
            self.backend.sleep(s);
            left -= s;
        }
        self.stop.is_set()
    }

    fn done(t0: Instant, sent: usize, total: usize) -> Outcome {
        Outcome {
            status: Status::Done,
            sent,
            total,
            elapsed_us: us(t0),
            note: None,
        }
    }

    fn refused(t0: Instant, r: RefuseReason, sent: usize, total: usize) -> Outcome {
        // R4-8: SendInput that inserted any event of the batch (the first chunk, a chord, a click)
        // went out in part: never "nothing was sent".
        let inserted = matches!(&r, RefuseReason::Blocked { inserted, .. } if *inserted > 0);
        let status = if sent == 0 && !inserted {
            Status::Refused(r)
        } else {
            Status::Partial { sent, total, reason: r }
        };
        Outcome {
            status,
            sent,
            total,
            elapsed_us: us(t0),
            note: None,
        }
    }

    fn stopped(&mut self, t0: Instant, sent: usize, total: usize) -> Outcome {
        self.backend.release_all();
        Outcome {
            status: Status::Stopped,
            sent,
            total,
            elapsed_us: us(t0),
            note: None,
        }
    }

    /// The checks right before a send, in this order: the caller's focus check (a UI Automation
    /// query, the slow one), then the guard (foreground, focus, user activity), then the stop and its
    /// generation. Only the stop can come between the last check and SendInput.
    fn pre_send(&mut self, gen0: u64) -> Result<(), Option<RefuseReason>> {
        self.focus_ok().map_err(Some)?;
        self.check(GuardKind::Keyboard, None).map_err(Some)?;
        if !self.stop.current(gen0) {
            return Err(None);
        }
        Ok(())
    }

    /// Type text with Unicode packets (newlines and optionally tabs as real keys), in paced chunks,
    /// checking the stop flag and the guard before every chunk.
    pub fn type_text(&mut self, text: &str, opts: &TypeOptions) -> Outcome {
        let t0 = Instant::now();
        let total = text.chars().count();
        self.progress.store(0, Ordering::SeqCst);
        let gen0 = self.gen0();
        if !self.stop.current(gen0) {
            return self.stopped(t0, 0, total);
        }
        let consequence = (opts.newline != Newline::Unicode && text.contains(['\n', '\r'])).then_some(Consequence::MaySubmit);
        if let Err(r) = self.ask(&Action::Text {
            text,
            chars: total,
            via_clipboard: opts.via_clipboard,
            consequence,
        }) {
            return Self::refused(t0, r, 0, total);
        }
        if opts.via_clipboard {
            return self.paste(text, opts, t0, total, gen0);
        }
        let layout = self.backend.layout();
        let pieces = text::plan(text, opts.newline, opts.tab_as_key, layout.as_ref());
        let chunks = text::chunk(&pieces, opts.chunk_chars);
        let mut sent = 0;
        for (i, range) in chunks.iter().enumerate() {
            if !self.stop.current(gen0) {
                return self.stopped(t0, sent, total);
            }
            match self.pre_send(gen0) {
                Ok(()) => {}
                Err(None) => return self.stopped(t0, sent, total),
                Err(Some(r)) => {
                    self.backend.release_all();
                    return Self::refused(t0, r, sent, total);
                }
            }
            let events: Vec<InputEvent> = pieces[range.clone()].iter().flat_map(|p| p.events.iter().copied()).collect();
            if let Err(r) = self.send(&events) {
                return Self::refused(t0, r, sent, total);
            }
            sent += pieces[range.clone()].iter().map(|p| p.chars).sum::<usize>();
            self.progress.store(sent, Ordering::SeqCst);
            if i + 1 < chunks.len() && opts.chunk_delay_ms > 0 && self.pause(Duration::from_millis(opts.chunk_delay_ms)) {
                return self.stopped(t0, sent, total);
            }
        }
        Self::done(t0, sent, total)
    }

    fn paste(&mut self, text: &str, opts: &TypeOptions, t0: Instant, total: usize, gen0: u64) -> Outcome {
        match self.pre_send(gen0) {
            Ok(()) => {}
            Err(None) => return self.stopped(t0, 0, total),
            Err(Some(r)) => return Self::refused(t0, r, 0, total),
        }
        // Save and replace in one clipboard session, so nothing the user copies can fall between.
        let (saved, seq) = match self.backend.clip_swap(text, opts.exclude_from_history) {
            Ok(x) => x,
            Err(message) => return Self::refused(t0, RefuseReason::Clipboard { message }, 0, total),
        };
        crate::clipboard::pending_restore(Some((saved.clone(), seq)));
        let ctrl_v = Chord {
            mods: vec![Modifier::Ctrl],
            key: KeySpec::Vk(0x56),
        };
        let layout = self.backend.layout();
        let events = chord::press_events(&chord::resolve(&ctrl_v, layout.as_ref()).unwrap_or_default());
        let result = self.pre_send(gen0).and_then(|_| self.send(&events).map_err(Some));
        // Give the target time to read the clipboard before putting the old contents back. This
        // wait is not cut short by a stop: the restore must happen.
        if result.is_ok() {
            self.backend.sleep(Duration::from_millis(opts.restore_delay_ms));
        }
        // Restored only while the clipboard still holds our text: the check and the restore happen
        // in one clipboard session, so a copy the user made meanwhile is never overwritten.
        let mut note = None;
        match self.backend.clip_restore_if(&saved, seq) {
            Ok(true) if !saved.skipped.is_empty() => {
                note = Some(format!(
                    "restored clipboard without {} format(s) that cannot be copied (bitmaps or metafiles)",
                    saved.skipped.len()
                ));
            }
            Ok(true) => {}
            Ok(false) => note = Some("clipboard changed during the paste (someone copied); left as is".into()),
            Err(e) => note = Some(format!("previous clipboard not fully restored: {e}")),
        }
        crate::clipboard::pending_restore(None);
        let mut out = match result {
            Ok(()) => Self::done(t0, total, total),
            Err(None) => self.stopped(t0, 0, total),
            Err(Some(r)) => Self::refused(t0, r, 0, total),
        };
        self.progress.store(out.sent, Ordering::SeqCst);
        out.note = note;
        out.elapsed_us = us(t0);
        out
    }

    fn chord_action(&mut self, chord: &str, hold: bool) -> Result<Chord, RefuseReason> {
        let c = parse_chord(chord).map_err(|message| RefuseReason::Invalid { message })?;
        let canonical = c.canonical();
        self.ask(&Action::Chord {
            chord: &c,
            canonical,
            hold,
            consequence: c.consequence(),
        })?;
        Ok(c)
    }

    /// Press and release a chord such as "ctrl+s" in one batch.
    pub fn press(&mut self, chord: &str) -> Outcome {
        self.key_op(chord, false)
    }

    /// Press and keep a chord's keys down until `release`, `release_all`, a stop, an error or drop.
    pub fn hold(&mut self, chord: &str) -> Outcome {
        self.key_op(chord, true)
    }

    fn key_op(&mut self, chord: &str, hold: bool) -> Outcome {
        let t0 = Instant::now();
        let gen0 = self.gen0();
        if !self.stop.current(gen0) {
            return self.stopped(t0, 0, 1);
        }
        let c = match self.chord_action(chord, hold) {
            Ok(c) => c,
            Err(r) => return Self::refused(t0, r, 0, 1),
        };
        let layout = self.backend.layout();
        let strokes = match chord::resolve(&c, layout.as_ref()) {
            Ok(s) => s,
            Err(message) => return Self::refused(t0, RefuseReason::Invalid { message }, 0, 1),
        };
        match self.pre_send(gen0) {
            Ok(()) => {}
            Err(None) => return self.stopped(t0, 0, 1),
            Err(Some(r)) => return Self::refused(t0, r, 0, 1),
        }
        let events = if hold {
            chord::down_events(&strokes)
        } else {
            chord::press_events(&strokes)
        };
        match self.send(&events) {
            Ok(()) => Self::done(t0, 1, 1),
            Err(r) => Self::refused(t0, r, 0, 1),
        }
    }

    /// Release a chord's keys if held. Never refused: releasing is always safe.
    pub fn release(&mut self, chord: &str) -> Outcome {
        let t0 = Instant::now();
        let c = match parse_chord(chord) {
            Ok(c) => c,
            Err(message) => return Self::refused(t0, RefuseReason::Invalid { message }, 0, 1),
        };
        let layout = self.backend.layout();
        let held = self.backend.held().vks();
        let strokes: Vec<_> = chord::resolve(&c, layout.as_ref())
            .unwrap_or_default()
            .into_iter()
            .filter(|s| held.contains(&s.vk))
            .collect();
        let _ = self.backend.send(&chord::up_events(&strokes));
        Self::done(t0, 1, 1)
    }

    /// Release every key and button this process holds. Returns events sent.
    pub fn release_all(&mut self) -> usize {
        self.backend.release_all()
    }

    fn mouse_pre(&mut self, t0: Instant, action: &Action, points: &[Point], check_owner_at: Option<Point>) -> Result<(), Outcome> {
        let gen0 = self.gen0();
        if !self.stop.current(gen0) {
            return Err(self.stopped(t0, 0, 1));
        }
        self.ask(action).map_err(|r| Self::refused(t0, r, 0, 1))?;
        let env = self.backend.mouse_env();
        if let Some(p) = points.iter().find(|p| !env.contains(**p)) {
            return Err(Self::refused(t0, RefuseReason::PointOffScreen { x: p.x, y: p.y }, 0, 1));
        }
        self.check(GuardKind::Mouse, check_owner_at).map_err(|r| Self::refused(t0, r, 0, 1))
    }

    fn restore_cursor(&mut self, saved: Option<Point>) {
        if let Some(p) = saved {
            // Let the target read the click position before the pointer moves away.
            self.backend.sleep(Duration::from_millis(30));
            self.backend.set_cursor(p);
        }
    }

    /// Click `count` times (2 for a double click) at a physical screen point.
    pub fn click(&mut self, point: Point, button: Button, count: u32) -> Outcome {
        let t0 = Instant::now();
        let gen0 = self.gen0();
        if let Err(o) = self.mouse_pre(t0, &Action::Click { point, button, count }, &[point], Some(point)) {
            return o;
        }
        // The hit test is the slow check: the guard and the stop are looked at again after it.
        if let Err(r) = self.point_ok(point, false).and_then(|_| self.check(GuardKind::Mouse, Some(point))) {
            return Self::refused(t0, r, 0, 1);
        }
        if !self.stop.current(gen0) {
            return self.stopped(t0, 0, 1);
        }
        let saved = if self.restore_pointer { self.backend.cursor() } else { None };
        let env = self.backend.mouse_env();
        let r = self.send(&mouse::click_events(point, button, count, &env));
        self.restore_cursor(saved);
        match r {
            Ok(()) => Self::done(t0, 1, 1),
            Err(r) => Self::refused(t0, r, 0, 1),
        }
    }

    /// Move the pointer. The point does not have to be over the target window.
    pub fn move_to(&mut self, point: Point) -> Outcome {
        let t0 = Instant::now();
        if let Err(o) = self.mouse_pre(t0, &Action::Move { point }, &[point], None) {
            return o;
        }
        let env = self.backend.mouse_env();
        match self.send(&[mouse::move_event(point, &env)]) {
            Ok(()) => Self::done(t0, 1, 1),
            Err(r) => Self::refused(t0, r, 0, 1),
        }
    }

    /// One input event that changes nothing: a relative mouse move of zero, with no button and no
    /// key, carrying the signature like every event this crate sends. Windows then counts this
    /// process as the source of the last input, which its foreground rules accept, so a
    /// SetForegroundWindow right after it is granted. The usual checks run first, with any window
    /// as the target: the secure desktop, the user's own recent input (the quiet period), the
    /// foreground's integrity, the policy and the stop.
    pub fn nudge(&mut self) -> Outcome {
        let t0 = Instant::now();
        let gen0 = self.gen0();
        let target = std::mem::replace(&mut self.target, Target::Any);
        let r = self.mouse_pre(t0, &Action::Nudge, &[], None).and_then(|_| {
            if self.stop.current(gen0) {
                Ok(())
            } else {
                Err(self.stopped(t0, 0, 1))
            }
        });
        let out = match r {
            Err(o) => o,
            Ok(()) => match self.send(&[mouse::nudge_event()]) {
                Ok(()) => Self::done(t0, 1, 1),
                Err(r) => Self::refused(t0, r, 0, 1),
            },
        };
        self.target = target;
        out
    }

    /// Move to `point` and turn the wheel: `dy` notches up (negative scrolls down), `dx` right.
    pub fn scroll(&mut self, point: Point, dx: i32, dy: i32) -> Outcome {
        let t0 = Instant::now();
        if let Err(o) = self.mouse_pre(t0, &Action::Scroll { point, dx, dy }, &[point], Some(point)) {
            return o;
        }
        let saved = if self.restore_pointer { self.backend.cursor() } else { None };
        let env = self.backend.mouse_env();
        let mut events = vec![mouse::move_event(point, &env)];
        events.extend(mouse::wheel_events(dx, dy));
        let r = self.send(&events);
        self.restore_cursor(saved);
        match r {
            Ok(()) => Self::done(t0, 1, 1),
            Err(r) => Self::refused(t0, r, 0, 1),
        }
    }

    /// Press at `from`, move through intermediate points to `to`, release. `from` must be over the
    /// target window; `to` may be anywhere on screen (drags between apps). If stopped or refused
    /// part way, the pointer goes back to `from` before the button is released, which cancels the
    /// drag in most drag sources instead of dropping somewhere unintended.
    pub fn drag(&mut self, from: Point, to: Point, opts: &DragOptions) -> Outcome {
        let t0 = Instant::now();
        let gen0 = self.gen0();
        let total = opts.steps.max(1) as usize;
        self.progress.store(0, Ordering::SeqCst);
        let (mx, my) = opts.min_distance;
        if (to.x - from.x).abs() <= mx && (to.y - from.y).abs() <= my {
            return Self::refused(
                t0,
                RefuseReason::Invalid {
                    message: format!("the drag ends are within the system drag distance ({mx},{my} px), so it would be a click"),
                },
                0,
                total,
            );
        }
        if let Err(mut o) = self.mouse_pre(t0, &Action::Drag { from, to }, &[from, to], Some(from)) {
            o.total = total;
            return o;
        }
        let saved = if self.restore_pointer { self.backend.cursor() } else { None };
        let env = self.backend.mouse_env();
        if let Err(r) = self.send(&[mouse::move_event(from, &env)]) {
            return Self::refused(t0, r, 0, total);
        }
        self.backend.sleep(Duration::from_millis(15));
        // The pointer has moved: look again before the button goes down.
        if let Err(r) = self.point_ok(from, false).and_then(|_| self.check(GuardKind::Mouse, Some(from))) {
            return Self::refused(t0, r, 0, total);
        }
        if !self.stop.current(gen0) {
            return self.stopped(t0, 0, total);
        }
        if let Err(r) = self.send(&[mouse::button_down(opts.button, &env)]) {
            return Self::refused(t0, r, 0, total);
        }
        // R4-14: once the button is down, an abort must not let go over the source (that would
        // click it). Escape goes first while the target is still in front (it cancels a drag in
        // progress in most apps), then the pointer moves off the source, then the button comes up.
        // The button went down, so the result is never "nothing was sent" (R4-8).
        let source = opts.source;
        let abort = |me: &mut Self, at: Point, sent: usize, why: Option<RefuseReason>| -> Outcome {
            if me.check(GuardKind::Mouse, None).is_ok() {
                let _ = me
                    .backend
                    .send(&[InputEvent::key(0x1B, 0x01, false, false), InputEvent::key(0x1B, 0x01, false, true)]);
                me.backend.sleep(Duration::from_millis(15));
            }
            // R5-9: from where the pointer really is (the user may have moved it), not where the
            // drag last put it; and checked again after the move. All of this is best effort: a
            // pointer held over the source by the user wins over the move.
            let seen = me.backend.cursor().unwrap_or(at);
            let off = release_point(seen, to, source);
            if off != seen {
                let _ = me.backend.send(&[mouse::move_event(off, &env)]);
                me.backend.sleep(Duration::from_millis(15));
            }
            let inside = |p: Point| source.is_some_and(|(l, t, r, b)| p.x >= l && p.x < r && p.y >= t && p.y < b);
            let over_source = me.backend.cursor().is_none_or(inside);
            me.backend.release_all();
            me.restore_cursor(saved);
            let status = match why {
                None => Status::Stopped,
                Some(reason) => Status::Partial { sent, total, reason },
            };
            let note = if over_source && source.is_some() {
                "the button went down before the drag was cancelled, and it came up with the pointer over the source or where the pointer could not be read (that may have clicked it)"
            } else {
                "the button went down before the drag was cancelled"
            };
            Outcome {
                status,
                sent,
                total,
                elapsed_us: us(t0),
                note: Some(note.into()),
            }
        };
        if self.pause(Duration::from_millis(opts.hold_ms)) {
            return abort(self, from, 0, None);
        }
        let path = mouse::drag_path(from, to, opts.steps);
        let step = Duration::from_millis(opts.duration_ms) / path.len().max(1) as u32;
        let mut here = from;
        for (i, p) in path.iter().enumerate() {
            if !self.stop.current(gen0) {
                return abort(self, here, i, None);
            }
            if let Err(r) = self.check(GuardKind::Mouse, None) {
                return abort(self, here, i, Some(r));
            }
            if let Err(r) = self
                .backend
                .send(&[mouse::move_event(*p, &env)])
                .map_err(|e| RefuseReason::Blocked {
                    requested: 1,
                    inserted: 0,
                    error: e,
                })
            {
                return abort(self, here, i, Some(r));
            }
            here = *p;
            self.progress.store(i + 1, Ordering::SeqCst);
            if self.pause(step) {
                return abort(self, here, i + 1, None);
            }
        }
        if self.pause(Duration::from_millis(opts.drop_ms)) {
            return abort(self, here, total, None);
        }
        // Drop only on what was approved: otherwise cancel the drag.
        if let Err(r) = self.point_ok(to, true).and_then(|_| self.check(GuardKind::Mouse, None)) {
            return abort(self, here, total, Some(r));
        }
        if !self.stop.current(gen0) {
            return abort(self, here, total, None);
        }
        // H4: the real pointer must still be where the drop was approved. Someone moving the mouse
        // during the drag drags the item with it, so a drop anywhere else is cancelled. R4-14: a
        // pointer position that cannot be read cancels too.
        match self.backend.cursor() {
            Some(at) if at == to => {}
            seen => {
                let message = match seen {
                    Some(at) => format!(
                        "the pointer moved off the drop point ({},{} instead of {},{}): drag cancelled",
                        at.x, at.y, to.x, to.y
                    ),
                    None => "the pointer position could not be read before the drop: drag cancelled".into(),
                };
                return abort(self, here, total, Some(RefuseReason::Policy { message }));
            }
        }
        let r = self.send(&[mouse::button_up(opts.button, &env)]);
        self.restore_cursor(saved);
        match r {
            Ok(()) => Self::done(t0, total, total),
            Err(r) => Self::refused(t0, r, total, total),
        }
    }

    /// Draw `spec`: move to its start, press, follow the path on its schedule (each point at its
    /// time, waited out with the backend's high-resolution pace), release at the end. Every point
    /// must be on the desktop. The guard runs before the press (with the start point, so it must be
    /// over the target window) and again every 20 ms along the way (foreground, secure desktop, user
    /// input); the stop is checked before every point, and the stop hotkey's own release lets go of
    /// the button at once from its thread. A stop or refusal after the press lets go where the pointer
    /// is (a gesture has no drop target to cancel). `sent` counts points.
    pub fn gesture(&mut self, spec: &GestureSpec) -> Outcome {
        let t0 = Instant::now();
        let gen0 = self.gen0();
        self.progress.store(0, Ordering::SeqCst);
        let pts = spec.pixels();
        let total = pts.len().max(1);
        let (Some(&(_, from)), Some(&(_, to))) = (pts.first(), pts.last()) else {
            let message = "the gesture has no points".to_string();
            return Self::refused(t0, RefuseReason::Invalid { message }, 0, total);
        };
        let all: Vec<Point> = pts.iter().map(|p| p.1).collect();
        let action = Action::Gesture {
            from,
            to,
            points: pts.len(),
            duration_ms: spec.duration_ms,
        };
        if let Err(mut o) = self.mouse_pre(t0, &action, &all, Some(from)) {
            o.total = total;
            return o;
        }
        let saved = if self.restore_pointer { self.backend.cursor() } else { None };
        let env = self.backend.mouse_env();
        if let Err(r) = self.send(&[mouse::move_event(from, &env)]) {
            return Self::refused(t0, r, 0, total);
        }
        self.backend.sleep(Duration::from_millis(15));
        if let Err(r) = self.point_ok(from, false).and_then(|_| self.check(GuardKind::Mouse, Some(from))) {
            return Self::refused(t0, r, 0, total);
        }
        if !self.stop.current(gen0) {
            return self.stopped(t0, 0, total);
        }
        if let Err(r) = self.send(&[mouse::button_down(spec.button, &env)]) {
            return Self::refused(t0, r, 0, total);
        }
        let abort = |me: &mut Self, sent: usize, why: Option<RefuseReason>| -> Outcome {
            me.backend.release_all();
            me.restore_cursor(saved);
            Outcome {
                status: match why {
                    None => Status::Stopped,
                    Some(reason) => Status::Partial { sent, total, reason },
                },
                sent,
                total,
                elapsed_us: us(t0),
                note: Some("the button went down before the gesture ended; it was let go where the pointer was".into()),
            }
        };
        let hold = match spec.shape {
            Shape::Hold(_) => Duration::from_millis(spec.duration_ms.min(gesture::MAX_DURATION_MS)),
            _ => Duration::from_millis(spec.hold_ms),
        };
        if self.pause(hold) || !self.stop.current(gen0) {
            return abort(self, 1, None);
        }
        let start = Instant::now();
        let mut checked = Instant::now();
        for (i, &(at, p)) in pts.iter().enumerate().skip(1) {
            self.backend.pace(start, at);
            if !self.stop.current(gen0) {
                return abort(self, i, None);
            }
            if checked.elapsed() >= Duration::from_millis(20) {
                if let Err(r) = self.check(GuardKind::Mouse, None) {
                    return abort(self, i, Some(r));
                }
                checked = Instant::now();
            }
            if let Err(e) = self.backend.send(&[mouse::move_event(p, &env)]) {
                let reason = RefuseReason::Blocked {
                    requested: 1,
                    inserted: 0,
                    error: e,
                };
                return abort(self, i, Some(reason));
            }
            self.progress.store(i + 1, Ordering::SeqCst);
        }
        if self.pause(Duration::from_millis(spec.settle_ms)) || !self.stop.current(gen0) {
            return abort(self, total, None);
        }
        if let Err(r) = self.point_ok(to, true).and_then(|_| self.check(GuardKind::Mouse, None)) {
            return abort(self, total, Some(r));
        }
        // Someone moving the mouse during the stroke pulls the path off: report it, still let go.
        let note = match self.backend.cursor() {
            Some(at) if (at.x - to.x).abs() > 2 || (at.y - to.y).abs() > 2 => Some(format!(
                "the pointer was at {},{} instead of {},{} at the release (the mouse moved during the gesture)",
                at.x, at.y, to.x, to.y
            )),
            _ => None,
        };
        let r = self.send(&[mouse::button_up(spec.button, &env)]);
        self.restore_cursor(saved);
        match r {
            Ok(()) => {
                let mut o = Self::done(t0, total, total);
                o.note = note;
                o
            }
            Err(r) => Self::refused(t0, r, total, total),
        }
    }

    /// Moves the caret of the focused text field to `index` steps from its start (ctrl+home, then
    /// right arrow `index` times) and selects the next `select` steps (shift+right). One step is one
    /// user-perceived character in most editors: count with `text::clusters`. Keys go out in chunks,
    /// with the focus check and the guard before each, like typing. `sent` counts key presses.
    pub fn caret(&mut self, index: usize, select: usize) -> Outcome {
        let t0 = Instant::now();
        let gen0 = self.gen0();
        let plan = text::caret_plan(index, select);
        let total = plan.len();
        self.progress.store(0, Ordering::SeqCst);
        if !self.stop.current(gen0) {
            return self.stopped(t0, 0, total);
        }
        if let Err(r) = self.ask(&Action::Caret { index, select }) {
            return Self::refused(t0, r, 0, total);
        }
        let layout = self.backend.layout();
        let mut sent = 0;
        for chunk in plan.chunks(16) {
            let mut events = Vec::new();
            for c in chunk {
                let strokes = match parse_chord(c).and_then(|c| chord::resolve(&c, layout.as_ref())) {
                    Ok(s) => s,
                    Err(message) => return Self::refused(t0, RefuseReason::Invalid { message }, sent, total),
                };
                events.extend(chord::press_events(&strokes));
            }
            match self.pre_send(gen0) {
                Ok(()) => {}
                Err(None) => return self.stopped(t0, sent, total),
                Err(Some(r)) => return Self::refused(t0, r, sent, total),
            }
            if let Err(r) = self.send(&events) {
                return Self::refused(t0, r, sent, total);
            }
            sent += chunk.len();
            self.progress.store(sent, Ordering::SeqCst);
        }
        Self::done(t0, sent, total)
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.backend.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{kf, mf};
    use crate::stop::StopSource;

    fn inj() -> (Injector, Arc<Mutex<DryRunLog>>) {
        let (mut i, log) = Injector::dry_run();
        i.set_target(Target::Focus { window: 1, control: 2 });
        (i, log)
    }

    fn typed(log: &Arc<Mutex<DryRunLog>>) -> String {
        let units: Vec<u16> = log
            .lock()
            .unwrap()
            .all_events()
            .iter()
            .filter_map(|e| match e {
                InputEvent::Keyboard { scan, flags, .. } if flags & kf::UNICODE != 0 && flags & kf::KEYUP == 0 => Some(*scan),
                InputEvent::Keyboard { vk: 0x0D, flags, .. } if flags & kf::KEYUP == 0 => Some(b'\n' as u16),
                _ => None,
            })
            .collect();
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn types_in_chunks_with_pacing() {
        let (mut i, log) = inj();
        let opts = TypeOptions {
            chunk_chars: 4,
            chunk_delay_ms: 3,
            ..Default::default()
        };
        let text = "नमस्ते 😀 e\u{301}!";
        let o = i.type_text(text, &opts);
        assert_eq!(o.status, Status::Done);
        assert_eq!((o.sent, o.total), (text.chars().count(), text.chars().count()));
        assert_eq!(typed(&log), text);
        let l = log.lock().unwrap();
        assert!(l.batches.len() >= 3);
        assert_eq!(l.slept, Duration::from_millis(3) * (l.batches.len() as u32 - 1));
        assert!(l.held.is_empty());
        // Every event carries the signature.
        assert!(
            l.all_events()
                .iter()
                .all(|e| matches!(e, InputEvent::Keyboard { extra, .. } if crate::is_skyclimb_signature(*extra as u32)))
        );
    }

    #[test]
    fn nudge_is_one_zero_move_and_keeps_the_target() {
        let (mut i, log) = inj();
        let o = i.nudge();
        assert_eq!(o.status, Status::Done);
        let ev = log.lock().unwrap().all_events();
        assert_eq!(ev.len(), 1);
        assert!(matches!(ev[0], InputEvent::Mouse { dx: 0, dy: 0, data: 0, flags, extra }
            if flags == mf::MOVE && crate::is_skyclimb_signature(extra as u32)));
        assert_eq!(i.target(), Target::Focus { window: 1, control: 2 });
        // A stop refuses it, and nothing goes out.
        let (mut i, log) = inj();
        i.stop_signal().trip(StopSource::Programmatic);
        assert_eq!(i.nudge().status, Status::Stopped);
        assert!(log.lock().unwrap().all_events().is_empty());
    }

    #[test]
    fn typing_270_chars_without_the_clipboard() {
        // The default path (no --paste-typing): 17 chunks of 16, 16 pauses of 2 ms, real time.
        let (mut i, log) = inj();
        log.lock().unwrap().real_time = true;
        let text: String = "The quick brown fox jumps over the lazy dog. "
            .repeat(7)
            .chars()
            .take(270)
            .collect();
        let t = std::time::Instant::now();
        let o = i.type_text(&text, &TypeOptions::default());
        let took = t.elapsed();
        assert_eq!(o.status, Status::Done);
        assert_eq!(typed(&log), text);
        let l = log.lock().unwrap();
        assert_eq!(l.slept, Duration::from_millis(2) * 16);
        assert!(l.clipboard.is_none());
        println!(
            "typing 270 chars without the clipboard: {} chunks, {:.1} ms of pacing",
            17,
            took.as_secs_f64() * 1000.0
        );
    }

    #[test]
    fn guard_runs_before_every_chunk() {
        let (mut i, log) = inj();
        log.lock().unwrap().steal_focus_after = Some(2);
        let o = i.type_text(
            "abcdefghijkl",
            &TypeOptions {
                chunk_chars: 3,
                chunk_delay_ms: 0,
                ..Default::default()
            },
        );
        assert_eq!(
            o.status,
            Status::Partial {
                sent: 6,
                total: 12,
                reason: RefuseReason::WrongForeground { expected: 1, actual: 999 }
            }
        );
        assert_eq!(log.lock().unwrap().batches.len(), 2);
    }

    #[test]
    fn refuses_up_front_when_focus_is_elsewhere() {
        let (mut i, log) = inj();
        log.lock().unwrap().snapshot.focus = Some(77);
        let o = i.type_text("abc", &TypeOptions::default());
        assert_eq!(o.status, Status::Refused(RefuseReason::WrongFocus { expected: 2, actual: 77 }));
        assert!(log.lock().unwrap().batches.is_empty());
        let o = i.press("ctrl+a");
        assert!(matches!(o.status, Status::Refused(RefuseReason::WrongFocus { .. })));
    }

    #[test]
    fn stop_halts_within_one_chunk_and_releases() {
        let (mut i, log) = inj();
        let stop = i.stop_signal();
        assert_eq!(i.hold("shift").status, Status::Done);
        log.lock().unwrap().trip_after = Some((3, stop.clone()));
        let o = i.type_text(
            &"x".repeat(100),
            &TypeOptions {
                chunk_chars: 8,
                chunk_delay_ms: 1,
                ..Default::default()
            },
        );
        assert_eq!(o.status, Status::Stopped);
        // hold = batch 1, two chunks = batches 2 and 3, then the stop is seen before chunk 3.
        assert_eq!(o.sent, 16);
        let l = log.lock().unwrap();
        assert!(l.held.is_empty(), "shift must be released on stop");
        let last = l.batches.last().unwrap();
        assert_eq!(last, &vec![InputEvent::key(0x10, 0x2A, false, true)]);
        drop(l);
        // Stays stopped until reset.
        assert_eq!(i.press("a").status, Status::Stopped);
        stop.reset();
        assert_eq!(i.press("a").status, Status::Done);
    }

    #[test]
    fn a_partly_inserted_first_chunk_or_click_is_partial() {
        // R4-8: any inserted event makes the result partial, even with no whole chunk counted.
        let (mut i, log) = inj();
        log.lock().unwrap().insert_limit = Some(3);
        let o = i.type_text("hello world", &TypeOptions::default());
        assert_eq!(o.sent, 0);
        assert!(matches!(o.status, Status::Partial { .. }), "{o:?}");
        let (mut i, log) = inj();
        log.lock().unwrap().insert_limit = Some(1);
        let o = i.click(Point::new(10, 10), Button::Left, 1);
        assert!(matches!(o.status, Status::Partial { .. }), "{o:?}");
        // Nothing inserted stays a plain refusal.
        let (mut i, log) = inj();
        log.lock().unwrap().insert_limit = Some(0);
        assert!(matches!(i.press("a").status, Status::Refused(_)));
    }

    #[test]
    fn partial_insertion_releases_what_went_down() {
        let (mut i, log) = inj();
        log.lock().unwrap().insert_limit = Some(2); // ctrl down, s down, then UIPI drops the rest
        let o = i.press("ctrl+s");
        // R4-8: two of the chord's events went in, so it is partial, never "nothing was sent".
        assert!(matches!(
            o.status,
            Status::Partial {
                reason: RefuseReason::Blocked {
                    requested: 4,
                    inserted: 2,
                    ..
                },
                ..
            }
        ));
        let l = log.lock().unwrap();
        assert!(l.held.is_empty());
        assert_eq!(
            l.batches[1],
            vec![InputEvent::key(0x53, 0x1F, false, true), InputEvent::key(0x11, 0x1D, false, true)]
        );
    }

    #[test]
    fn policy_sees_consequences_and_can_veto() {
        let (mut i, log) = inj();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        i.set_policy(Box::new(move |a: &Action| {
            s2.lock().unwrap().push(a.consequence());
            match a {
                Action::Chord { canonical, .. } if canonical == "alt+f4" => Verdict::Deny("no closing".into()),
                _ => Verdict::Allow,
            }
        }));
        assert_eq!(
            i.press("alt+f4").status,
            Status::Refused(RefuseReason::Policy {
                message: "no closing".into()
            })
        );
        assert_eq!(i.press("ctrl+w").status, Status::Done);
        assert_eq!(i.type_text("hi\n", &TypeOptions::default()).status, Status::Done);
        assert_eq!(i.type_text("hi", &TypeOptions::default()).status, Status::Done);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                Some(Consequence::ClosesWindow),
                Some(Consequence::ClosesTab),
                Some(Consequence::MaySubmit),
                None
            ]
        );
        i.set_policy(deny_consequential());
        assert!(matches!(i.press("enter").status, Status::Refused(RefuseReason::Policy { .. })));
        assert!(matches!(
            i.press("shift+delete").status,
            Status::Refused(RefuseReason::Policy { .. })
        ));
        assert_eq!(i.press("ctrl+a").status, Status::Done);
        drop(log);
    }

    #[test]
    fn invalid_chords_are_refused_not_sent() {
        let (mut i, log) = inj();
        assert!(matches!(
            i.press("ctrl+alt+del").status,
            Status::Refused(RefuseReason::Invalid { .. })
        ));
        assert!(matches!(i.press("ctrl+é").status, Status::Refused(RefuseReason::Invalid { .. })));
        assert!(log.lock().unwrap().batches.is_empty());
    }

    #[test]
    fn hold_and_release() {
        let (mut i, log) = inj();
        assert_eq!(i.hold("ctrl+shift").status, Status::Done);
        assert_eq!(log.lock().unwrap().held.vks(), vec![0x11, 0x10]);
        i.release("shift");
        assert_eq!(log.lock().unwrap().held.vks(), vec![0x11]);
        // Our own held ctrl does not count as a foreign modifier for the next action.
        assert_eq!(i.press("a").status, Status::Done);
        drop(i);
        assert!(log.lock().unwrap().held.is_empty(), "drop releases");
    }

    #[test]
    fn foreign_modifier_blocks_typing() {
        let (mut i, log) = inj();
        log.lock().unwrap().snapshot.foreign_modifiers = vec![0xA2];
        assert_eq!(
            i.type_text("a", &TypeOptions::default()).status,
            Status::Refused(RefuseReason::ModifiersDown { vks: vec![0x11] })
        );
    }

    #[test]
    fn paste_saves_sets_and_restores() {
        let (mut i, log) = inj();
        log.lock().unwrap().clipboard = Some("user's own".into());
        let o = i.type_text(
            "long text",
            &TypeOptions {
                via_clipboard: true,
                ..Default::default()
            },
        );
        assert_eq!(o.status, Status::Done);
        let l = log.lock().unwrap();
        assert_eq!(l.clipboard.as_deref(), Some("user's own"));
        let ev = l.all_events();
        let vks: Vec<u16> = ev
            .iter()
            .filter_map(|e| if let InputEvent::Keyboard { vk, .. } = e { Some(*vk) } else { None })
            .collect();
        assert_eq!(vks, vec![0x11, 0x56, 0x56, 0x11]);
        assert!(l.slept >= Duration::from_millis(300));
    }

    #[test]
    fn mouse_click_drag_and_scroll_sequences() {
        let (mut i, log) = inj();
        i.set_restore_pointer(true);
        assert_eq!(i.click(Point::new(960, 540), Button::Left, 2).status, Status::Done);
        {
            let l = log.lock().unwrap();
            let b = &l.batches[0];
            assert_eq!(b.len(), 5);
            assert!(matches!(b[0], InputEvent::Mouse { dx: 32768, dy: 32768, .. }));
            assert_eq!(l.cursor, Point::new(10, 10), "pointer restored");
        }
        assert!(matches!(
            i.click(Point::new(5000, 5), Button::Left, 1).status,
            Status::Refused(RefuseReason::PointOffScreen { .. })
        ));
        log.lock().unwrap().batches.clear();
        let o = i.drag(
            Point::new(100, 100),
            Point::new(300, 100),
            &DragOptions {
                steps: 4,
                duration_ms: 40,
                ..Default::default()
            },
        );
        assert_eq!(o.status, Status::Done);
        let flags: Vec<u32> = log
            .lock()
            .unwrap()
            .all_events()
            .iter()
            .map(|e| if let InputEvent::Mouse { flags, .. } = e { *flags } else { 0 })
            .collect();
        assert_eq!(flags.iter().filter(|f| *f & mf::MOVE != 0).count(), 5);
        assert_eq!(flags[1], mf::LEFTDOWN);
        assert_eq!(*flags.last().unwrap(), mf::LEFTUP);
        log.lock().unwrap().batches.clear();
        assert_eq!(i.scroll(Point::new(10, 10), 0, -2).status, Status::Done);
        assert_eq!(log.lock().unwrap().batches[0][1], InputEvent::mouse(0, 0, -240, mf::WHEEL));
    }

    #[test]
    fn an_aborted_drag_lets_go_off_the_source() {
        // R4-14: stopped after the button went down, the drag sends Escape, moves off the source's
        // rectangle and only then lets go: never over the source, which would click it.
        let (mut i, log) = inj();
        let stop = i.stop_signal();
        // move, down, then two steps; the stop trips after the 4th batch.
        log.lock().unwrap().trip_after = Some((4, stop.clone()));
        let o = i.drag(
            Point::new(100, 100),
            Point::new(500, 100),
            &DragOptions {
                steps: 10,
                duration_ms: 100,
                source: Some((0, 0, 300, 300)),
                ..Default::default()
            },
        );
        assert_eq!(o.status, Status::Stopped);
        let l = log.lock().unwrap();
        assert!(l.held.is_empty());
        let n = l.batches.len();
        let env = crate::mouse::MouseEnv {
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            swapped: false,
        };
        assert!(
            l.batches
                .iter()
                .any(|b| b.first() == Some(&InputEvent::key(0x1B, 0x01, false, false)))
        );
        assert_eq!(l.batches[n - 2], vec![crate::mouse::move_event(Point::new(300, 100), &env)]);
        assert_eq!(l.batches[n - 1], vec![InputEvent::mouse(0, 0, 0, mf::LEFTUP)]);
        drop(l);
        stop.trip(StopSource::Programmatic);
    }

    #[test]
    fn a_drag_shorter_than_the_threshold_is_refused() {
        // R4-1: ends closer than the system drag distance would be a click on the source.
        let (mut i, log) = inj();
        let o = i.drag(Point::new(100, 100), Point::new(103, 102), &DragOptions::default());
        assert!(matches!(o.status, Status::Refused(RefuseReason::Invalid { .. })), "{o:?}");
        assert!(log.lock().unwrap().batches.is_empty(), "nothing went out");
    }

    #[test]
    fn release_points_are_off_the_source() {
        let src = Some((0, 0, 300, 300));
        assert_eq!(release_point(Point::new(400, 10), Point::new(500, 10), src), Point::new(400, 10));
        assert_eq!(release_point(Point::new(100, 100), Point::new(500, 100), src), Point::new(300, 100));
        assert_eq!(release_point(Point::new(100, 100), Point::new(50, 50), src), Point::new(100, -2));
        assert_eq!(
            release_point(Point::new(100, 100), Point::new(500, 100), None),
            Point::new(100, 100)
        );
    }

    #[test]
    fn a_drag_whose_pointer_cannot_be_read_is_cancelled() {
        // R4-14: no pointer position before the drop: the drag is cancelled, never dropped.
        let (mut i, log) = inj();
        log.lock().unwrap().no_cursor = true;
        let o = i.drag(
            Point::new(100, 100),
            Point::new(500, 100),
            &DragOptions {
                steps: 2,
                duration_ms: 10,
                ..Default::default()
            },
        );
        assert!(matches!(o.status, Status::Partial { .. }), "{o:?}");
        assert!(log.lock().unwrap().held.is_empty());
    }

    #[test]
    fn r5_9_an_aborted_drag_moves_off_the_source_from_the_real_pointer() {
        // The user brings the pointer back over the source during the drag; the drag is cancelled
        // at the drop check. The move off the source starts from where the pointer really is.
        let src = Some((0, 0, 300, 300));
        let (mut i, log) = inj();
        log.lock().unwrap().user_moves_after = Some((5, Point::new(100, 100)));
        let o = i.drag(
            Point::new(100, 100),
            Point::new(500, 100),
            &DragOptions {
                steps: 4,
                duration_ms: 40,
                source: src,
                ..Default::default()
            },
        );
        assert!(matches!(o.status, Status::Partial { .. }), "{o:?}");
        let env = log.lock().unwrap().env.unwrap_or(crate::backend::DRY_ENV);
        let off = crate::mouse::move_event(release_point(Point::new(100, 100), Point::new(500, 100), src), &env);
        assert!(
            log.lock().unwrap().all_events().contains(&off),
            "the pointer was moved off the source from where it really was"
        );
        // The user's hand held it there, so the outcome says the release may have clicked it.
        assert!(o.note.as_deref().is_some_and(|n| n.contains("over the source")), "{o:?}");
        assert!(log.lock().unwrap().held.is_empty());
    }

    #[test]
    fn a_drop_needs_the_real_pointer_on_the_drop_point() {
        // H4: the user moves the mouse during the drag; the drop is cancelled, the button released.
        let (mut i, log) = inj();
        log.lock().unwrap().user_moves_after = Some((5, Point::new(700, 700)));
        let o = i.drag(
            Point::new(100, 100),
            Point::new(500, 100),
            &DragOptions {
                steps: 4,
                duration_ms: 40,
                ..Default::default()
            },
        );
        assert!(matches!(o.status, Status::Partial { .. } | Status::Refused(_)), "{o:?}");
        assert!(log.lock().unwrap().held.is_empty());
    }

    #[test]
    fn a_pinned_generation_survives_no_resume() {
        // R3-3B: an operation pinned to its start generation does not go on after a stop and a
        // resume that happened between two of its calls.
        let (mut i, log) = inj();
        let stop = i.stop_signal();
        let g = stop.generation();
        i.pin_generation(Some(g));
        assert_eq!(i.type_text("ab", &TypeOptions::default()).status, Status::Done);
        stop.trip(StopSource::Programmatic);
        assert!(stop.reset_if(g + 1));
        let before = log.lock().unwrap().batches.len();
        assert_eq!(i.type_text("cd", &TypeOptions::default()).status, Status::Stopped);
        assert_eq!(i.press("enter").status, Status::Stopped);
        assert!(matches!(i.click(Point::new(50, 50), Button::Left, 1).status, Status::Stopped));
        let sent: usize = log.lock().unwrap().batches[before..].iter().map(|b| b.len()).sum();
        assert_eq!(sent, 0, "nothing went out after the resume");
        i.pin_generation(None);
        assert_eq!(i.press("a").status, Status::Done);
    }

    #[test]
    fn paste_leaves_a_newer_copy_alone() {
        let (mut i, log) = inj();
        {
            let mut l = log.lock().unwrap();
            l.clipboard = Some("user's own".into());
            l.copy_on_sleep = Some("copied meanwhile".into());
        }
        let o = i.type_text(
            "long text",
            &TypeOptions {
                via_clipboard: true,
                ..Default::default()
            },
        );
        assert_eq!(o.status, Status::Done);
        assert_eq!(log.lock().unwrap().clipboard.as_deref(), Some("copied meanwhile"));
        assert!(o.note.unwrap_or_default().contains("left as is"));
        assert!(!crate::clipboard::restore_pending(), "nothing left to restore");
    }

    #[test]
    fn focus_check_runs_before_every_chunk() {
        let (mut i, log) = inj();
        let mut calls = 0;
        i.set_focus_check(Some(Box::new(move || {
            calls += 1;
            if calls > 2 {
                Err("keyboard focus moved to a password field".into())
            } else {
                Ok(())
            }
        })));
        let o = i.type_text(
            "abcdefghijkl",
            &TypeOptions {
                chunk_chars: 3,
                chunk_delay_ms: 0,
                ..Default::default()
            },
        );
        assert!(matches!(
            o.status,
            Status::Partial {
                sent: 6,
                total: 12,
                reason: RefuseReason::Policy { .. }
            }
        ));
        assert_eq!(log.lock().unwrap().batches.len(), 2);
        // And before a key press.
        i.set_focus_check(Some(Box::new(|| Err("password field".into()))));
        assert!(matches!(i.press("a").status, Status::Refused(RefuseReason::Policy { .. })));
        assert_eq!(log.lock().unwrap().batches.len(), 2);
    }

    #[test]
    fn a_stop_during_the_slow_focus_check_sends_nothing_more() {
        // HN-8: the focus check is the slow UI Automation query. A stop that lands while it runs
        // must be seen before SendInput, even when the check itself then passes.
        let (mut i, log) = inj();
        let stop = i.stop_signal();
        let s2 = stop.clone();
        let mut calls = 0;
        i.set_focus_check(Some(Box::new(move || {
            calls += 1;
            if calls == 2 {
                s2.trip(StopSource::Programmatic);
            }
            Ok(())
        })));
        let o = i.type_text(
            "abcdefghi",
            &TypeOptions {
                chunk_chars: 3,
                chunk_delay_ms: 0,
                ..Default::default()
            },
        );
        assert_eq!(o.status, Status::Stopped);
        assert_eq!(o.sent, 3);
        assert_eq!(log.lock().unwrap().batches.len(), 1);
        stop.reset();
        // Same for a key press and a click.
        let s3 = stop.clone();
        i.set_focus_check(Some(Box::new(move || {
            s3.trip(StopSource::Programmatic);
            Ok(())
        })));
        assert_eq!(i.press("a").status, Status::Stopped);
        stop.reset();
        i.set_focus_check(None);
        let s4 = stop.clone();
        i.set_target(Target::Any);
        i.set_point_check(Some(Box::new(move |_, _| {
            s4.trip(StopSource::Programmatic);
            Ok(())
        })));
        assert_eq!(i.click(Point::new(10, 10), Button::Left, 1).status, Status::Stopped);
        assert_eq!(log.lock().unwrap().batches.len(), 1, "nothing after the first chunk");
    }

    #[test]
    fn a_resume_does_not_revive_work_started_before_the_stop() {
        // HN-5: a stop and a resume between two chunks leave the flag clear, but the generation
        // moved on, so the rest of the text is not sent.
        let (mut i, log) = inj();
        let stop = i.stop_signal();
        let s2 = stop.clone();
        let mut calls = 0;
        i.set_focus_check(Some(Box::new(move || {
            calls += 1;
            if calls == 2 {
                s2.trip(StopSource::Programmatic);
                s2.reset();
            }
            Ok(())
        })));
        let o = i.type_text(
            "abcdef",
            &TypeOptions {
                chunk_chars: 3,
                chunk_delay_ms: 0,
                ..Default::default()
            },
        );
        assert_eq!(o.status, Status::Stopped);
        assert_eq!(log.lock().unwrap().batches.len(), 1);
        // New work after the resume runs.
        i.set_focus_check(None);
        assert_eq!(i.type_text("xy", &TypeOptions::default()).status, Status::Done);
    }

    fn arc(c: (f64, f64), r: f64, ms: u64) -> GestureSpec {
        GestureSpec::new(
            Shape::Arc {
                c: gesture::Pt::new(c.0, c.1),
                rx: r,
                ry: r,
                start_deg: 0.0,
                sweep_deg: 366.0,
            },
            ms,
        )
    }

    #[test]
    fn a_gesture_presses_follows_its_schedule_and_releases() {
        let (mut i, log) = inj();
        i.set_target(Target::Window(1)).set_restore_pointer(true);
        let spec = arc((960.0, 540.0), 200.0, 700);
        let px = spec.pixels();
        let o = i.gesture(&spec);
        assert_eq!(o.status, Status::Done, "{o:?}");
        assert_eq!((o.sent, o.total), (px.len(), px.len()));
        let l = log.lock().unwrap();
        let ev = l.all_events();
        let env = crate::backend::DRY_ENV;
        // Move to the start, press, every later point in order, release.
        assert_eq!(ev[0], crate::mouse::move_event(px[0].1, &env));
        assert!(matches!(ev[1], InputEvent::Mouse { flags, .. } if flags == mf::LEFTDOWN));
        let moves: Vec<Point> = ev[2..ev.len() - 1]
            .iter()
            .map(|e| match e {
                InputEvent::Mouse { dx, dy, flags, .. } if flags & mf::ABSOLUTE != 0 => crate::mouse::denormalize((*dx, *dy), &env),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(moves, px[1..].iter().map(|p| p.1).collect::<Vec<_>>());
        assert!(matches!(ev.last(), Some(InputEvent::Mouse { flags, .. }) if *flags == mf::LEFTUP));
        // Each point waited for its own time on the schedule.
        assert_eq!(l.paced, px[1..].iter().map(|p| p.0).collect::<Vec<_>>());
        assert!(l.held.is_empty());
        assert_eq!(l.cursor, Point::new(10, 10), "pointer restored");
        // 240 Hz over 700 ms, repeats dropped: well over 120 points a second.
        assert!(px.len() > 120, "{}", px.len());
    }

    #[test]
    fn a_stop_during_a_gesture_lets_go_at_once() {
        let (mut i, log) = inj();
        i.set_target(Target::Window(1));
        let stop = i.stop_signal();
        // move, down, then 20 points; the stop trips after the 22nd batch.
        log.lock().unwrap().trip_after = Some((22, stop.clone()));
        let o = i.gesture(&arc((500.0, 500.0), 150.0, 700));
        assert_eq!(o.status, Status::Stopped);
        let l = log.lock().unwrap();
        assert!(l.held.is_empty(), "the button is up");
        assert_eq!(l.batches.len(), 23, "nothing moved after the stop but the release");
        assert_eq!(l.batches.last().unwrap(), &vec![InputEvent::mouse(0, 0, 0, mf::LEFTUP)]);
        drop(l);
        stop.reset();
    }

    #[test]
    fn a_gesture_off_screen_or_off_target_never_presses() {
        let (mut i, log) = inj();
        i.set_target(Target::Window(1));
        assert!(matches!(
            i.gesture(&arc((1900.0, 500.0), 150.0, 300)).status,
            Status::Refused(RefuseReason::PointOffScreen { .. })
        ));
        log.lock().unwrap().snapshot.point_owner = Some(5);
        assert!(matches!(
            i.gesture(&arc((900.0, 500.0), 150.0, 300)).status,
            Status::Refused(RefuseReason::PointNotOnTarget { .. })
        ));
        assert!(
            log.lock()
                .unwrap()
                .all_events()
                .iter()
                .all(|e| !matches!(e, InputEvent::Mouse { flags, .. } if flags & mf::LEFTDOWN != 0))
        );
    }

    #[test]
    fn a_hold_presses_in_place_for_its_time() {
        let (mut i, log) = inj();
        i.set_target(Target::Window(1));
        let o = i.gesture(&GestureSpec::new(Shape::Hold(gesture::Pt::new(300.0, 200.0)), 800));
        assert_eq!(o.status, Status::Done);
        let l = log.lock().unwrap();
        assert_eq!(l.all_events().len(), 3);
        assert!(l.slept >= Duration::from_millis(800));
    }

    #[test]
    fn the_caret_moves_and_selects_by_keys() {
        let (mut i, log) = inj();
        let o = i.caret(20, 3);
        assert_eq!(o.status, Status::Done);
        assert_eq!(o.sent, 24);
        let l = log.lock().unwrap();
        // Two chunks (16 + 8), each checked before it went out.
        assert_eq!(l.batches.len(), 2);
        let downs: Vec<u16> = l
            .all_events()
            .iter()
            .filter_map(|e| match e {
                InputEvent::Keyboard { vk, flags, .. } if flags & kf::KEYUP == 0 => Some(*vk),
                _ => None,
            })
            .collect();
        assert_eq!(&downs[..2], &[0x11, 0x24]);
        assert_eq!(downs.iter().filter(|v| **v == 0x27).count(), 23);
        assert_eq!(downs.iter().filter(|v| **v == 0x10).count(), 3);
        assert!(l.held.is_empty());
    }

    #[test]
    fn point_check_guards_clicks_and_both_ends_of_a_drag() {
        let downs = |log: &Arc<Mutex<DryRunLog>>| {
            log.lock()
                .unwrap()
                .all_events()
                .iter()
                .filter(|e| matches!(e, InputEvent::Mouse { flags, .. } if flags & mf::LEFTDOWN != 0))
                .count()
        };
        let (mut i, log) = inj();
        i.set_target(Target::Any);
        i.set_point_check(Some(Box::new(|_, _| Err("another element is under the pointer".into()))));
        assert!(matches!(i.click(Point::new(10, 10), Button::Left, 1).status, Status::Refused(_)));
        let o = i.drag(Point::new(10, 10), Point::new(200, 200), &DragOptions::default());
        assert!(!matches!(o.status, Status::Done));
        assert_eq!(downs(&log), 0, "the button never went down");
        // The source is right, the drop target is not: the drag is abandoned and the button released.
        i.set_point_check(Some(Box::new(
            |_, dest| if dest { Err("not the drop target".into()) } else { Ok(()) },
        )));
        let o = i.drag(Point::new(10, 10), Point::new(200, 200), &DragOptions::default());
        assert!(!matches!(o.status, Status::Done));
        assert!(log.lock().unwrap().held.is_empty());
    }
}
