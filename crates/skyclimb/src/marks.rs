//! `draw`: marks on screen to show the user things (boxes, rings, arrows, numbered steps, labels,
//! notes, a spotlight), mapped onto skyclimb-overlay's annotation layer.
//!
//! Every mark is bound to what it was drawn on (see `bind`), and a tracker thread, alive only while
//! bound marks or a reply card bound to a window exist, keeps it there. The tracker waits on window
//! events (`sys::winevent::Hooks`, hooked only for the processes of windows that have marks) and does
//! nothing while nothing moves:
//!
//! - A mark on a ref follows its element. A window move slides it at once; a scroll, a layout change
//!   or a focus change in its window re-reads the element through the engine's UIA link when no tool
//!   call is using it (a tool call never waits for the tracker beyond one short read), so it follows,
//!   hides while scrolled out of view (a chevron shows where it went) or covered, and goes when the
//!   element, its window or its page (address bar, tab) goes or the window is minimised (the next tool
//!   result says `mark m3 gone (...)`). `life: "step"` marks also watch for the user doing the step:
//!   focus landing on the element, or its value, toggle, selection or expansion changing.
//! - A mark by picture or window pixels is bound to the window that was under it when the picture was
//!   taken, and to its title (the page or document). It moves with the window, and goes when the title,
//!   the address bar or the selected tab changes, the window scrolls under it, is resized, minimised,
//!   closed, or covered at that point. While such marks exist and the overlay is kept out of captures,
//!   the pixels under them are compared every PIXEL_TICK, for content that changes without an event.
//! - A reply card goes with the mark it is about, and a card about no mark goes when the window it
//!   answered about changes page or another window comes to the front.
//!
//! Marks are never drawn on password fields, and text that asks for a password or a code is refused.
//!
//! Marks on a picture (`draw` on `cN`, see `vision`) come here in screen pixels: on a window picture
//! they are relative to the window's frame; on a display picture `Spec::under` names the window that
//! was under them. They default to `hold`: until cleared, replaced, or HOLD_MS.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Binding records and the decisions made on window events.
#[path = "bind.rs"]
pub mod bind;

use crate::sys::winevent::{self, Msg};

use serde_json::Value;
use skyclimb_overlay::{
    Anchor, AnnotId, AnnotOptions, Clear, Color, Geom, HighlightStyle, Overlay, Rect, Shape, Side, TargetState, TextPos,
};

use crate::approve::asks_for_secret;
use crate::link::{self, Link};
use crate::outline::{Key, quote, role};
use crate::sys::uia::{Fresh, Node};
use crate::sys::win32::{self, Hwnd};

pub const MAX_MARKS: usize = 12;
pub const MAX_PINNED: usize = 4;
const GROUP: &str = "marks";
const FLASH_MS: u32 = 2500;
/// Windows of processes that could not be hooked are looked at this often.
const POLL_TICK: Duration = Duration::from_millis(400);
/// Pixels under picture marks are compared this often.
const PIXEL_TICK: Duration = Duration::from_millis(400);
/// The pop-up's end of speech is looked for this often while explain marks are up.
const EXPLAIN_TICK: Duration = Duration::from_millis(250);
/// A tool call holds the UIA link: try the element reads again this much later.
const LINK_RETRY: Duration = Duration::from_millis(50);
/// How long a `hold` mark (the default on a picture) stays.
pub const HOLD_MS: u32 = 90_000;

pub fn rect(r: [i32; 4]) -> Option<Rect> {
    (r[2] > r[0] && r[3] > r[1]).then_some(Rect {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    })
}

