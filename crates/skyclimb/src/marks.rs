//! `draw`: marks on screen to show the user things (boxes, rings, arrows, numbered steps, labels,
//! notes, a spotlight), mapped onto skyclimb-overlay's annotation layer.
//!
//! A mark anchored to a ref follows its element. A tracker thread, alive only while anchored marks
//! exist, checks each tracked window's frame every 33 ms (one Win32 call per window) and slides the
//! marks when the window moves; every 400 ms it re-reads the anchored elements through the engine's UIA
//! link when no tool call is using it (a tool call never waits for the tracker beyond one short read),
//! so an element that moved inside its window is followed, one scrolled out of view or a minimised or covered window hides its marks, and an element that is gone removes its mark (the next
//! tool result says `mark m3 gone`). `life: "step"` marks also watch for the user doing the step: focus
//! landing on the element, or its value, toggle, selection or expansion changing.
//!
//! Marks are never drawn on password fields, and text that asks for a password or a code is refused.
//!
//! Marks on a picture (`draw` on `cN`, see `vision`) come here in screen pixels: on a window picture
//! they are relative to the window's frame and follow it; on a display picture they stay where they
//! are drawn. They default to `hold`: until cleared, replaced, or HOLD_MS.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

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
const FRAME_TICK: Duration = Duration::from_millis(33);
const UIA_TICK: Duration = Duration::from_millis(400);
const STEP_TICK: Duration = Duration::from_millis(150);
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
    })
}

/// One live mark.
struct Live {
    id: String,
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
    /// Keys the agent knows as refs, per window, so step notes can name `e9`.
    refs: HashMap<(Hwnd, Key), u64>,
    /// Focused element per window last seen by the step watch.
    focus: HashMap<Hwnd, Key>,
    /// The agent is acting (or just did): changes now are not the user doing a step.
    busy_until: Option<Instant>,
}

fn paint(ov: &Overlay, m: &Live) -> Vec<(AnnotId, Place)> {
    let mut out = Vec::new();
    let mut opts = AnnotOptions::group(GROUP).color(if m.life == Life::Step && m.done { Color::Neutral } else { m.tone });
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
    let opts = AnnotOptions::group(GROUP).color(m.tone);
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
            s.marks.retain_mut(|m| {
                // Explain marks fade on their own clock (speech), not at the next call.
                if m.life == Life::Turn && m.kind != Kind::Explain {
                    unpaint(ov.as_ref(), m);
                    false
                } else {
                    true
                }
            });
        }
    }

    /// While the agent acts, and for a moment after, the step watch takes changes as the agent's.
    pub fn busy(&self, on: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.busy_until = Some(if on {
                Instant::now() + Duration::from_secs(3600)
            } else {
                Instant::now() + Duration::from_millis(500)
            });
        }
    }

    /// Removes marks by id, or all. Returns how many went.
    pub fn clear(&mut self, ids: Option<&[String]>) -> usize {
        clear_in(&self.state, ids)
    }

    /// What the reply captions read without the engine lock.
    pub fn view(&self) -> View {
        View(self.state.clone())
    }

    /// Everything gone (a stop cleared the overlay).
    pub fn forget(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.marks.clear();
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
        for (sp, res) in specs {
            self.next += 1;
            let id = sp.id.clone().unwrap_or_else(|| format!("m{}", self.next));
            let mut segs = Vec::new();
            let mut links = Vec::new();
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
            };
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
        let anchored = s.marks.iter().any(|m| m.on.anchored());
        if anchored && !s.tracker {
            s.tracker = true;
            let (st, notes, mode, spoke) = (self.state.clone(), self.notes.clone(), self.link.clone(), self.spoke.clone());
            let _ = thread::Builder::new()
                .name("skyclimb-marks".into())
                .spawn(move || track(st, notes, mode, spoke));
        }
        Ok(out)
    }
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
    before - s.marks.len()
}

/// The marks as the reply captions see them: where the agent's latest marks are, and "clear the
/// screen". Never needs the engine lock (a tool call may hold it for a long time).
#[derive(Clone)]
pub struct View(Arc<Mutex<State>>);