fn offset(r: [i32; 4], dx: i32, dy: i32) -> [i32; 4] {
    [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Box,
    Ring,
    Arrow,
    Step,
    Label,
    Note,
    Spot,
    /// A thin line under the element, or under a phrase of its text.
    Underline,
    /// The element ringed, a callout with its name and the text, and thin connectors to up to three
    /// related controls with short tags. Fades 4 s after the pop-up stops speaking, or after 8 s.
    Explain,
    /// A hand-drawn ring around the rect, with a margin.
    Circle,
    /// A hand-drawn ellipse that fits the rect.
    Ellipse,
    /// A soft fill with an outline (yellow unless a tone is given).
    Highlight,
    /// A numbered dot centred on the rect (or point).
    Marker,
}

/// Explain marks: how long they stay, and after the pop-up finished speaking.
const EXPLAIN_MS: u64 = 8000;
const EXPLAIN_AFTER_SPEECH_MS: u64 = 4000;
pub const MAX_LINKS: usize = 3;

impl Kind {
    fn parse(s: &str) -> Result<Kind, String> {
        Ok(match s {
            "box" => Kind::Box,
            "ring" => Kind::Ring,
            "arrow" => Kind::Arrow,
            "step" => Kind::Step,
            "label" => Kind::Label,
            "note" => Kind::Note,
            "spot" => Kind::Spot,
            "underline" => Kind::Underline,
            "explain" => Kind::Explain,
            "circle" => Kind::Circle,
            "ellipse" => Kind::Ellipse,
            "highlight" => Kind::Highlight,
            "marker" => Kind::Marker,
            o => {
                return Err(format!(
                    "unknown kind {o:?} (box, ring, circle, ellipse, highlight, marker, arrow, step, label, note, spot, underline, explain)"
                ));
            }
        })
    }
    fn name(self) -> &'static str {
        match self {
            Kind::Box => "box",
            Kind::Ring => "ring",
            Kind::Arrow => "arrow",
            Kind::Step => "step",
            Kind::Label => "label",
            Kind::Note => "note",
            Kind::Spot => "spot",
            Kind::Underline => "underline",
            Kind::Explain => "explain",
            Kind::Circle => "circle",
            Kind::Ellipse => "ellipse",
            Kind::Highlight => "highlight",
            Kind::Marker => "marker",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Life {
    Flash,
    Turn,
    Pin,
    /// A step the user is to do: completes when they do it.
    Step,
    /// Until cleared, replaced or HOLD_MS (the default for marks on a picture).
    Hold,
}

/// Where a mark is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum On {
    /// An element: (ref, key).
    El(u64, Key),
    /// A rect relative to the window's frame.
    Rel([i32; 4]),
    /// A rect on the screen (a display picture): stays where it is.
    Screen([i32; 4]),
    /// No anchor: a caption on the primary monitor.
    Caption,
}

impl On {
    /// Follows a window (the tracker watches it).
    fn anchored(&self) -> bool {
        matches!(self, On::El(..) | On::Rel(_))
    }
}

/// A mark as the agent asked for it, validated.
#[derive(Debug, Clone)]
pub struct Spec {
    pub id: Option<String>,
    pub kind: Kind,
    pub on: OnArg,
    pub text: Option<String>,
    pub n: Option<u32>,
    pub tone: Color,
    pub life: Life,
    /// Explain: related controls (ref, short tag).
    pub links: Vec<(u64, String)>,
    /// An arrow from a point to a point: from x, y, to x, y, in the same pixels as `on`.
    pub line: Option<[i32; 4]>,
    /// On a display picture: the window that was under the mark when the picture was taken.
    pub under: Option<Under>,
}

/// A window under a display picture's mark at capture time, with its frame then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Under {
    pub hwnd: Hwnd,
    pub frame: [i32; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnArg {
    Ref(u64),
    /// Relative to the window's frame.
    Rect([i32; 4]),
    /// Screen pixels (a display picture).
    Screen([i32; 4]),
    None,
}

fn tone(s: &str) -> Result<Color, String> {
    Ok(match s {
        "info" => Color::Accent,
        "warn" => Color::Warning,
        "go" => Color::Success,
        "plain" => Color::Neutral,
        o => return Err(format!("unknown tone {o:?} (info, warn, go, plain)")),
    })
}

/// Whole numbers from a JSON array (fractions rounded), each within 20000.
fn numbers(a: &[Value]) -> Option<Vec<i64>> {
    let n: Vec<i64> = a.iter().filter_map(|v| v.as_f64()).map(|f| f.round() as i64).collect();
    (n.len() == a.len() && n.iter().all(|x| x.abs() <= 20_000)).then_some(n)
}

/// A point `[x, y]`.
fn point(v: Option<&Value>, what: &str) -> Result<Option<(i32, i32)>, String> {
    match v {
        None => Ok(None),
        Some(Value::Array(a)) if a.len() == 2 => match numbers(a) {
            Some(n) => Ok(Some((n[0] as i32, n[1] as i32))),
            None => Err(format!("{what}: [x,y], two whole numbers")),
        },
        Some(_) => Err(format!("{what}: [x,y], two whole numbers")),
    }
}

/// Parses and checks one mark. Pure, so it is unit tested.
pub fn parse(v: &Value) -> Result<Spec, String> {
    parse_in(v, false)
}

/// Parses one mark; `picture`: on a capture, where `on` may be a point `[x,y]`, an arrow may go
/// `from` a point `to` a point, and marks hold by default.
pub fn parse_in(v: &Value, picture: bool) -> Result<Spec, String> {
    let m = v.as_object().ok_or("a mark must be an object")?;
    const KEYS: &[&str] = &["kind", "on", "text", "n", "tone", "life", "id", "links", "from", "to"];
    if let Some(k) = m.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(format!("unknown mark field {k:?}"));
    }
    let kind = Kind::parse(m.get("kind").and_then(Value::as_str).ok_or("mark needs kind")?)?;
    let mut on = match m.get("on") {
        None => OnArg::None,
        Some(Value::String(s)) if !picture => OnArg::Ref(crate::session::parse_ref(s)?),
        Some(Value::Array(a)) if a.len() == 4 => {
            let n = numbers(a).filter(|n| n[2] > 0 && n[3] > 0);
            let Some(n) = n else {
                return Err("on [x,y,w,h]: four whole numbers, w and h above 0".into());
            };
            let (x, y, w, h) = (n[0] as i32, n[1] as i32, n[2] as i32, n[3] as i32);
            OnArg::Rect([x, y, x + w, y + h])
        }
        Some(p @ Value::Array(a)) if picture && a.len() == 2 => {
            let (x, y) = point(Some(p), "on")?.unwrap_or_default();
            OnArg::Rect([x, y, x + 1, y + 1])
        }
        Some(_) if picture => return Err("on: [x,y,w,h] or [x,y] in the picture's pixels".into()),
        Some(_) => return Err("on: a ref such as \"e12\" or [x,y,w,h] in window pixels".into()),
    };
    let line = match (point(m.get("from"), "from")?, point(m.get("to"), "to")?) {
        (None, None) => None,
        (Some(f), Some(t)) if kind == Kind::Arrow => {
            if on == OnArg::None {
                on = OnArg::Rect([f.0.min(t.0), f.1.min(t.1), f.0.max(t.0) + 1, f.1.max(t.1) + 1]);
            }
            Some([f.0, f.1, t.0, t.1])
        }
        _ if kind != Kind::Arrow => return Err("from and to: only on an arrow".into()),
        _ => return Err("an arrow needs both from [x,y] and to [x,y]".into()),
    };
    let text = m
        .get("text")
        .and_then(Value::as_str)
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    if let Some(t) = &text {
        if t.chars().count() > 120 {
            return Err("text: at most 120 characters".into());
        }
        if asks_for_secret(t) {
            return Err("text asks for a password or a code: never shown".into());
        }
    }
    let life = match m
        .get("life")
        .and_then(Value::as_str)
        .unwrap_or(if picture { "hold" } else { "turn" })
    {
        "flash" => Life::Flash,
        "turn" => Life::Turn,
        "pin" => Life::Pin,
        "step" => Life::Step,
        "hold" => Life::Hold,
        o => return Err(format!("unknown life {o:?} (flash, turn, pin, step, hold)")),
    };
    let n = m.get("n").and_then(Value::as_u64).map(|n| n.clamp(1, 99) as u32);
    let id = m.get("id").and_then(Value::as_str).map(|s| s.trim().to_string());
    if let Some(i) = &id
        && (i.is_empty() || i.len() > 12 || !i.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
    {
        return Err("id: 1 to 12 letters, digits, _ or -".into());
    }
    let mut links = Vec::new();
    if let Some(v) = m.get("links") {
        if kind != Kind::Explain {
            return Err("links: only on explain".into());
        }
        let a = v.as_array().ok_or("links: a list of [\"eN\", \"tag\"]")?;
        if a.len() > MAX_LINKS {
            return Err(format!("links: at most {MAX_LINKS}"));
        }
        for l in a {
            let (r, t) = match l {
                Value::Array(p) if p.len() == 2 => (p[0].as_str(), p[1].as_str()),
                Value::Object(o) => (o.get("on").and_then(Value::as_str), o.get("text").and_then(Value::as_str)),
                _ => (None, None),
            };
            let (Some(r), Some(t)) = (r, t) else {
                return Err("links: each one [\"eN\", \"tag\"]".into());
            };
            let t = t.trim();
            if t.chars().count() > 30 {
                return Err("links: tags of at most 30 characters".into());
            }
            if asks_for_secret(t) {
                return Err("links: a tag asks for a password or a code".into());
            }
            links.push((crate::session::parse_ref(r)?, t.to_string()));
        }
    }
    if kind == Kind::Explain && (text.is_none() || !matches!(on, OnArg::Ref(_))) {
        return Err("explain needs on: a ref and text".into());
    }
    if matches!(kind, Kind::Label | Kind::Note) && text.is_none() {
        return Err(format!("{} needs text", kind.name()));
    }
    if on == OnArg::None && kind != Kind::Note {
        return Err(format!("{} needs on", kind.name()));
    }
    if life == Life::Step && !matches!(on, OnArg::Ref(_)) {
        return Err("life step needs on: a ref (the element the user is to use)".into());
    }
    Ok(Spec {
        id,
        kind,
        on,
        text,
        n,
        tone: m
            .get("tone")
            .and_then(Value::as_str)
            .map(tone)
            .transpose()?
            .unwrap_or(if kind == Kind::Highlight { Color::Warning } else { Color::Accent }),
        life,
        links,
        line,
        under: None,
    })
}

/// One live mark.
struct Live {
    id: String,
    /// The overlay's dismiss set: the mark's id, or one shared by steps and arrows drawn together.
    set: String,
    kind: Kind,
    text: Option<String>,
    n: u32,
    tone: Color,
    life: Life,
    hwnd: Hwnd,
    on: On,
    /// Element or rect relative to the window frame's top left.
    rel: [i32; 4],
    frame: [i32; 4],
    /// Overlay ids, each with how it follows the element.
    annots: Vec<(AnnotId, Place)>,
    /// Underline: text runs, relative to the element's top left. Empty: the element's bottom edge.
    segs: Vec<[i32; 4]>,
    /// Scrolled out of view: the chevron at the edge of the scroll container, its anchor and direction,
    /// and the container's key.
    chev: Vec<AnnotId>,
    chev_at: Option<(i32, i32, &'static str)>,
    ckey: Option<Key>,
    hidden: Option<&'static str>,
    born: Instant,
    /// Step marks: the element's state when the mark was drawn, to see the user act on it.
    baseline: Option<Seen>,
    done: bool,
    label: String,
    /// Explain: related controls relative to the frame, with tags.
    links: Vec<([i32; 4], String)>,
    /// Explain: when it fades, and the spoken-end count when it was drawn.
    expire: Option<Instant>,
    spoke0: u64,
    /// An arrow between two points: from x, y, to x, y, relative like `rel`.
    line: Option<[i32; 4]>,
    /// Hold marks: when they go.
    until: Option<Instant>,
    /// The window's process, and the process drawing the content under the mark when it differs (a
    /// packaged app's frame and its content): both are hooked, and neither counts as covering it.
    pid: u32,
    pids: Vec<u32>,
    /// The window's title when drawn (its page or document).
    title: String,
    /// Picture marks: the pixels under the mark when drawn (or after it last moved).
    sig: Option<bind::Sig>,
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

impl Live {
    fn screen(&self) -> [i32; 4] {
        offset(self.rel, self.frame[0], self.frame[1])
    }

    /// The underline segments on screen: (from, to).
    fn lines(&self) -> Vec<((i32, i32), (i32, i32))> {
        let r = self.screen();
        if self.segs.is_empty() {
            return vec![((r[0], r[3] + 1), (r[2], r[3] + 1))];
        }
        self.segs
            .iter()
            .map(|s| ((r[0] + s[0], r[1] + s[3] + 1), (r[0] + s[2], r[1] + s[3] + 1)))
            .collect()
    }
}

/// How an annotation follows its element when it moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Rect,
    /// A point just below the element (box_text).
    Below,
    /// Underline segment `i`.
    Seg(usize),
    /// Explain connector `i`: (element, related control).
    Link(usize),
    /// An arrow from one point to another.
    Line,
    /// A label at an arrow's tail.
    From,
}

#[derive(Default)]
struct State {
    marks: Vec<Live>,
    ov: Option<Overlay>,
    tracker: bool,
    /// The overlay reports the user's crosses to `on_dismissed`.
    dismiss_hooked: bool,
    /// Keys the agent knows as refs, per window, so step notes can name `e9`.
    refs: HashMap<(Hwnd, Key), u64>,
    /// Focused element per window last seen by the step watch.
    focus: HashMap<Hwnd, Key>,
    /// The agent is acting (or just did): changes now are not the user doing a step.
    busy_until: Option<Instant>,
    /// The running tracker's queue.
    wake: Option<Sender<Msg>>,
    /// What a tracker needs, set by the engine's `Marks`.
    ctx: Option<Ctx>,
    /// The reply card on screen and what it is bound to.
    reply: Option<Reply>,
}

/// What the tracker thread needs from the engine.
#[derive(Clone)]
struct Ctx {
    notes: Arc<Mutex<Vec<String>>>,
    link: link::Shared,
    spoke: Arc<std::sync::atomic::AtomicU64>,
}

/// A reply card: the mark it is about, else the window it answered about (0: none) and that window's
/// title then, and when it fades.
struct Reply {
    card: AnnotId,
    about: Option<String>,
    hwnd: Hwnd,
    pid: u32,
    title: String,
    until: Instant,
    /// Where the mark it is about was when last seen.
    at: Option<[i32; 4]>,
}

/// Sends the tracker a message, if one runs.
fn poke(s: &State, m: Msg) {
    if let Some(w) = &s.wake {
        let _ = w.send(m);
    }
}

/// Starts the tracker when something needs it and none runs.
fn ensure_tracker(state: &Arc<Mutex<State>>, s: &mut State) {
    let needed = s.marks.iter().any(|m| m.on.anchored()) || s.reply.is_some();
    if s.tracker || !needed {
        return;
    }
    let Some(ctx) = s.ctx.clone() else { return };
    let (tx, rx) = channel::<Msg>();
    let st = state.clone();
    let tx2 = tx.clone();
    if thread::Builder::new()
        .name("skyclimb-marks".into())
        .spawn(move || track(st, ctx, tx2, rx))
        .is_ok()
    {
        s.tracker = true;
        s.wake = Some(tx);
    }
}

/// After marks went: the card about one of them goes too, and the tracker looks again.
fn settle(s: &mut State) {
    follow_reply(s);
    poke(s, Msg::Wake);
}

/// Takes the reply card away.
fn drop_reply(s: &mut State) {
    if let Some(r) = s.reply.take()
        && let Some(ov) = &s.ov
    {
        let _ = ov.clear(Clear::Id(r.card));
    }
}

/// Every drawing of a mark (and its chevron) carries the mark's dismiss set, so the user's cross
/// takes the whole mark; a flash is gone before anyone could press one.
fn dismiss_opts(m: &Live, o: AnnotOptions) -> AnnotOptions {
    if m.life == Life::Flash {
        o.keep()
    } else {
        o.dismiss_as(m.set.clone())
    }
}

/// The dismiss set of each mark drawn in one call: its own id, except that the numbered steps and
/// the arrows drawn together share one set (one cross takes the walk-through). Pure, so it is tested.
pub fn sets(marks: &[(String, Kind, Life)], shared: &str) -> Vec<String> {
    let walk = |k: Kind, l: Life| k == Kind::Step || l == Life::Step || k == Kind::Arrow;
    let together = marks.iter().filter(|(_, k, l)| walk(*k, *l)).count() > 1;
    marks
        .iter()
        .map(|(id, k, l)| if together && walk(*k, *l) { shared.to_string() } else { id.clone() })
        .collect()
}

/// The marks the user took away: every one with "Clear all", else those whose set was dismissed.
pub fn dismissed(marks: &[(String, String)], sets: &[String], all: bool) -> Vec<String> {
    marks
        .iter()
        .filter(|(_, set)| all || sets.contains(set))
        .map(|(id, _)| id.clone())
        .collect()
}

/// The user pressed a cross (or "Clear all"): the marks are already off screen, so they leave the
/// list (with their bindings, and the hooks with the tracker) without another overlay call.
fn on_dismissed(state: &std::sync::Weak<Mutex<State>>, notes: &Arc<Mutex<Vec<String>>>, d: skyclimb_overlay::Dismissed) {
    let Some(state) = state.upgrade() else { return };
    let Ok(mut s) = state.lock() else { return };
    let pairs: Vec<(String, String)> = s.marks.iter().map(|m| (m.id.clone(), m.set.clone())).collect();
    let gone = dismissed(&pairs, &d.sets, d.all);
    s.marks.retain(|m| !gone.contains(&m.id));
    if d.all
        || s.reply
            .as_ref()
            .is_some_and(|r| d.ids.contains(&r.card) || r.about.as_ref().is_some_and(|a| gone.contains(a)))
    {
        s.reply = None;
    }
    poke(&s, Msg::Wake);
    drop(s);
    if !gone.is_empty() {
        note(
            notes,
            format!("The user dismissed {}; do not redraw unless asked.", gone.join(", ")),
        );
    }
}

fn paint(ov: &Overlay, m: &Live) -> Vec<(AnnotId, Place)> {
    let mut out = Vec::new();
    let mut opts = dismiss_opts(
        m,
        AnnotOptions::group(GROUP).color(if m.life == Life::Step && m.done { Color::Neutral } else { m.tone }),
    );
    if m.life == Life::Flash {
        opts = opts.ttl(FLASH_MS.saturating_sub(m.born.elapsed().as_millis() as u32).max(200));
    }
    if let Some(u) = m.until {
        opts = opts.ttl((u.saturating_duration_since(Instant::now()).as_millis() as u32).max(200));
    }
    let r = if matches!(m.on, On::Caption) { None } else { rect(m.screen()) };
    let mut push = |x: skyclimb_overlay::Result<AnnotId>, place: Place| {
        if let Ok(id) = x {
            out.push((id, place));
        }
    };
    match (m.kind, r) {
        (Kind::Note, None) => push(
            ov.box_text(m.text.clone().unwrap_or_default(), TextPos::Caption(None), opts.clone()),
            Place::Rect,
        ),
        (Kind::Note, Some(r)) => {
            let (cx, _) = r.center();
            push(
                ov.box_text(m.text.clone().unwrap_or_default(), TextPos::At(cx, r.bottom + 8), opts.clone()),
                Place::Below,
            );
        }
        (_, None) => {}
        (Kind::Label, Some(r)) => push(
            ov.label(m.text.clone().unwrap_or_default(), Anchor::Rect(r), Side::Auto, opts.clone()),
            Place::Rect,
        ),
        (Kind::Explain, Some(r)) => {
            push(
                ov.annotate(
                    Shape::Target {
                        rect: r,
                        state: TargetState::Active,
                        n: None,
                    },
                    opts.clone(),
                ),
                Place::Rect,
            );
            let others: Vec<Rect> = m
                .links
                .iter()
                .filter_map(|(lr, _)| rect(offset(*lr, m.frame[0], m.frame[1])))
                .collect();
            for (i, (lr, tag)) in m.links.iter().enumerate() {
                if let Some(to) = rect(offset(*lr, m.frame[0], m.frame[1])) {
                    push(
                        ov.annotate(
                            Shape::Connector {
                                from: r,
                                to,
                                tag: tag.clone(),
                            },
                            opts.clone(),
                        ),
                        Place::Link(i),
                    );
                }
            }
            let name = m
                .label
                .split_once(' ')
                .map_or(m.label.as_str(), |x| x.1)
                .trim_matches('"')
                .to_string();
            push(
                ov.annotate(
                    Shape::Callout {
                        text: m.text.clone().unwrap_or_default(),
                        rect: r,
                        avoid: others,
                        tag: (!name.is_empty()).then_some(name),
                    },
                    opts.clone().delay(skyclimb_overlay::tokens::CALLOUT_DELAY_MS),
                ),
                Place::Rect,
            );
        }
        (Kind::Arrow, Some(_)) if m.line.is_some() => {
            let [fx, fy, tx, ty] = m.line.unwrap_or_default();
            let (dx, dy) = (m.frame[0], m.frame[1]);
            push(ov.arrow((fx + dx, fy + dy), (tx + dx, ty + dy), opts.clone()), Place::Line);
            if let Some(t) = &m.text {
                push(
                    ov.label(t.clone(), Anchor::Point(fx + dx, fy + dy), Side::Auto, opts.clone()),
                    Place::From,
                );
            }
        }
        (Kind::Underline, Some(_)) => {
            for (i, (a, b)) in m.lines().into_iter().enumerate() {
                push(ov.line(a, b, opts.clone()), Place::Seg(i));
            }
        }
        (k, Some(r)) => {
            match k {
                Kind::Box => push(ov.highlight(r, HighlightStyle::Outline, opts.clone()), Place::Rect),
                Kind::Ring => push(ov.circle(r, opts.clone()), Place::Rect),
                Kind::Arrow => push(ov.arrow_to(r, Side::Auto, opts.clone()), Place::Rect),
                Kind::Spot => push(ov.spotlight(&[r], opts.clone()), Place::Rect),
                Kind::Circle => push(ov.circle(r, opts.clone()), Place::Rect),
                Kind::Ellipse => push(ov.annotate(Shape::Circle { rect: r, enclose: false }, opts.clone()), Place::Rect),
                Kind::Highlight => push(
                    ov.annotate(
                        Shape::Highlight {
                            rect: r,
                            style: HighlightStyle::Outline,
                            fill: true,
                        },
                        opts.clone(),
                    ),
                    Place::Rect,
                ),
                Kind::Marker => {
                    let (cx, cy) = r.center();
                    push(ov.marker(m.n, cx, cy, opts.clone()), Place::Rect);
                }
                _ => {
                    let style = if m.life == Life::Step && !m.done {
                        HighlightStyle::Pulse
                    } else {
                        HighlightStyle::Outline
                    };
                    push(ov.highlight(r, style, opts.clone()), Place::Rect);
                    push(ov.badge(m.n, r, opts.clone()), Place::Rect);
                }
            }
            if let Some(t) = &m.text {
                push(ov.label(t.clone(), Anchor::Rect(r), Side::Auto, opts.clone()), Place::Rect);
            }
        }
    }
    out
}

/// Where the chevron goes for an element outside its scroll container: (x, y, direction) at the edge
/// nearest the element. Pure, so it is unit tested.
fn chevron_anchor(cont: [i32; 4], el: [i32; 4]) -> (i32, i32, &'static str) {
    let (cx, cy) = ((el[0] + el[2]) / 2, (el[1] + el[3]) / 2);
    let mid = |lo: i32, hi: i32, v: i32| if hi - lo > 24 { v.clamp(lo + 12, hi - 12) } else { (lo + hi) / 2 };
    let dir = if cy < cont[1] {
        "up"
    } else if cy > cont[3] {
        "down"
    } else if cx < cont[0] {
        "left"
    } else if cx > cont[2] {
        "right"
    } else {
        // Inside the container's box but not shown: the nearest edge.
        let d = [
            (cy - cont[1], "up"),
            (cont[3] - cy, "down"),
            (cx - cont[0], "left"),
            (cont[2] - cx, "right"),
        ];
        d.iter().min_by_key(|x| x.0).map(|x| x.1).unwrap_or("down")
    };
    match dir {
        "up" => (mid(cont[0], cont[2], cx), cont[1] + 4, dir),
        "down" => (mid(cont[0], cont[2], cx), cont[3] - 4, dir),
        "left" => (cont[0] + 4, mid(cont[1], cont[3], cy), dir),
        _ => (cont[2] - 4, mid(cont[1], cont[3], cy), dir),
    }
}

/// The two strokes of a small chevron with its tip at (x, y), pointing `dir`.
fn chevron_lines(x: i32, y: i32, dir: &str) -> [((i32, i32), (i32, i32)); 2] {
    const S: i32 = 7;
    let (a, b) = match dir {
        "up" => ((x - S, y + S), (x + S, y + S)),
        "down" => ((x - S, y - S), (x + S, y - S)),
        "left" => ((x + S, y - S), (x + S, y + S)),
        _ => ((x - S, y - S), (x - S, y + S)),
    };
    [(a, (x, y)), (b, (x, y))]
}

fn unchevron(ov: Option<&Overlay>, m: &mut Live) {
    if let Some(ov) = ov {
        for id in m.chev.drain(..) {
            let _ = ov.clear(Clear::Id(id));
        }
    }
    m.chev.clear();
    m.chev_at = None;
}

/// The chevron for an element scrolled out of `cont`, redrawn only when it moves or `show` changes.
/// With `show` false (the container is covered) only its place is kept.
fn chevron(ov: Option<&Overlay>, m: &mut Live, cont: [i32; 4], el: [i32; 4], show: bool) {
    let at = chevron_anchor(cont, el);
    if m.chev_at == Some(at) && m.chev.is_empty() != show {
        return;
    }
    unchevron(ov, m);
    m.chev_at = Some(at);
    let Some(ov) = ov.filter(|_| show) else { return };
    let opts = dismiss_opts(m, AnnotOptions::group(GROUP).color(m.tone));
    for (a, b) in chevron_lines(at.0, at.1, at.2) {
        if let Ok(id) = ov.line(a, b, opts.clone()) {
            m.chev.push(id);
        }
    }
}

fn unpaint(ov: Option<&Overlay>, m: &mut Live) {
    if let Some(ov) = ov {
        for (id, _) in m.annots.drain(..) {
            let _ = ov.clear(Clear::Id(id));
        }
    }
    m.annots.clear();
    unchevron(ov, m);
}

fn move_to(ov: Option<&Overlay>, m: &Live) {
    let (Some(ov), Some(r)) = (ov, rect(m.screen())) else { return };
    let segs = m.lines();
    for (id, place) in &m.annots {
        let g = match place {
            Place::Below => Geom::Point(r.center().0, r.bottom + 8),
            Place::Rect => Geom::Rect(r),
            Place::Seg(i) => match segs.get(*i) {
                Some((a, b)) => Geom::Points(vec![*a, *b]),
                None => continue,
            },
            Place::Link(i) => match m.links.get(*i).and_then(|(lr, _)| rect(offset(*lr, m.frame[0], m.frame[1]))) {
                Some(to) => Geom::Rects(vec![r, to]),
                None => continue,
            },
            Place::Line => match m.line {
                Some([fx, fy, tx, ty]) => {
                    let (dx, dy) = (m.frame[0], m.frame[1]);
                    Geom::Points(vec![(fx + dx, fy + dy), (tx + dx, ty + dy)])
                }
                None => continue,
            },
            Place::From => match m.line {
                Some([fx, fy, ..]) => Geom::Point(fx + m.frame[0], fy + m.frame[1]),
                None => continue,
            },
        };
        let _ = ov.update(*id, g);
    }
}

pub struct Marks {
    state: Arc<Mutex<State>>,
    notes: Arc<Mutex<Vec<String>>>,
    /// Counts `guide spoke-end` from the pop-up (explain marks fade after it).
    pub(crate) spoke: Arc<std::sync::atomic::AtomicU64>,
    next: u32,
    /// The engine's UIA link; the tracker uses it between tool calls.
    link: link::Shared,
}

/// What `draw` needs about one anchored element, resolved by the engine.
pub struct Resolved {
    pub r: u64,
    pub key: Key,
    pub node: Node,
    /// Underline: screen rects of the phrase (None: the element's bottom edge).
    pub segs: Option<Vec<[i32; 4]>>,
    /// Explain: screen rects of the related controls, with tags.
    pub links: Vec<([i32; 4], String)>,
}

impl Marks {
    pub fn new(notes: Arc<Mutex<Vec<String>>>, link: link::Shared) -> Marks {
        Marks {
            state: Arc::default(),
            notes,
            spoke: Arc::default(),
            next: 0,
            link,
        }
    }

    /// Lights numbered mark `n` in the accent and turns the other numbered marks neutral (a spoken answer
    /// that refers to several places in turn).
    pub fn light(&mut self, n: u32) -> String {
        let Ok(s) = self.state.lock() else {
            return "marks unavailable".into();
        };
        let Some(ov) = s.ov.clone() else { return "no marks".into() };
        let mut hit = 0;
        for m in s.marks.iter().filter(|m| m.kind == Kind::Step || m.life == Life::Step) {
            let c = if m.n == n {
                hit += 1;
                Color::Accent
            } else {
                Color::Neutral
            };
            for (id, _) in &m.annots {
                let _ = ov.recolor(*id, c);
            }
        }
        if hit == 0 {
            format!("no mark numbered {n}")
        } else {
            format!("lit {n}")
        }
    }

    /// Clears `turn` marks (start of every act, batch and draw).
    pub fn end_turn(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            let ov = s.ov.clone();
            let before = s.marks.len();
            s.marks.retain_mut(|m| {
                // Explain marks fade on their own clock (speech), not at the next call.
                if m.life == Life::Turn && m.kind != Kind::Explain {
                    unpaint(ov.as_ref(), m);
                    false
                } else {
                    true
                }
            });
            if s.marks.len() != before {
                settle(&mut s);
            }
        }
    }

    /// While the agent acts, and for a moment after, the step watch takes changes as the agent's.
    /// When it is done, the marked elements are read again (its action may have moved them).
    pub fn busy(&self, on: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.busy_until = Some(if on {
                Instant::now() + Duration::from_secs(3600)
            } else {
                Instant::now() + Duration::from_millis(500)
            });
            if !on {
                poke(&s, Msg::Acted);
            }
        }
    }

    fn ctx(&self) -> Ctx {
        Ctx {
            notes: self.notes.clone(),
            link: self.link.clone(),
            spoke: self.spoke.clone(),
        }
    }

    /// Removes marks by id, or all. Returns how many went.
    pub fn clear(&mut self, ids: Option<&[String]>) -> usize {
        clear_in(&self.state, ids)
    }

    /// What the reply captions read without the engine lock.
    pub fn view(&self) -> View {
        if let Ok(mut s) = self.state.lock() {
            s.ctx = Some(self.ctx());
        }
        View(self.state.clone())
    }

    /// Everything gone (a stop cleared the overlay).
    pub fn forget(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.marks.clear();
            s.reply = None;
            poke(&s, Msg::Wake);
        }
    }

    pub fn list(&self) -> String {
        let Ok(mut s) = self.state.lock() else { return String::new() };
        prune(&mut s);
        let mut out = String::new();
        for m in &s.marks {
            let on = match &m.on {
                On::El(r, _) => format!("e{r}"),
                On::Rel(_) => "rect".into(),
                On::Screen(_) => "screen".into(),
                On::Caption => "caption".into(),
            };
            let r = m.screen();
            let _ = write!(out, "{} {} {on}", m.id, m.kind.name());
            if !matches!(m.on, On::Caption) {
                let _ = write!(out, " at [{},{},{},{}]", r[0], r[1], r[2] - r[0], r[3] - r[1]);
            }
            match (m.hidden, m.life, m.done) {
                (Some(why), ..) => {
                    let _ = write!(out, " hidden ({why})");
                    if let Some((.., dir)) = m.chev_at {
                        let _ = write!(out, " chevron {dir}");
                    }
                }
                (None, Life::Step, true) => out.push_str(" done"),
                _ => {}
            }
            out.push('\n');
        }
        out
    }

    /// Adds marks for one window. `resolved` holds the anchored elements, in the order of `specs`
    /// that have a ref. Checks the limits before drawing anything.
    pub fn add(
        &mut self,
        ov: Option<Overlay>,
        hwnd: Hwnd,
        specs: Vec<(Spec, Option<Resolved>)>,
        refs: HashMap<Key, u64>,
    ) -> Result<String, String> {
        let ov = ov.ok_or("the overlay is not available, so nothing can be drawn")?;
        // Marks on a display picture have no window: their rects are the screen's.
        let frame = if hwnd == 0 {
            [0; 4]
        } else {
            win32::frame_bounds(hwnd)
                .or_else(|| win32::window_rect(hwnd))
                .ok_or("window rect unavailable")?
        };
        let mut s = self.state.lock().map_err(|_| "marks state poisoned")?;
        prune(&mut s);
        s.ov = Some(ov.clone());
        s.ctx = Some(self.ctx());
        for (k, r) in refs {
            s.refs.insert((hwnd, k), r);
        }
        // Replaced ids do not count against the limits.
        let replacing: Vec<String> = specs.iter().filter_map(|(sp, _)| sp.id.clone()).collect();
        let keep = s.marks.iter().filter(|m| !replacing.contains(&m.id)).count();
        let keep_pinned = s.marks.iter().filter(|m| !replacing.contains(&m.id) && m.life == Life::Pin).count();
        if keep + specs.len() > MAX_MARKS {
            return Err(format!("at most {MAX_MARKS} marks on screen ({keep} already); clear some first"));
        }
        let pinned = specs.iter().filter(|(sp, _)| sp.life == Life::Pin).count();
        if keep_pinned + pinned > MAX_PINNED {
            return Err(format!("at most {MAX_PINNED} pinned marks"));
        }
        for (_, res) in &specs {
            if let Some(r) = res
                && r.node.password
            {
                return Err(format!("e{}: marks are never drawn on password fields", r.r));
            }
        }
        let ov2 = s.ov.clone();
        s.marks.retain_mut(|m| {
            if replacing.contains(&m.id) {
                unpaint(ov2.as_ref(), m);
                false
            } else {
                true
            }
        });
        // Numbered targets (their badge sits on the top left corner), on screen: an arrow aimed at
        // that corner ends at an edge instead, so the number stays readable.
        let mut badged: Vec<[i32; 4]> = s.marks.iter().filter(|m| m.kind == Kind::Step).map(|m| m.screen()).collect();
        for (sp, res) in &specs {
            if sp.life == Life::Step || sp.kind == Kind::Step {
                match (&sp.on, res) {
                    (OnArg::Ref(_), Some(r)) => badged.push(r.node.rect),
                    (OnArg::Rect(rc), _) => badged.push(offset(*rc, frame[0], frame[1])),
                    (OnArg::Screen(rc), _) => badged.push(*rc),
                    _ => {}
                }
            }
        }
        let mut specs = specs;
        for (sp, _) in specs.iter_mut() {
            if let Some([fx, fy, tx, ty]) = sp.line {
                let (from, to) = ((fx + frame[0], fy + frame[1]), (tx + frame[0], ty + frame[1]));
                let s = skyclimb_overlay::diag::dpi_at(to.0, to.1) as f32 / 96.0;
                for b in &badged {
                    let Some(r) = rect(*b) else { continue };
                    let end = skyclimb_overlay::arrow_end_clear_of_badge(from, to, r, s);
                    if end != to {
                        sp.line = Some([fx, fy, end.0 - frame[0], end.1 - frame[1]]);
                        break;
                    }
                }
            }
        }
        let mut out = String::new();
        let mut step_n = s.marks.iter().filter(|m| m.life == Life::Step).count() as u32;
        let spoke0 = self.spoke.load(std::sync::atomic::Ordering::SeqCst);
        let pixels_ok = ov.capture_excluded();
        // Ids first: steps and arrows drawn together share one dismiss set.
        let ids: Vec<(String, Kind, Life)> = specs
            .iter()
            .map(|(sp, _)| {
                self.next += 1;
                (sp.id.clone().unwrap_or_else(|| format!("m{}", self.next)), sp.kind, sp.life)
            })
            .collect();
        let call_sets = sets(&ids, &format!("steps-{}", self.next));
        if !s.dismiss_hooked {
            let (weak, notes) = (Arc::downgrade(&self.state), self.notes.clone());
            s.dismiss_hooked = ov.on_dismiss(move |d| on_dismissed(&weak, &notes, d)).is_ok();
        }
        for ((mut sp, res), ((id, ..), set)) in specs.into_iter().zip(ids.into_iter().zip(call_sets)) {
            let mut segs = Vec::new();
            let mut links = Vec::new();
            // A display picture's mark: bound to the window that was under it, relative to its frame.
            let (mut mh, mut frame) = (hwnd, frame);
            if let (OnArg::Screen(rc), Some(u)) = (&sp.on, sp.under)
                && win32::is_window(u.hwnd)
                && !win32::is_minimized(u.hwnd)
                && let Some(now) = win32::frame_bounds(u.hwnd).or_else(|| win32::window_rect(u.hwnd))
            {
                sp.on = OnArg::Rect(offset(*rc, -u.frame[0], -u.frame[1]));
                sp.line = sp
                    .line
                    .map(|[a, b, c, d]| [a - u.frame[0], b - u.frame[1], c - u.frame[0], d - u.frame[1]]);
                (mh, frame) = (u.hwnd, now);
            }
            let (on, rel, label, baseline, hidden) = match (&sp.on, res) {
                (OnArg::Ref(_), Some(r)) => {
                    links = r
                        .links
                        .iter()
                        .map(|(lr, t)| (offset(*lr, -frame[0], -frame[1]), t.clone()))
                        .collect();
                    let rel = offset(r.node.rect, -frame[0], -frame[1]);
                    let label = format!("{} {}", role(r.node.control_type), quote(&r.node.name));
                    let hidden = r.node.offscreen.then_some("offscreen");
                    let el = r.node.rect;
                    segs = r
                        .segs
                        .unwrap_or_default()
                        .into_iter()
                        .map(|s| [s[0] - el[0], s[1] - el[1], s[2] - el[0], s[3] - el[1]])
                        .collect();
                    (On::El(r.r, r.key), rel, label, Some(seen(&r.node)), hidden)
                }
                (OnArg::Rect(rc), _) => (On::Rel(*rc), *rc, String::new(), None, None),
                (OnArg::Screen(rc), _) => (On::Screen(*rc), *rc, String::new(), None, None),
                _ => (On::Caption, [0; 4], String::new(), None, None),
            };
            if sp.life == Life::Step {
                step_n += 1;
            }
            // Markers count up on their own unless numbered.
            let marker_n = if sp.kind == Kind::Marker && sp.n.is_none() {
                Some(s.marks.iter().filter(|m| m.kind == Kind::Marker).count() as u32 + 1)
            } else {
                None
            };
            let mut m = Live {
                id: id.clone(),
                set,
                kind: if sp.life == Life::Step { Kind::Step } else { sp.kind },
                // An underline's text is the phrase it marks, not a label.
                text: if sp.kind == Kind::Underline { None } else { sp.text },
                n: sp.n.or(marker_n).unwrap_or(if sp.life == Life::Step { step_n } else { 1 }),
                tone: sp.tone,
                life: sp.life,
                hwnd,
                on,
                rel,
                frame,
                annots: Vec::new(),
                segs,
                chev: Vec::new(),
                chev_at: None,
                ckey: None,
                hidden,
                born: Instant::now(),
                baseline: if sp.life == Life::Step { baseline } else { None },
                done: false,
                label,
                links,
                expire: (sp.kind == Kind::Explain).then(|| Instant::now() + Duration::from_millis(EXPLAIN_MS)),
                spoke0,
                line: sp.line,
                until: (sp.life == Life::Hold).then(|| Instant::now() + Duration::from_millis(HOLD_MS as u64)),
                pid: 0,
                pids: Vec::new(),
                title: String::new(),
                sig: None,
            };
            m.hwnd = mh;
            if m.on.anchored() {
                m.pid = win32::window_pid(mh);
                m.title = win32::stored_title(mh);
                // The process drawing what is under the mark (a packaged app's content), hooked too.
                let r = m.screen();
                let child = winevent::window_at((r[0] + r[2]) / 2, (r[1] + r[3]) / 2);
                let inner = win32::window_pid(child);
                if child != 0 && inner != 0 && inner != m.pid && inner != std::process::id() && win32::root_of(child) == mh {
                    m.pids.push(inner);
                }
                if matches!(m.on, On::Rel(_)) && pixels_ok {
                    m.sig = signature_at(m.screen());
                }
            }
            if m.hidden.is_none() {
                m.annots = paint(&ov, &m);
            }
            let _ = write!(out, "{id} {}", m.kind.name());
            if let On::El(r, _) = &m.on {
                let _ = write!(out, " e{r}");
            }
            if let Some(h) = m.hidden {
                let _ = write!(out, " (hidden: {h})");
            }
            out.push('\n');
            s.marks.push(m);
        }
        ensure_tracker(&self.state, &mut s);
        // New windows to hook, and a first look at what covers the new marks.
        poke(&s, Msg::Acted);
        Ok(out)
    }
}

/// The pixels around a picture mark as a signature (the overlay is kept out of the capture).
fn signature_at(r: [i32; 4]) -> Option<bind::Sig> {
    let b = crate::sys::capture::screen(bind::sig_area(r)).ok()?;
    bind::signature(&b.px, b.w as usize, b.h as usize)
}

fn clear_in(state: &Arc<Mutex<State>>, ids: Option<&[String]>) -> usize {
    let Ok(mut s) = state.lock() else { return 0 };
    prune(&mut s);
    let ov = s.ov.clone();
    let before = s.marks.len();
    s.marks.retain_mut(|m| {
        if ids.is_none_or(|ids| ids.contains(&m.id)) {
            unpaint(ov.as_ref(), m);
            false
        } else {
            true
        }
    });
    settle(&mut s);
    before - s.marks.len()
}

/// The marks as the reply captions see them: where the agent's latest marks are, and "clear the
/// screen". Never needs the engine lock (a tool call may hold it for a long time).
#[derive(Clone)]
pub struct View(Arc<Mutex<State>>);

impl View {
    /// Ids and screen rects of the visible marks drawn in the last `within`, in the order they were
    /// drawn. Captions and pinned marks are left out.
    pub fn recent_ids(&self, within: Duration) -> Vec<(String, [i32; 4])> {
        let Ok(s) = self.0.lock() else { return Vec::new() };
        s.marks
            .iter()
            .filter(|m| m.hidden.is_none() && m.life != Life::Pin && !matches!(m.on, On::Caption) && m.born.elapsed() <= within)
            .map(|m| (m.id.clone(), m.screen()))
            .filter(|(_, r)| r[2] > r[0] && r[3] > r[1])
            .collect()
    }

    /// Takes every mark away ("clear the screen"). Returns how many went.
    pub fn clear_all(&self) -> usize {
        clear_in(&self.0, None)
    }

    /// Binds the reply card `card` on `ov` to mark `about` (it goes with the mark and follows it), or
    /// with no mark to the front window and its page; it fades after `ttl_ms` in any case.
    pub fn bind_reply(&self, ov: &Overlay, card: AnnotId, about: Option<String>, ttl_ms: u32) {
        let Ok(mut s) = self.0.lock() else { return };
        if s.ov.is_none() {
            s.ov = Some(ov.clone());
        }
        let fg = win32::foreground();
        let hwnd = if about.is_none() && fg != 0 && !win32::is_own_ui_window(fg) && win32::window_pid(fg) != std::process::id() {
            fg
        } else {
            0
        };
        let at = about
            .as_ref()
            .and_then(|id| s.marks.iter().find(|m| &m.id == id))
            .map(|m| m.screen());
        s.reply = Some(Reply {
            card,
            about,
            at,
            hwnd,
            pid: if hwnd != 0 { win32::window_pid(hwnd) } else { 0 },
            title: if hwnd != 0 { win32::stored_title(hwnd) } else { String::new() },
            until: Instant::now() + Duration::from_millis(ttl_ms as u64),
        });
        let st = self.0.clone();
        ensure_tracker(&st, &mut s);
        poke(&s, Msg::Wake);
    }

    /// The reply card was taken away by its owner.
    pub fn unbind_reply(&self) {
        if let Ok(mut s) = self.0.lock() {
            s.reply = None;
            poke(&s, Msg::Wake);
        }
    }
}

/// Drops hold marks whose time is up (the overlay faded them out on its own).
fn prune(s: &mut State) {
    let ov = s.ov.clone();
    s.marks.retain_mut(|m| {
        if m.until.is_some_and(|u| Instant::now() >= u) {
            unpaint(ov.as_ref(), m);
            false
        } else {
            true
        }
    });
}

fn note(notes: &Arc<Mutex<Vec<String>>>, s: String) {
    if let Ok(mut n) = notes.lock() {
        n.push(s);
    }
}

/// What is at the centre of `r` for mark `m`: its own window or app (or skyclimb's overlay or pop-up,
/// or nothing) is fine; anything else covers it.
fn front_at(m: &Live, r: [i32; 4]) -> bind::Event {
    let (cx, cy) = ((r[0] + r[2]) / 2, (r[1] + r[3]) / 2);
    let top = win32::root_window_at_physical(cx, cy);
    let ours = top == 0 || top == m.hwnd || {
        let pid = win32::window_pid(top);
        pid == m.pid || m.pids.contains(&pid) || pid == std::process::id() || win32::is_click_through(top) || win32::is_own_ui_window(top)
    };
    bind::Event::Front { top, ours }
}

/// The mark's binding, when it has one (captions and display marks with no window have none).
fn binding(m: &Live) -> Option<bind::Binding> {
    let anchor = match m.on {
        On::El(..) => bind::Anchor::Element,
        On::Rel(_) => bind::Anchor::Picture,
        _ => return None,
    };
    Some(bind::Binding {
        anchor,
        hwnd: m.hwnd,
        frame: m.frame,
        rel: m.rel,
        title: m.title.clone(),
        hidden: m.hidden,
    })
}

/// Applies `events` to one mark and carries out what they decide. False: the mark went (its
/// annotations are cleared and `msgs` says why). Element reads asked for go into `checks`.
fn feed(ov: Option<&Overlay>, m: &mut Live, events: &[bind::Event], msgs: &mut Vec<String>, checks: &mut HashMap<Hwnd, bool>) -> bool {
    let Some(mut b) = binding(m) else { return true };
    for e in events {
        let d = bind::apply(&mut b, e);
        m.frame = b.frame;
        m.rel = b.rel;
        m.title.clone_from(&b.title);
        m.hidden = b.hidden;
        match d {
            bind::Decision::Keep => {}
            bind::Decision::Check => {
                checks.entry(m.hwnd).or_insert(false);
            }
            bind::Decision::Move(_) => {
                if m.hidden.is_none() {
                    move_to(ov, m);
                }
                m.sig = None;
            }
            bind::Decision::Hide(_) => unpaint(ov, m),
            bind::Decision::Show(_) => {
                unpaint(ov, m);
                if let Some(o) = ov {
                    m.annots = paint(o, m);
                }
                m.sig = None;
            }
            bind::Decision::Remove(why) => {
                unpaint(ov, m);
                msgs.push(format!("mark {} gone ({why})", m.id));
                return false;
            }
        }
    }
    true
}

/// A reply card about a mark follows it, and goes when it hides or goes.
fn follow_reply(s: &mut State) {
    let Some(id) = s.reply.as_ref().and_then(|r| r.about.clone()) else {
        return;
    };
    let at = match s.marks.iter().find(|m| m.id == id) {
        Some(m) if m.hidden.is_none() => m.screen(),
        _ => return drop_reply(s),
    };
    if let Some(r) = s.reply.as_mut()
        && r.at != Some(at)
    {
        r.at = Some(at);
        if let (Some(ov), Some(rc)) = (&s.ov, rect(at)) {
            let _ = ov.update(r.card, Geom::Rect(rc));
        }
    }
}

/// Lifetimes: flash, hold and explain marks, and the reply card. Returns the next deadline.
fn expire(s: &mut State, spoken: u64) -> Option<Instant> {
    let now = Instant::now();
    let flash = Duration::from_millis(FLASH_MS as u64);
    // Flash marks end with their ttl, hold marks with theirs.
    s.marks.retain(|m| m.life != Life::Flash || m.born.elapsed() < flash);
    prune(s);
    // Explain marks: 8 s, or 4 s after the pop-up stops speaking, whichever comes first.
    let ov0 = s.ov.clone();
    s.marks.retain_mut(|m| {
        if m.kind != Kind::Explain {
            return true;
        }
        if spoken != m.spoke0 {
            m.spoke0 = spoken;
            let soon = now + Duration::from_millis(EXPLAIN_AFTER_SPEECH_MS);
            m.expire = Some(m.expire.map_or(soon, |e| e.min(soon)));
        }
        if bind::expired(m.expire, now) {
            unpaint(ov0.as_ref(), m);
            return false;
        }
        true
    });
    // The overlay fades the card on its own.
    if s.reply.as_ref().is_some_and(|r| bind::expired(Some(r.until), now)) {
        s.reply = None;
    }
    follow_reply(s);
    let explain = s.marks.iter().any(|m| m.kind == Kind::Explain);
    bind::earliest(
        s.marks
            .iter()
            .map(|m| if m.life == Life::Flash { Some(m.born + flash) } else { m.until })
            .chain(s.marks.iter().map(|m| m.expire))
            .chain([s.reply.as_ref().map(|r| r.until), explain.then(|| now + EXPLAIN_TICK)]),
    )
}

/// One window's burst of events, applied to its marks and the reply card.
fn window_events(s: &mut State, h: Hwnd, p: &bind::Pending, msgs: &mut Vec<String>, checks: &mut HashMap<Hwnd, bool>) {
    use bind::Event as E;
    let ov = s.ov.clone();
    let mut evs = Vec::new();
    if p.flags.closed || !win32::is_window(h) {
        evs.push(E::Closed(h));
    } else if p.flags.min || win32::is_minimized(h) {
        evs.push(E::Minimized(h));
    } else {
        if (p.flags.frame || p.flags.front)
            && let Some(f) = win32::frame_bounds(h).or_else(|| win32::window_rect(h))
        {
            evs.push(E::Frame(h, f));
        }
        if p.flags.title {
            evs.push(E::Title(h, win32::stored_title(h)));
        }
        if p.flags.page {
            evs.push(E::Page(h));
        }
        if p.flags.scroll {
            if p.whole || p.areas.is_empty() {
                evs.push(E::Scrolled(h, None));
            }
            evs.extend(p.areas.iter().map(|a| E::Scrolled(h, Some(*a))));
        }
    }
    // What is in front may have changed: after a move, or when the window came up.
    let cover = p.flags.front || p.flags.frame;
    s.marks.retain_mut(|m| {
        if m.hwnd != h || !m.on.anchored() {
            return true;
        }
        if !feed(ov.as_ref(), m, &evs, msgs, checks) {
            return false;
        }
        if cover && m.hidden.is_none_or(|w| w == "covered") {
            let e = front_at(m, m.screen());
            return feed(ov.as_ref(), m, &[e], msgs, checks);
        }
        true
    });
    if p.flags.check {
        let f = checks.entry(h).or_insert(false);
        *f |= p.flags.focus;
    }
    // A card about no mark goes when the window it answered about changes page or goes.
    if let Some(r) = &s.reply
        && r.about.is_none()
        && r.hwnd == h
    {
        let gone = evs.iter().any(|e| matches!(e, E::Closed(_) | E::Minimized(_) | E::Page(_)))
            || evs.iter().any(|e| matches!(e, E::Title(_, t) if *t != r.title));
        if gone {
            drop_reply(s);
        }
    }
}

/// The foreground changed: what covers each mark, and whether the card's window is still in front.
fn fronts(s: &mut State, msgs: &mut Vec<String>, checks: &mut HashMap<Hwnd, bool>) {
    use bind::Event as E;
    let ov = s.ov.clone();
    s.marks.retain_mut(|m| {
        if !m.on.anchored() {
            return true;
        }
        let h = m.hwnd;
        let e = if !win32::is_window(h) {
            E::Closed(h)
        } else if win32::is_minimized(h) {
            E::Minimized(h)
        } else if m.hidden.is_none_or(|w| w == "covered") {
            front_at(m, m.screen())
        } else {
            return true;
        };
        feed(ov.as_ref(), m, &[e], msgs, checks)
    });
    if let Some(r) = &s.reply
        && r.about.is_none()
        && r.hwnd != 0
    {
        let fg = win32::foreground();
        let other = fg != 0
            && fg != r.hwnd
            && win32::window_pid(fg) != r.pid
            && win32::window_pid(fg) != std::process::id()
            && !win32::is_own_ui_window(fg);
        if other || !win32::is_window(r.hwnd) || win32::is_minimized(r.hwnd) {
            drop_reply(s);
        }
    }
}

/// The tracker is done: the next mark starts a new one.
fn stop(state: &Arc<Mutex<State>>) {
    if let Ok(mut s) = state.lock() {
        s.tracker = false;
        s.wake = None;
    }
}

/// The tracker: runs while bound marks or a bound reply card exist, then exits (its hooks go with it).
/// It sleeps until a window event, an expiry, or (only while there are picture marks, windows whose
/// process could not be hooked, explain marks or element reads waiting for the UIA link) a short tick.
fn track(state: Arc<Mutex<State>>, ctx: Ctx, tx: Sender<Msg>, rx: Receiver<Msg>) {
    let hooks = winevent::Hooks::start(tx);
    let mut co = bind::Coalesce::default();
    // Windows whose elements are to be read, and whether focus moved in them.
    let mut checks: HashMap<Hwnd, bool> = HashMap::new();
    let mut retry: Option<Instant> = None;
    let mut front_all = false;
    let mut last_pixels = Instant::now();
    let mut last_poll = Instant::now();
    loop {
        let (windows, polled, pictures, next) = {
            let Ok(mut s) = state.lock() else { return };
            let next = expire(&mut s, ctx.spoke.load(std::sync::atomic::Ordering::SeqCst));
            if !(s.marks.iter().any(|m| m.on.anchored()) || s.reply.is_some()) {
                s.tracker = false;
                s.wake = None;
                // Dropping the hooks removes every subscription.
                return;
            }
            let mut windows: HashMap<Hwnd, Vec<u32>> = HashMap::new();
            for m in s.marks.iter().filter(|m| m.on.anchored()) {
                let e = windows.entry(m.hwnd).or_default();
                e.push(m.pid);
                e.extend(&m.pids);
            }
            if let Some(r) = s.reply.as_ref().filter(|r| r.hwnd != 0) {
                windows.entry(r.hwnd).or_default().push(r.pid);
            }
            let mut roots: Vec<Hwnd> = s.marks.iter().filter(|m| matches!(m.on, On::Rel(_))).map(|m| m.hwnd).collect();
            if let Some(r) = s.reply.as_ref().filter(|r| r.hwnd != 0 && r.about.is_none()) {
                roots.push(r.hwnd);
            }
            roots.sort_unstable();
            roots.dedup();
            let pids = bind::wanted(windows.values().flatten().copied());
            let failed = match &hooks {
                Some(hk) => {
                    let f = hk.failed();
                    hk.set(pids, roots);
                    f
                }
                None => pids,
            };
            let polled: Vec<Hwnd> = windows
                .iter()
                .filter(|(_, ps)| ps.iter().any(|p| failed.contains(p)))
                .map(|(h, _)| *h)
                .collect();
            let pictures = s.ov.as_ref().is_some_and(|o| o.capture_excluded())
                && s.marks.iter().any(|m| matches!(m.on, On::Rel(_)) && m.hidden.is_none());
            (windows.into_keys().collect::<HashSet<Hwnd>>(), polled, pictures, next)
        };
        co.retain(|h| windows.contains(&h));
        checks.retain(|h, _| windows.contains(h));
        let now = Instant::now();
        let deadline = bind::earliest([
            co.due_at(),
            next,
            (!checks.is_empty()).then(|| retry.unwrap_or(now)),
            pictures.then(|| last_pixels + PIXEL_TICK),
            (!polled.is_empty()).then(|| last_poll + POLL_TICK),
        ]);
        // Nothing runs while nothing moves.
        let first = match deadline {
            Some(d) => match rx.recv_timeout(d.saturating_duration_since(now)) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return stop(&state),
            },
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return stop(&state),
            },
        };
        let now = Instant::now();
        let all = bind::Flags {
            frame: true,
            check: true,
            front: true,
            title: true,
            ..bind::Flags::default()
        };
        for msg in first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            match msg {
                Msg::Wake => {}
                // After the agent acted (or marks were added): a fresh look at every bound window.
                Msg::Acted => {
                    for &h in &windows {
                        co.push(h, all, None, now);
                    }
                }
                Msg::Event(raw) if raw.event == bind::EVENT_SYSTEM_FOREGROUND => front_all = true,
                Msg::Event(raw) if raw.hwnd != 0 => {
                    // A destroyed window has no root any more.
                    let root = match win32::root_of(raw.hwnd) {
                        0 => raw.hwnd,
                        r => r,
                    };
                    if !windows.contains(&root) {
                        continue;
                    }
                    let f = bind::classify(raw.event, raw.obj, raw.hwnd == root, raw.page);
                    let area = if f.scroll && raw.hwnd != root {
                        win32::window_rect(raw.hwnd)
                    } else {
                        None
                    };
                    co.push(root, f, area, now);
                }
                Msg::Event(_) => {}
            }
        }
        if !polled.is_empty() && now >= last_poll + POLL_TICK {
            last_poll = now;
            for &h in &polled {
                co.push(h, all, None, now);
            }
        }
        let due = co.take(now);
        if !due.is_empty() || front_all {
            let Ok(mut s) = state.lock() else { return };
            let mut msgs = Vec::new();
            for (h, p) in &due {
                window_events(&mut s, *h, p, &mut msgs, &mut checks);
            }
            if front_all {
                front_all = false;
                fronts(&mut s, &mut msgs, &mut checks);
            }
            follow_reply(&mut s);
            drop(s);
            for m in msgs {
                note(&ctx.notes, m);
            }
        }
        if pictures && now >= last_pixels + PIXEL_TICK {
            last_pixels = now;
            pixel_check(&state, &ctx.notes);
        }
        if !checks.is_empty() && retry.is_none_or(|r| now >= r) {
            if check_elements(&state, &ctx, &checks) {
                checks.clear();
                retry = None;
            } else {
                retry = Some(Instant::now() + LINK_RETRY);
            }
        }
    }
}