impl View {
    /// Screen rects of the visible marks drawn in the last `within`, in the order they were drawn.
    /// Captions and pinned marks are left out.
    pub fn recent(&self, within: Duration) -> Vec<[i32; 4]> {
        let Ok(s) = self.0.lock() else { return Vec::new() };
        s.marks
            .iter()
            .filter(|m| m.hidden.is_none() && m.life != Life::Pin && !matches!(m.on, On::Caption) && m.born.elapsed() <= within)
            .map(|m| m.screen())
            .filter(|r| r[2] > r[0] && r[3] > r[1])
            .collect()
    }

    /// Takes every mark away ("clear the screen"). Returns how many went.
    pub fn clear_all(&self) -> usize {
        clear_in(&self.0, None)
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

/// Is the element's centre covered by another app's window? Our own overlay never counts.
fn covered(hwnd: Hwnd, r: [i32; 4]) -> bool {
    let (cx, cy) = ((r[0] + r[2]) / 2, (r[1] + r[3]) / 2);
    let top = win32::root_window_at_physical(cx, cy);
    if top == 0 || top == hwnd {
        return false;
    }
    let pid = win32::window_pid(top);
    pid != std::process::id() && pid != win32::window_pid(hwnd)
}

/// The tracker: runs while anchored marks exist, then exits.
fn track(state: Arc<Mutex<State>>, notes: Arc<Mutex<Vec<String>>>, link: link::Shared, spoke: Arc<std::sync::atomic::AtomicU64>) {
    let mut last_uia = Instant::now() - UIA_TICK;
    let mut last_step = Instant::now();
    loop {
        thread::sleep(FRAME_TICK);
        let Ok(mut s) = state.lock() else { return };
        let ov = s.ov.clone();
        // Flash marks end with their ttl, hold marks with theirs.
        s.marks
            .retain(|m| m.life != Life::Flash || m.born.elapsed() < Duration::from_millis(FLASH_MS as u64));
        prune(&mut s);
        // Explain marks: 8 s, or 4 s after the pop-up stops speaking, whichever comes first.
        let spoken = spoke.load(std::sync::atomic::Ordering::SeqCst);
        let ov0 = s.ov.clone();
        s.marks.retain_mut(|m| {
            if m.kind != Kind::Explain {
                return true;
            }
            if spoken != m.spoke0 {
                m.spoke0 = spoken;
                let soon = Instant::now() + Duration::from_millis(EXPLAIN_AFTER_SPEECH_MS);
                m.expire = Some(m.expire.map_or(soon, |e| e.min(soon)));
            }
            if m.expire.is_some_and(|e| Instant::now() >= e) {
                unpaint(ov0.as_ref(), m);
                return false;
            }
            true
        });
        if !s.marks.iter().any(|m| m.on.anchored()) {
            s.tracker = false;
            return;
        }
        // Window gone, minimised or moved.
        let mut gone: Vec<String> = Vec::new();
        for m in s.marks.iter_mut().filter(|m| m.on.anchored()) {
            if !win32::is_window(m.hwnd) {
                unpaint(ov.as_ref(), m);
                gone.push(format!("mark {} gone (window closed)", m.id));
                continue;
            }
            let min = win32::is_minimized(m.hwnd);
            let frame = win32::frame_bounds(m.hwnd)
                .or_else(|| win32::window_rect(m.hwnd))
                .unwrap_or(m.frame);
            if frame != m.frame && !min {
                m.frame = frame;
                if m.hidden.is_none() {
                    move_to(ov.as_ref(), m);
                }
            }
            let want_hidden = if min {
                Some("minimized")
            } else if m.hidden == Some("offscreen") {
                Some("offscreen")
            } else if covered(m.hwnd, m.screen()) {
                Some("covered")
            } else {
                None
            };
            if want_hidden != m.hidden {
                if want_hidden.is_some() {
                    unpaint(ov.as_ref(), m);
                } else if let Some(o) = &ov {
                    m.annots = paint(o, m);
                }
                m.hidden = want_hidden;
            }
        }
        s.marks.retain(|m| !m.on.anchored() || win32::is_window(m.hwnd));
        for g in gone {
            note(&notes, g);
        }
        // Elements: followed, hidden when scrolled away, removed when gone.
        let steps = s.marks.iter().any(|m| m.life == Life::Step && !m.done);
        let due_uia = last_uia.elapsed() >= UIA_TICK;
        let due_step = steps && last_step.elapsed() >= STEP_TICK;
        if !(due_uia || due_step) {
            continue;
        }
        let targets: Vec<(String, Hwnd, Key, Option<Key>)> = s
            .marks
            .iter()
            .filter_map(|m| match &m.on {
                On::El(_, k) if due_uia || (m.life == Life::Step && !m.done) => Some((m.id.clone(), m.hwnd, k.clone(), m.ckey.clone())),
                _ => None,
            })
            .collect();
        // Windows to watch for focus, for the step watch (from full reads only, when there are steps).
        let hs: Vec<Hwnd> = if steps {
            let mut v: Vec<Hwnd> = s.marks.iter().filter(|m| m.life == Life::Step && !m.done).map(|m| m.hwnd).collect();
            v.dedup();
            v
        } else {
            Vec::new()
        };
        drop(s);
        // A tool call is using UI Automation: try again on the next tick.
        let mut guard = match link.try_lock() {
            Ok(g) => g,
            Err(_) => continue,
        };
        let w: &mut Link = &mut guard;
        if due_uia {
            last_uia = Instant::now();
        }
        if due_step {
            last_step = Instant::now();
        }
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
        // Focus per window, for the step watch (from full reads only, when there are steps).
        let mut focus_now: HashMap<Hwnd, (Key, String)> = HashMap::new();
        {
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
        }
        drop(guard);
        let Ok(mut s) = state.lock() else { return };
        let ov = s.ov.clone();
        let agent = s.busy_until.is_some_and(|t| Instant::now() < t);
        let mut removed: Vec<String> = Vec::new();
        let mut msgs: Vec<String> = Vec::new();
        for (id, r, cont) in fresh {
            let Some(m) = s.marks.iter_mut().find(|m| m.id == id) else {
                continue;
            };
            match r {
                Ok(n) => {
                    let rel = offset(n.rect, -m.frame[0], -m.frame[1]);
                    let off = n.offscreen || n.rect[2] <= n.rect[0];
                    // Scrolled away wins over covered: the chevron says where it went.
                    if off && matches!(m.hidden, None | Some("covered")) {
                        unpaint(ov.as_ref(), m);
                        m.hidden = Some("offscreen");
                    } else if !off && m.hidden == Some("offscreen") {
                        m.hidden = None;
                        m.rel = rel;
                        unchevron(ov.as_ref(), m);
                        if let Some(o) = &ov {
                            m.annots = paint(o, m);
                        }
                    } else if !off && rel != m.rel {
                        m.rel = rel;
                        if m.hidden.is_none() {
                            move_to(ov.as_ref(), m);
                        }
                    }
                    if off
                        && m.hidden == Some("offscreen")
                        && let Some((ck, cr)) = cont
                    {
                        m.ckey = Some(ck);
                        let el = if n.rect[2] > n.rect[0] && n.rect[3] > n.rect[1] {
                            n.rect
                        } else {
                            m.screen()
                        };
                        // Drawn only where the container can be seen.
                        let show = !covered(m.hwnd, cr);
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
                            unpaint(ov.as_ref(), m);
                            if let Some(o) = &ov {
                                m.annots = paint(o, m);
                            }
                        }
                    }
                }
                Err(true) => {
                    unpaint(ov.as_ref(), m);
                    msgs.push(format!("mark {} gone", m.id));
                    removed.push(id);
                }
                Err(false) => {}
            }
        }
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
        s.marks.retain(|m| !removed.contains(&m.id));
        drop(s);
        for m in msgs {
            note(&notes, m);
        }
    }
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