/// Picture marks whose pixels changed a lot (content that changed without an event) go.
fn pixel_check(state: &Arc<Mutex<State>>, notes: &Arc<Mutex<Vec<String>>>) {
    let items: Vec<(String, [i32; 4], Hwnd, [i32; 4])> = match state.lock() {
        Ok(s) => s
            .marks
            .iter()
            .filter(|m| matches!(m.on, On::Rel(_)) && m.hidden.is_none())
            .map(|m| (m.id.clone(), m.screen(), m.hwnd, m.frame))
            .collect(),
        Err(_) => return,
    };
    // A window that moved since its marks were placed (its move event is still being coalesced):
    // its old spot shows other pixels, which is no reason to drop them. The move comes first.
    let moved = |h: Hwnd, f: [i32; 4]| h != 0 && win32::frame_bounds(h).or_else(|| win32::window_rect(h)).is_some_and(|now| now != f);
    let sigs: Vec<(String, [i32; 4], bind::Sig)> = items
        .into_iter()
        .filter(|(_, _, h, f)| !moved(*h, *f))
        .filter_map(|(id, r, _, _)| signature_at(r).map(|g| (id, r, g)))
        .collect();
    let Ok(mut s) = state.lock() else { return };
    let ov = s.ov.clone();
    let mut msgs = Vec::new();
    let mut unused = HashMap::new();
    s.marks.retain_mut(|m| {
        let Some((_, r, g)) = sigs.iter().find(|x| x.0 == m.id) else {
            return true;
        };
        // It moved while the pixels were read: the next tick.
        if m.screen() != *r {
            return true;
        }
        match m.sig {
            None => {
                m.sig = Some(*g);
                true
            }
            Some(old) if bind::differs(&old, g) => feed(ov.as_ref(), m, &[bind::Event::Pixels], &mut msgs, &mut unused),
            Some(_) => true,
        }
    });
    follow_reply(&mut s);
    drop(s);
    for m in msgs {
        note(notes, m);
    }
}

/// Reads the marked elements of the windows in `checks` (and where focus went, for step marks) and
/// moves, hides, shows or removes their marks. False when a tool call holds the UIA link.
fn check_elements(state: &Arc<Mutex<State>>, ctx: &Ctx, checks: &HashMap<Hwnd, bool>) -> bool {
    let (targets, hs) = {
        let Ok(s) = state.lock() else { return true };
        let targets: Vec<(String, Hwnd, Key, Option<Key>)> = s
            .marks
            .iter()
            .filter(|m| checks.contains_key(&m.hwnd))
            .filter_map(|m| match &m.on {
                On::El(_, k) => Some((m.id.clone(), m.hwnd, k.clone(), m.ckey.clone())),
                _ => None,
            })
            .collect();
        // Windows to read focus in, for the step watch: focus moved there and a step is undone.
        let mut hs: Vec<Hwnd> = s
            .marks
            .iter()
            .filter(|m| m.life == Life::Step && !m.done && checks.get(&m.hwnd) == Some(&true))
            .map(|m| m.hwnd)
            .collect();
        hs.sort_unstable();
        hs.dedup();
        (targets, hs)
    };
    if targets.is_empty() && hs.is_empty() {
        return true;
    }
    // A tool call is using UI Automation: try again shortly.
    let mut guard = match ctx.link.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::WouldBlock) => return false,
        Err(_) => return true,
    };
    let w: &mut Link = &mut guard;
    let mut fresh: Vec<FreshMark> = Vec::new();
    let mut read_windows: HashMap<Hwnd, Option<Vec<Node>>> = HashMap::new();
    for (i, h, k, ck) in targets {
        let f = crate::act::refresh(w, h, &k);
        let r = match f {
            Fresh::Node(n) => Ok(n),
            Fresh::Gone => Err(true),
            Fresh::NotCached | Fresh::Error(_) => {
                // Not remembered by the worker (it restarted, or never read it): one full read, then look it up.
                let nodes = read_windows.entry(h).or_insert_with(|| {
                    crate::act::read(w, h, crate::act::surfaces(h, win32::window_pid(h), None))
                        .ok()
                        .filter(|a| !a.partial)
                        .map(|a| a.nodes)
                });
                match nodes {
                    Some(ns) => crate::act::find(ns, &k).cloned().ok_or(true),
                    None => Err(false),
                }
            }
        };
        // Scrolled out of view: where its scroll container is, for the chevron.
        let cont = match &r {
            Ok(n) if n.offscreen || n.rect[2] <= n.rect[0] => container(w, h, &k, ck.as_ref(), &mut read_windows),
            _ => None,
        };
        fresh.push((i, r, cont));
    }
    // Focus per window, for the step watch.
    let mut focus_now: HashMap<Hwnd, (Key, String)> = HashMap::new();
    for h in hs {
        if let Ok(a) = crate::act::read(w, h, crate::act::surfaces(h, win32::window_pid(h), None))
            && let Some(n) = a.nodes.iter().find(|n| n.focused && !n.runtime_id.is_empty())
        {
            focus_now.insert(
                h,
                (
                    (n.runtime_id.clone(), n.control_type),
                    format!("{} {}", role(n.control_type), quote(&n.name)),
                ),
            );
        }
    }
    drop(guard);
    let Ok(mut s) = state.lock() else { return true };
    let ov = s.ov.clone();
    let agent = s.busy_until.is_some_and(|t| Instant::now() < t);
    let mut removed: Vec<String> = Vec::new();
    let mut msgs: Vec<String> = Vec::new();
    let mut unused = HashMap::new();
    for (id, r, cont) in fresh {
        let Some(m) = s.marks.iter_mut().find(|m| m.id == id) else {
            continue;
        };
        let ev = match &r {
            Ok(n) => bind::Event::Element {
                rect: n.rect,
                offscreen: n.offscreen,
            },
            Err(true) => bind::Event::ElementGone,
            Err(false) => continue,
        };
        if !feed(ov.as_ref(), m, &[ev], &mut msgs, &mut unused) {
            removed.push(id);
            continue;
        }
        let Ok(n) = r else { continue };
        // Moved or back in view: covered there?
        if m.hidden.is_none_or(|w| w == "covered") {
            let e = front_at(m, m.screen());
            if !feed(ov.as_ref(), m, &[e], &mut msgs, &mut unused) {
                removed.push(id);
                continue;
            }
        }
        if m.hidden == Some("offscreen")
            && let Some((ck, cr)) = cont
        {
            m.ckey = Some(ck);
            let el = if n.rect[2] > n.rect[0] && n.rect[3] > n.rect[1] {
                n.rect
            } else {
                m.screen()
            };
            // Drawn only where the container can be seen.
            let show = matches!(front_at(m, cr), bind::Event::Front { ours: true, .. });
            chevron(ov.as_ref(), m, cr, el, show);
        }
        if m.life == Life::Step
            && !m.done
            && let Some(b) = &m.baseline
        {
            let now = seen(&n);
            let acted = (now.focused && !b.focused)
                || now.value != b.value
                || now.toggle != b.toggle
                || now.selected != b.selected
                || now.expand != b.expand;
            if acted && agent {
                m.baseline = Some(now);
            } else if acted {
                m.done = true;
                msgs.push(format!("step {} done by user", m.n));
                if m.hidden.is_none() {
                    unpaint(ov.as_ref(), m);
                    if let Some(o) = &ov {
                        m.annots = paint(o, m);
                    }
                }
            }
        }
    }
    s.marks.retain(|m| !removed.contains(&m.id));
    // Focus that landed somewhere other than the next step.
    for (h, (k, label)) in focus_now {
        let prev = s.focus.insert(h, k.clone());
        if prev.as_ref() == Some(&k) || prev.is_none() || agent {
            continue;
        }
        let next = s
            .marks
            .iter()
            .filter(|m| m.hwnd == h && m.life == Life::Step && !m.done)
            .min_by_key(|m| m.n);
        if let Some(m) = next
            && !matches!(&m.on, On::El(_, mk) if *mk == k)
            && !s
                .marks
                .iter()
                .any(|x| matches!(&x.on, On::El(_, xk) if *xk == k) && x.life == Life::Step)
        {
            let who = s.refs.get(&(h, k.clone())).map(|r| format!("e{r}")).unwrap_or(label);
            let want = match &m.on {
                On::El(r, _) => format!("e{r}"),
                _ => m.label.clone(),
            };
            msgs.push(format!("user clicked {who}, not step {} ({want})", m.n));
        }
    }
    follow_reply(&mut s);
    drop(s);
    for m in msgs {
        note(&ctx.notes, m);
    }
    true
}

/// One mark's re-read: its id, the element (Err(true): gone), and its scroll container when out of view.
type FreshMark = (String, Result<Node, bool>, Option<(Key, [i32; 4])>);

/// The live rect of the scroll container that holds `k`: the remembered one re-read, else found in a
/// full read of the window.
fn container(w: &mut Link, h: Hwnd, k: &Key, known: Option<&Key>, reads: &mut HashMap<Hwnd, Option<Vec<Node>>>) -> Option<(Key, [i32; 4])> {
    if let Some(ck) = known
        && let Fresh::Node(c) = crate::act::refresh(w, h, ck)
        && c.rect[2] > c.rect[0]
        && c.rect[3] > c.rect[1]
        && !c.offscreen
    {
        return Some((ck.clone(), c.rect));
    }
    let nodes = reads
        .entry(h)
        .or_insert_with(|| {
            crate::act::read(w, h, crate::act::surfaces(h, win32::window_pid(h), None))
                .ok()
                .filter(|a| !a.partial)
                .map(|a| a.nodes)
        })
        .as_ref()?;
    scroll_parent(nodes, k)
}

/// The nearest ancestor of `k` that scrolls and is on screen, in a read in document order.
fn scroll_parent(nodes: &[Node], k: &Key) -> Option<(Key, [i32; 4])> {
    let i = nodes.iter().position(|n| n.control_type == k.1 && n.runtime_id == k.0)?;
    let mut d = nodes[i].depth;
    for p in nodes[..i].iter().rev() {
        if p.depth >= d {
            continue;
        }
        d = p.depth;
        if p.has_scroll && !p.offscreen && p.rect[2] > p.rect[0] && p.rect[3] > p.rect[1] {
            return Some(((p.runtime_id.clone(), p.control_type), p.rect));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chevrons_point_at_the_hidden_element() {
        let list = [100, 100, 300, 200];
        assert_eq!(chevron_anchor(list, [110, 20, 290, 40]), (200, 104, "up"));
        assert_eq!(chevron_anchor(list, [110, 400, 290, 420]), (200, 196, "down"));
        assert_eq!(chevron_anchor(list, [10, 150, 30, 170]), (104, 160, "left"));
        // No rect inside: the nearest edge.
        assert_eq!(chevron_anchor(list, [110, 185, 290, 199]).2, "down");
        let [(a, tip), _] = chevron_lines(50, 50, "up");
        assert_eq!((a, tip), ((43, 57), (50, 50)));
    }

    #[test]
    fn finds_the_scroll_container() {
        let n = |depth: u16, id: i32, scroll: bool| Node {
            depth,
            runtime_id: vec![id],
            control_type: 50000,
            has_scroll: scroll,
            rect: [0, 0, 10, 10],
            ..Default::default()
        };
        let nodes = vec![n(0, 1, true), n(1, 2, true), n(2, 3, false), n(1, 4, false), n(2, 5, false)];
        assert_eq!(scroll_parent(&nodes, &(vec![3], 50000)).map(|x| x.0), Some((vec![2], 50000)));
        assert_eq!(scroll_parent(&nodes, &(vec![5], 50000)).map(|x| x.0), Some((vec![1], 50000)));
        assert_eq!(scroll_parent(&nodes, &(vec![1], 50000)), None);
    }

    #[test]
    fn underline_parses() {
        let s = parse(&json!({"kind":"underline","on":"e3","text":"exact phrase"})).unwrap();
        assert_eq!((s.kind, s.text.as_deref()), (Kind::Underline, Some("exact phrase")));
        assert!(parse(&json!({"kind":"underline"})).is_err());
    }

    #[test]
    fn parses_marks() {
        let s = parse(&json!({"kind":"box","on":"e12","text":"Click here","tone":"go","life":"pin","id":"save"})).unwrap();
        assert_eq!(
            (s.kind, s.on, s.life, s.tone),
            (Kind::Box, OnArg::Ref(12), Life::Pin, Color::Success)
        );
        let s = parse(&json!({"kind":"ring","on":[10,20,30,40]})).unwrap();
        assert_eq!(s.on, OnArg::Rect([10, 20, 40, 60]));
        assert_eq!(s.life, Life::Turn);
        assert!(parse(&json!({"kind":"note","text":"Hello"})).is_ok());
        for bad in [
            json!({"kind":"blob","on":"e1"}),
            json!({"kind":"box"}),
            json!({"kind":"label","on":"e1"}),
            json!({"kind":"box","on":"e1","text":"Type your password"}),
            json!({"kind":"box","on":"e1","text":"Enter the code we sent"}),
            json!({"kind":"box","on":[1,2,0,4]}),
            json!({"kind":"step","on":[1,2,3,4],"life":"step"}),
            json!({"kind":"box","on":"e1","tone":"danger"}),
            json!({"kind":"box","on":"e1","id":"has space"}),
            json!({"kind":"box","on":"e1","colour":"red"}),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn steps_and_arrows_drawn_together_share_a_dismiss_set() {
        let m = |id: &str, k: Kind, l: Life| (id.to_string(), k, l);
        let got = sets(
            &[
                m("m1", Kind::Step, Life::Step),
                m("m2", Kind::Arrow, Life::Turn),
                m("m3", Kind::Ring, Life::Turn),
                m("m4", Kind::Box, Life::Step),
            ],
            "steps-4",
        );
        assert_eq!(got, vec!["steps-4", "steps-4", "m3", "steps-4"]);
        // A lone arrow keeps its own id.
        assert_eq!(
            sets(&[m("a", Kind::Arrow, Life::Turn), m("b", Kind::Ring, Life::Turn)], "s"),
            vec!["a", "b"]
        );
    }

    #[test]
    fn dismissed_sets_name_their_marks() {
        let marks = vec![
            ("m1".to_string(), "steps-2".to_string()),
            ("m2".to_string(), "steps-2".to_string()),
            ("m3".to_string(), "m3".to_string()),
        ];
        assert_eq!(dismissed(&marks, &["steps-2".into()], false), vec!["m1", "m2"]);
        assert_eq!(dismissed(&marks, &["other".into()], false), Vec::<String>::new());
        assert_eq!(dismissed(&marks, &[], true).len(), 3);
    }

    #[test]
    fn dismissing_drops_marks_and_bindings_and_says_so() {
        let state = Arc::new(Mutex::new(State::default()));
        let notes: Arc<Mutex<Vec<String>>> = Arc::default();
        let live = |id: &str, set: &str| Live {
            id: id.into(),
            set: set.into(),
            kind: Kind::Ring,
            text: None,
            n: 1,
            tone: Color::Accent,
            life: Life::Pin,
            hwnd: 7,
            on: On::Rel([0, 0, 10, 10]),
            rel: [0, 0, 10, 10],
            frame: [0; 4],
            annots: Vec::new(),
            segs: Vec::new(),
            chev: Vec::new(),
            chev_at: None,
            ckey: None,
            hidden: None,
            born: Instant::now(),
            baseline: None,
            done: false,
            label: String::new(),
            links: Vec::new(),
            expire: None,
            spoke0: 0,
            line: None,
            until: None,
            pid: 1,
            pids: Vec::new(),
            title: String::new(),
            sig: None,
        };
        {
            let mut s = state.lock().unwrap();
            s.marks = vec![live("m1", "m1"), live("m2", "m2")];
        }
        let d = skyclimb_overlay::Dismissed {
            sets: vec!["m1".into()],
            ids: Vec::new(),
            all: false,
        };
        on_dismissed(&Arc::downgrade(&state), &notes, d);
        let s = state.lock().unwrap();
        assert_eq!(s.marks.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["m2"]);
        // The windows still bound are those of the marks left; none once all are gone.
        assert_eq!(bind::wanted(s.marks.iter().map(|m| m.pid)), vec![1]);
        drop(s);
        assert_eq!(
            notes.lock().unwrap().as_slice(),
            ["The user dismissed m1; do not redraw unless asked."]
        );
        on_dismissed(
            &Arc::downgrade(&state),
            &notes,
            skyclimb_overlay::Dismissed {
                all: true,
                ..Default::default()
            },
        );
        let s = state.lock().unwrap();
        assert!(s.marks.is_empty() && s.reply.is_none());
        assert!(bind::wanted(s.marks.iter().map(|m| m.pid)).is_empty());
    }

    #[test]
    fn offsets() {
        assert_eq!(offset([1, 2, 3, 4], 10, -1), [11, 1, 13, 3]);
        assert!(rect([0, 0, 0, 5]).is_none());
    }
}

#[cfg(test)]
mod explain_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn explain_takes_up_to_three_links() {
        let s =
            parse(&json!({"kind":"explain","on":"e4","text":"Applies changes","links":[["e5","turns it on"],{"on":"e6","text":"menu"}]}))
                .unwrap();
        assert_eq!(s.kind, Kind::Explain);
        assert_eq!(s.links, vec![(5, "turns it on".to_string()), (6, "menu".to_string())]);
        assert!(parse(&json!({"kind":"explain","on":"e4","text":"x","links":[["e1","a"],["e2","b"],["e3","c"],["e5","d"]]})).is_err());
        assert!(parse(&json!({"kind":"ring","on":"e4","links":[["e1","a"]]})).is_err());
        assert!(parse(&json!({"kind":"explain","on":"e4"})).is_err(), "explain needs its line");
        assert_eq!(
            parse(&json!({"kind":"step","on":"e4","tone":"plain"})).unwrap().tone,
            Color::Neutral
        );
    }
}
