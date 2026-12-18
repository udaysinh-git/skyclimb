//! skyclimb-overlay: a second, agent-owned pointer drawn over the Windows desktop.
//!
//! skyclimb acts through UI Automation patterns, so the real mouse never moves. This crate draws a
//! separate pointer that glides to each control the agent is about to use and shows a click ring when it
//! acts, so a person can follow along. It is display only: it sends no input, never takes focus, never
//! reads other windows, and by default stays out of screenshots (`WDA_EXCLUDEFROMCAPTURE`).
//!
//! All coordinates are physical screen pixels (per-monitor DPI aware v2), the same space UI Automation
//! bounding rectangles use for a per-monitor aware client.
//!
//! It also draws annotations for teaching: highlights, hand-drawn circles, arrows that end at a control's
//! edge, callout labels, numbered badges, a spotlight, freehand strokes and captions. Each gets an id, can
//! be re-anchored with [`Overlay::update`] when its control moves, and is drawn in its own small layered
//! windows below the pointer, so an annotation costs memory in proportion to what it draws. Nothing
//! redraws while nothing changes. [`preview`] renders the same pictures into memory without a screen.
//!
//! ```no_run
//! use skyclimb_overlay::{Anchor, AnnotOptions, Clear, Geom, HighlightStyle, Overlay, OverlayOptions, Rect, Side};
//! let ov = Overlay::start(OverlayOptions::default())?;
//! let save = Rect::from_xywh(400, 300, 120, 32);
//! let h = ov.highlight(save, HighlightStyle::Pulse, AnnotOptions::group("help"))?;
//! ov.label("Save your changes", Anchor::Rect(save), Side::Auto, AnnotOptions::group("help"))?;
//! ov.update(h, Geom::Rect(Rect::from_xywh(420, 310, 120, 32)))?;
//! ov.clear(Clear::Group("help".into()))?;
//! # Ok::<(), skyclimb_overlay::Error>(())
//! ```
//!
//! ```no_run
//! use skyclimb_overlay::{MoveOptions, Overlay, OverlayOptions, Rect};
//! let ov = Overlay::start(OverlayOptions::default())?;
//! ov.target_rect(Rect::from_xywh(400, 300, 120, 32), MoveOptions::label("Save").wait())?;
//! ov.click_pulse()?;
//! # Ok::<(), skyclimb_overlay::Error>(())
//! ```
#![deny(unsafe_code)]

mod anim;
mod annots;
#[cfg(test)]
mod close_shots;
pub mod dismiss;
mod draw;
#[allow(unsafe_code)]
mod dwtext;
mod engine;
mod gscene;
mod hints_draw;
pub mod preview;
mod raster;
pub mod reply;
#[cfg(test)]
mod reply_shots;
mod scene;
#[allow(unsafe_code)]
mod sys;
mod text;
pub mod tokens;
#[cfg(test)]
mod vision_shots;

pub use dwtext::{font_family, set_font_family};
pub use tokens::Tokens;

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use engine::{ActionKind, Cmd};

/// Read-only helpers used by the demo and benchmarks: monitors, the real pointer, focus, memory, CPU.
pub mod diag {
    pub use crate::sys::{
        MonitorInfo, cursor_pos, dpi_at, foreground_window, monitors, process_cpu, process_memory, set_process_per_monitor_v2, window_pid,
    };
}

/// Longest label shown beside the pointer, in characters. Longer labels are cut with an ellipsis.
pub const MAX_LABEL_CHARS: usize = 40;

/// How quickly the pointer travels. Scales every glide; `Instant` teleports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Speed {
    Deliberate,
    #[default]
    Balanced,
    Fast,
    Instant,
}

impl FromStr for Speed {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Speed, String> {
        match s.to_ascii_lowercase().as_str() {
            "deliberate" | "slow" => Ok(Speed::Deliberate),
            "balanced" | "normal" => Ok(Speed::Balanced),
            "fast" => Ok(Speed::Fast),
            "instant" | "off" => Ok(Speed::Instant),
            _ => Err(format!("unknown speed: {s} (deliberate, balanced, fast, instant)")),
        }
    }
}

/// A screen rectangle in physical pixels, right and bottom exclusive (the UIA `BoundingRectangle` shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }
}

// ---------------------------------------------------------------- annotations

/// Identifies one annotation. Ids are never reused while the overlay runs.
pub type AnnotId = u64;

/// Longest annotation text (labels and captions), in characters. Text wraps to at most three lines.
pub const MAX_TEXT_CHARS: usize = 120;

/// Where an arrow aimed at `to` on `target` should end so its head stays clear of the step number
/// badge on the target's top left corner. Unchanged when it lands away from that corner; otherwise
/// the midpoint of the target edge nearest `from` that is clear of the badge, just outside the edge.
/// `scale` is the monitor's DPI over 96.
pub fn arrow_end_clear_of_badge(from: (i32, i32), to: (i32, i32), target: Rect, scale: f32) -> (i32, i32) {
    let badge = (target.left as f32, target.top as f32);
    let near = |p: (i32, i32), r: f32| ((p.0 as f32 - badge.0).powi(2) + (p.1 as f32 - badge.1).powi(2)).sqrt() < r;
    if !near(to, 30.0 * scale) {
        return to;
    }
    let gap = (6.0 * scale).round() as i32;
    let (cx, cy) = target.center();
    let candidates = [
        (target.left - gap, cy),
        (cx, target.bottom + gap),
        (target.right + gap, cy),
        (cx, target.top - gap),
    ];
    let d2 = |p: &(i32, i32)| ((p.0 - from.0) as i64).pow(2) + ((p.1 - from.1) as i64).pow(2);
    // How close the straight run from `from` to `p` passes the badge (the arrow's last stretch).
    let clearance = |p: &(i32, i32)| {
        let (ax, ay, bx, by) = (from.0 as f32, from.1 as f32, p.0 as f32, p.1 as f32);
        let (vx, vy) = (bx - ax, by - ay);
        let len2 = (vx * vx + vy * vy).max(1.0);
        let k = (((badge.0 - ax) * vx + (badge.1 - ay) * vy) / len2).clamp(0.0, 1.0);
        ((ax + k * vx - badge.0).powi(2) + (ay + k * vy - badge.1).powi(2)).sqrt()
    };
    let clear: Vec<&(i32, i32)> = candidates
        .iter()
        .filter(|p| !near(**p, 26.0 * scale) && clearance(p) >= 22.0 * scale)
        .collect();
    match clear.into_iter().min_by_key(|p| d2(p)) {
        Some(p) => *p,
        // Every way in passes the badge: the one that passes it widest.
        None => candidates
            .iter()
            .max_by(|a, b| clearance(a).total_cmp(&clearance(b)))
            .copied()
            .unwrap_or((cx, target.bottom + gap)),
    }
}

/// The small named palette annotations are drawn from. `Accent` is the pointer colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Color {
    #[default]
    Accent,
    Success,
    Warning,
    Danger,
    Neutral,
}

impl FromStr for Color {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Color, String> {
        match s.to_ascii_lowercase().as_str() {
            "accent" => Ok(Color::Accent),
            "success" => Ok(Color::Success),
            "warning" => Ok(Color::Warning),
            "danger" => Ok(Color::Danger),
            "neutral" => Ok(Color::Neutral),
            _ => Err(format!("unknown color: {s} (accent, success, warning, danger, neutral)")),
        }
    }
}

/// How a highlight draws its outline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HighlightStyle {
    /// A still outline.
    #[default]
    Outline,
    /// The outline breathes gently (opacity only, about 1.6 s per breath).
    Pulse,
    /// A dashed outline whose dashes travel around the rect.
    Marching,
}

impl FromStr for HighlightStyle {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<HighlightStyle, String> {
        match s.to_ascii_lowercase().as_str() {
            "outline" => Ok(HighlightStyle::Outline),
            "pulse" => Ok(HighlightStyle::Pulse),
            "marching" => Ok(HighlightStyle::Marching),
            _ => Err(format!("unknown style: {s} (outline, pulse, marching)")),
        }
    }
}

/// A side of a rect: where an arrow comes from, or where a label sits. `Auto` picks the side with room on
/// that monitor. `above` and `below` parse as `Top` and `Bottom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Side {
    #[default]
    Auto,
    Left,
    Right,
    Top,
    Bottom,
}

impl FromStr for Side {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Side, String> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Ok(Side::Auto),
            "left" => Ok(Side::Left),
            "right" => Ok(Side::Right),
            "top" | "above" => Ok(Side::Top),
            "bottom" | "below" => Ok(Side::Bottom),
            _ => Err(format!("unknown side: {s} (auto, left, right, top/above, bottom/below)")),
        }
    }
}

/// Which corner of a rect a badge is pinned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    /// Centred on the rect: a numbered marker on a point (the rect may be empty).
    Center,
}

impl FromStr for Corner {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Corner, String> {
        match s.to_ascii_lowercase().replace('-', "_").as_str() {
            "top_left" => Ok(Corner::TopLeft),
            "top_right" => Ok(Corner::TopRight),
            "bottom_left" => Ok(Corner::BottomLeft),
            "bottom_right" => Ok(Corner::BottomRight),
            "center" | "centre" => Ok(Corner::Center),
            _ => Err(format!(
                "unknown corner: {s} (top_left, top_right, bottom_left, bottom_right, center)"
            )),
        }
    }
}

/// What a label points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Rect(Rect),
    Point(i32, i32),
}

/// Where free-standing text goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPos {
    /// A caption centred near the bottom of a monitor's work area. `None` is the primary monitor; otherwise
    /// an index into [`diag::monitors`].
    Caption(Option<usize>),
    /// Centred horizontally on the point, with its top edge there.
    At(i32, i32),
}

/// How a guide target is drawn. State is carried by line style and glyph, never by colour alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetState {
    /// The one step to do now: a solid ring hugging the control, which pulses twice.
    #[default]
    Active,
    /// The step after it, or a planned step in a preview: a faint dashed ring.
    Next,
    /// One of several matches, or a match that is not certain: a dashed ring with a question mark.
    Candidate,
    /// The control is there but cannot be used yet: a solid ring in the neutral tone with a slash.
    Disabled,
    /// Done: the ring with a check, shown briefly.
    Done,
    /// The control the user used instead: a cross that shakes once.
    Wrong,
    /// A planned step whose control exists now (preview): a solid thin ring.
    Planned,
}

impl TargetState {
    pub fn name(self) -> &'static str {
        match self {
            TargetState::Active => "active",
            TargetState::Next => "next",
            TargetState::Candidate => "candidate",
            TargetState::Disabled => "disabled",
            TargetState::Done => "done",
            TargetState::Wrong => "wrong",
            TargetState::Planned => "planned",
        }
    }
}

/// What a reply card says: an answer, a question back to the user, a failure, or a one-line status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReplyKind {
    #[default]
    Answer,
    Question,
    Failed,
    Status,
}

/// One annotation's geometry. All coordinates are physical screen pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// A guide target ring hugging `rect`, with an optional step number badge.
    Target { rect: Rect, state: TargetState, n: Option<u32> },
    /// A short callout beside `rect` (right, below, left, above, whichever has room first), never over
    /// `avoid` or the rect itself, on the rect's monitor. `tag` is a small heading such as "Step 2 of 4".
    Callout {
        text: String,
        rect: Rect,
        avoid: Vec<Rect>,
        tag: Option<String>,
    },
    /// An edge wedge with its tip at (x, y), pointing `dir` (where the target is).
    Wedge { x: i32, y: i32, dir: Side },
    /// A compact step list docked beside `near` (a window), clear of `avoid`.
    StepList {
        items: Vec<(String, TargetState)>,
        near: Rect,
        avoid: Vec<Rect>,
    },
    /// A dashed curved path with an arrowhead, for a demonstrated drag.
    Trail { from: (i32, i32), to: (i32, i32) },
    /// Keycap chips with their top left near (x, y), for a demonstrated key press.
    Keys { keys: Vec<String>, x: i32, y: i32 },
    /// A thin connector from one control to a related one, a thin ring on the related one and a short tag.
    Connector { from: Rect, to: Rect, tag: String },
    /// Dim `area` only (a window), leaving rounded holes.
    Scrim { area: Rect, holes: Vec<Rect> },
    /// A rounded outline just outside `rect`, optionally with a soft fill.
    Highlight { rect: Rect, style: HighlightStyle, fill: bool },
    /// A hand-drawn ellipse. `enclose` circles the rect with a margin; otherwise the ellipse fits the rect
    /// (the centre plus radius form).
    Circle { rect: Rect, enclose: bool },
    /// A curved arrow from one point to another.
    Arrow { from: (i32, i32), to: (i32, i32) },
    /// A curved arrow ending at the edge of `rect`. With no `from` the tail goes in free space on `side`.
    ArrowTo { rect: Rect, from: Option<(i32, i32)>, side: Side },
    /// A callout: a text box with a leader line to the anchor, placed on `placement` (`Auto` finds room).
    Label { text: String, anchor: Anchor, placement: Side },
    /// A numbered step marker pinned to a corner of `rect`.
    Badge { n: u32, rect: Rect, corner: Corner },
    /// Dim the monitors holding these rects, leaving a rounded hole around each. No rects dims every monitor.
    Spotlight { rects: Vec<Rect> },
    /// A smoothed freehand line through the points.
    Stroke { points: Vec<(i32, i32)> },
    /// A straight line.
    Line { from: (i32, i32), to: (i32, i32) },
    /// Free-standing text.
    BoxText { text: String, pos: TextPos },
    /// Numbered tags for "show numbers", all drawn in one pass. Each tag box is drawn where given
    /// (skyclimb-hints places them); a box too narrow for its text grows evenly on both sides.
    Hints { tags: Vec<HintTag> },
    /// "show grid": a 3 x 3 grid over `area`, cells numbered 1 to 9 row by row. `depth` is how many
    /// times the user has already narrowed it (0 for the whole window).
    Grid { area: Rect, depth: u8 },
    /// What the agent would have said, written on screen: a callout with a leader line beside `about`,
    /// or a caption bubble above `near` (the bar), or near the bottom of the monitor holding `at`. Never
    /// over `about`, `near` or `avoid` when there is room. See [`reply`].
    Reply {
        text: String,
        kind: ReplyKind,
        about: Option<Rect>,
        near: Option<Rect>,
        at: (i32, i32),
        avoid: Vec<Rect>,
    },
}

/// One numbered tag of [`Shape::Hints`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintTag {
    /// The label, at most 4 characters ("7", "113", "AS").
    pub text: String,
    /// Where the tag is drawn, physical pixels.
    pub rect: Rect,
    /// The control it labels (kept for re-anchoring and diagnostics; not drawn).
    pub target: Rect,
    /// Drawn in the accent colour: the tag the user just named.
    pub lit: bool,
}

/// Most tags one [`Shape::Hints`] may hold.
pub const MAX_HINTS: usize = 1000;

impl HintTag {
    /// The overlay form of skyclimb-hints tags, in the same order.
    pub fn from_hints(tags: &[skyclimb_hints::Tag]) -> Vec<HintTag> {
        let r = |r: skyclimb_hints::Rect| Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        };
        tags.iter()
            .map(|t| HintTag {
                text: t.label.clone(),
                rect: r(t.tag),
                target: r(t.target),
                lit: false,
            })
            .collect()
    }
}

impl Shape {
    pub fn kind(&self) -> &'static str {
        match self {
            Shape::Highlight { .. } => "highlight",
            Shape::Circle { .. } => "circle",
            Shape::Arrow { .. } => "arrow",
            Shape::ArrowTo { .. } => "arrow_to",
            Shape::Label { .. } => "label",
            Shape::Badge { .. } => "badge",
            Shape::Spotlight { .. } => "spotlight",
            Shape::Stroke { .. } => "stroke",
            Shape::Line { .. } => "line",
            Shape::BoxText { .. } => "box_text",
            Shape::Target { .. } => "target",
            Shape::Callout { .. } => "callout",
            Shape::Wedge { .. } => "wedge",
            Shape::StepList { .. } => "step_list",
            Shape::Trail { .. } => "trail",
            Shape::Keys { .. } => "keys",
            Shape::Connector { .. } => "connector",
            Shape::Scrim { .. } => "scrim",
            Shape::Hints { .. } => "hints",
            Shape::Grid { .. } => "grid",
            Shape::Reply { .. } => "reply",
        }
    }

    /// True for the shapes placed as text boxes beside an anchor (labels, callouts, step lists), which
    /// keep clear of each other.
    pub fn is_text_box(&self) -> bool {
        matches!(
            self,
            Shape::Label { .. } | Shape::Callout { .. } | Shape::StepList { .. } | Shape::Reply { .. }
        )
    }

    /// Replace the geometry, keeping the style. Fails when the geometry does not fit this kind.
    pub fn with_geom(&self, g: &Geom) -> std::result::Result<Shape, String> {
        let mut s = self.clone();
        let bad = || Err(format!("{} cannot take {}", self.kind(), g.name()));
        match (&mut s, g) {
            (
                Shape::Highlight { rect, .. } | Shape::Circle { rect, .. } | Shape::ArrowTo { rect, .. } | Shape::Badge { rect, .. },
                Geom::Rect(r),
            ) => *rect = *r,
            (Shape::Circle { rect, enclose: false }, Geom::Point(x, y)) => {
                let (r, cx, cy) = (rect.width() / 2, *x, *y);
                *rect = Rect::from_xywh(cx - r, cy - r, 2 * r, 2 * r);
            }
            (Shape::Label { anchor, .. }, Geom::Rect(r)) => *anchor = Anchor::Rect(*r),
            (Shape::Label { anchor, .. }, Geom::Point(x, y)) => *anchor = Anchor::Point(*x, *y),
            (Shape::Spotlight { rects }, Geom::Rect(r)) => *rects = vec![*r],
            (Shape::Spotlight { rects }, Geom::Rects(v)) => *rects = v.clone(),
            (Shape::Stroke { points }, Geom::Points(p)) if !p.is_empty() => *points = p.clone(),
            (Shape::Arrow { from, to } | Shape::Line { from, to }, Geom::Points(p)) if p.len() == 2 => {
                *from = p[0];
                *to = p[1];
            }
            (Shape::BoxText { pos, .. }, Geom::Point(x, y)) => *pos = TextPos::At(*x, *y),
            (Shape::Target { rect, .. } | Shape::Callout { rect, .. }, Geom::Rect(r)) => *rect = *r,
            (Shape::StepList { near, .. }, Geom::Rect(r)) => *near = *r,
            (Shape::Wedge { x, y, .. } | Shape::Keys { x, y, .. }, Geom::Point(px, py)) => (*x, *y) = (*px, *py),
            (Shape::Trail { from, to }, Geom::Points(p)) if p.len() == 2 => {
                *from = p[0];
                *to = p[1];
            }
            (Shape::Connector { from, to, .. }, Geom::Rects(v)) if v.len() == 2 => {
                *from = v[0];
                *to = v[1];
            }
            (Shape::Scrim { area, holes }, Geom::Rects(v)) if !v.is_empty() => {
                *area = v[0];
                *holes = v[1..].to_vec();
            }
            (Shape::Hints { tags }, Geom::Tags(v)) => *tags = v.clone(),
            // Same tags, new boxes (the window scrolled): one rect per tag, in order.
            (Shape::Hints { tags }, Geom::Rects(v)) if v.len() == tags.len() => {
                for (t, r) in tags.iter_mut().zip(v) {
                    t.rect = *r;
                }
            }
            (Shape::Grid { area, depth }, Geom::Rect(r)) => {
                *area = *r;
                *depth = depth.saturating_add(1);
            }
            // New text as the model writes, or the thing it is about moved.
            (Shape::Reply { text, .. }, Geom::Text(t)) if !t.trim().is_empty() => *text = t.clone(),
            (Shape::Reply { about, .. }, Geom::Rect(r)) => *about = Some(*r),
            _ => return bad(),
        }
        Ok(s)
    }

    /// Check sizes and lengths before the shape is sent to the overlay thread.
    pub fn validate(&self) -> std::result::Result<(), String> {
        let rect_ok = |r: &Rect| r.width() >= 0 && r.height() >= 0 && r.width() <= 1 << 15 && r.height() <= 1 << 15;
        let ok = match self {
            Shape::Highlight { rect, .. } | Shape::ArrowTo { rect, .. } | Shape::Badge { rect, .. } => rect_ok(rect),
            Shape::Circle { rect, .. } => rect_ok(rect) && rect.width() > 0 && rect.height() > 0,
            Shape::Label { text, anchor, .. } => {
                !text.trim().is_empty()
                    && match anchor {
                        Anchor::Point(..) => true,
                        Anchor::Rect(r) => rect_ok(r),
                    }
            }
            Shape::Spotlight { rects } => rects.len() <= 64 && rects.iter().all(rect_ok),
            Shape::Stroke { points } => !points.is_empty() && points.len() <= 4096,
            Shape::BoxText { text, .. } => !text.trim().is_empty(),
            Shape::Arrow { .. } | Shape::Line { .. } | Shape::Wedge { .. } | Shape::Trail { .. } => true,
            Shape::Target { rect, .. } => rect_ok(rect),
            Shape::Callout { text, rect, avoid, .. } => !text.trim().is_empty() && rect_ok(rect) && avoid.len() <= 64,
            Shape::StepList { items, near, avoid } => !items.is_empty() && items.len() <= 16 && rect_ok(near) && avoid.len() <= 64,
            Shape::Keys { keys, .. } => !keys.is_empty() && keys.len() <= 6 && keys.iter().all(|k| !k.trim().is_empty()),
            Shape::Connector { from, to, tag } => rect_ok(from) && rect_ok(to) && tag.chars().count() <= 40,
            Shape::Scrim { area, holes } => rect_ok(area) && area.width() > 0 && holes.len() <= 16 && holes.iter().all(rect_ok),
            Shape::Hints { tags } => {
                tags.len() <= MAX_HINTS
                    && tags.iter().all(|t| {
                        let n = t.text.chars().count();
                        (1..=4).contains(&n) && rect_ok(&t.rect) && t.rect.width() > 0 && t.rect.height() > 0 && rect_ok(&t.target)
                    })
            }
            Shape::Grid { area, .. } => rect_ok(area) && area.width() >= 3 && area.height() >= 3,
            Shape::Reply {
                text, about, near, avoid, ..
            } => !text.trim().is_empty() && about.as_ref().is_none_or(rect_ok) && near.as_ref().is_none_or(rect_ok) && avoid.len() <= 64,
        };
        if ok {
            Ok(())
        } else {
            Err(format!("invalid {} geometry", self.kind()))
        }
    }
}

/// New geometry for [`Overlay::update`].
#[derive(Debug, Clone, PartialEq)]
pub enum Geom {
    /// Highlight, circle, arrow_to, badge, label, spotlight (one hole).
    Rect(Rect),
    /// Spotlight holes.
    Rects(Vec<Rect>),
    /// Stroke points, or `[from, to]` for an arrow or line.
    Points(Vec<(i32, i32)>),
    /// Label point anchor, circle centre (centre+radius form), box_text position.
    Point(i32, i32),
    /// A new tag list for [`Shape::Hints`] (tags added or removed). Tags whose text stays slide to
    /// their new boxes.
    Tags(Vec<HintTag>),
    /// New text for a [`Shape::Reply`].
    Text(String),
}

impl Geom {
    fn name(&self) -> &'static str {
        match self {
            Geom::Rect(_) => "a rect",
            Geom::Rects(_) => "rects",
            Geom::Points(_) => "points",
            Geom::Point(..) => "a point",
            Geom::Tags(_) => "tags",
            Geom::Text(_) => "text",
        }
    }
}

/// Whether the user can take an annotation away with the small cross beside it, and with which
/// others it goes. Annotations with the same set key form one group: one cross removes them all, and
/// the host hears about it through [`Overlay::on_dismiss`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Dismiss {
    /// The overlay decides (see [`dismiss::auto_set`]): a reply card (not a status line) gets a
    /// cross and joins the marks it is about; marks in a group get one set per group name. Short
    /// lived marks (a ttl of 3 s or less), hint tags, the grid and the engine's own groups
    /// (approval, act, status, hints, grid, guide, preview) never get one.
    #[default]
    Auto,
    /// Member of this set (a mark with its label, numbered steps with their arrows).
    Set(String),
    /// Never dismissable by the user.
    Never,
}

/// What the user took away, reported to [`Overlay::on_dismiss`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Dismissed {
    /// Set keys removed (see [`Dismiss`]).
    pub sets: Vec<String>,
    /// Every annotation removed with them.
    pub ids: Vec<AnnotId>,
    /// The user pressed "Clear all".
    pub all: bool,
}

/// Options shared by every annotation.
#[derive(Debug, Clone, Default)]
pub struct AnnotOptions {
    /// Name to clear several annotations at once.
    pub group: Option<String>,
    pub color: Color,
    /// Fade out and remove after this long. `None` keeps it until cleared.
    pub ttl_ms: Option<u32>,
    /// Appear this long after the call (a callout following its ring).
    pub delay_ms: Option<u32>,
    /// Whether the user can dismiss it, and with which others.
    pub dismiss: Dismiss,
}

impl AnnotOptions {
    /// Dismissed together with every annotation given the same key.
    pub fn dismiss_as(mut self, set: impl Into<String>) -> AnnotOptions {
        self.dismiss = Dismiss::Set(set.into());
        self
    }
    /// No cross: the user cannot dismiss it.
    pub fn keep(mut self) -> AnnotOptions {
        self.dismiss = Dismiss::Never;
        self
    }
    pub fn delay(mut self, ms: u32) -> AnnotOptions {
        self.delay_ms = Some(ms);
        self
    }
    pub fn group(name: impl Into<String>) -> AnnotOptions {
        AnnotOptions {
            group: Some(name.into()),
            ..AnnotOptions::default()
        }
    }
    pub fn color(mut self, c: Color) -> AnnotOptions {
        self.color = c;
        self
    }
    pub fn ttl(mut self, ms: u32) -> AnnotOptions {
        self.ttl_ms = Some(ms);
        self
    }
}

/// Which annotations [`Overlay::clear`] removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clear {
    Id(AnnotId),
    Group(String),
    All,
}

/// One live annotation, as reported by [`Overlay::list`].
#[derive(Debug, Clone)]
pub struct AnnotInfo {
    pub id: AnnotId,
    pub kind: &'static str,
    pub group: Option<String>,
    /// The dismiss set it belongs to, if the user can dismiss it.
    pub set: Option<String>,
    /// Screen area its windows cover (union), if drawn.
    pub bounds: Option<Rect>,
    /// Layered windows it currently uses (spotlight panels included).
    pub windows: usize,
    /// From the call that created it until its first frame was on screen.
    pub first_frame_us: Option<u64>,
    /// From the last `update` call until the first frame showing the new geometry.
    pub update_first_frame_us: Option<u64>,
    /// Time to draw and present its last frame.
    pub last_frame_us: u64,
    /// Fading out after a clear or its ttl.
    pub closing: bool,
}

/// Where [`Overlay::retarget`] sends the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Point(i32, i32),
    Rect(Rect),
}

#[derive(Debug, Clone)]
pub struct OverlayOptions {
    pub speed: Speed,
    /// Keep the overlay out of screenshots and recordings. Turn off to record a demo of the overlay itself.
    pub exclude_from_capture: bool,
    /// Pointer colour as `0xRRGGBB`.
    pub accent: u32,
    /// Fade the pointer out after this long with nothing to do. `None` keeps it on screen.
    pub park_after_ms: Option<u32>,
    /// Where the pointer first appears. Defaults to the real pointer's position, read once at start.
    pub start_at: Option<(i32, i32)>,
}

impl Default for OverlayOptions {
    fn default() -> OverlayOptions {
        OverlayOptions {
            speed: Speed::Balanced,
            exclude_from_capture: true,
            accent: 0xF2542D,
            park_after_ms: Some(3000),
            start_at: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MoveOptions {
    /// Glide length. `None` picks one from the distance (about 120 to 350 ms). The speed setting scales both.
    pub duration_ms: Option<u32>,
    /// Text beside the pointer, such as the control's name. `None` keeps the current label, `Some("")` clears it.
    pub label: Option<String>,
    /// Block in `move_to` / `target_rect` until the pointer arrives.
    pub wait: bool,
}

impl MoveOptions {
    pub fn label(text: impl Into<String>) -> MoveOptions {
        MoveOptions {
            label: Some(text.into()),
            ..MoveOptions::default()
        }
    }
    pub fn duration(mut self, ms: u32) -> MoveOptions {
        self.duration_ms = Some(ms);
        self
    }
    pub fn wait(mut self) -> MoveOptions {
        self.wait = true;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Move,
    Rect,
    Pulse,
    Label,
    Show,
    Park,
    Speed,
    Sync,
}

impl Kind {
    /// Moves, rects and pulses draw frames; the rest are instant state changes.
    pub fn animated(self) -> bool {
        matches!(self, Kind::Move | Kind::Rect | Kind::Pulse)
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Move => "move",
            Kind::Rect => "rect",
            Kind::Pulse => "pulse",
            Kind::Label => "label",
            Kind::Show => "show",
            Kind::Park => "park",
            Kind::Speed => "speed",
            Kind::Sync => "sync",
        }
    }
}

/// How a queued action went.
#[derive(Debug, Clone, Copy)]
pub struct Done {
    pub kind: Kind,
    /// From the call that queued it until it finished, including time spent waiting behind earlier actions.
    pub total_ms: f64,
    /// The animation itself.
    pub anim_ms: f64,
    /// From the call that queued it until the first frame of it reached the screen.
    pub first_frame_us: Option<u64>,
    /// Cut short by `hide` or `shutdown`.
    pub interrupted: bool,
    /// Where the pointer tip ended, physical pixels.
    pub at: (i32, i32),
    /// Effective DPI of the monitor under the pointer at the end.
    pub dpi: u32,
}

/// Running totals from the overlay thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Times the overlay thread woke from its wait (frames, commands, deadlines).
    pub wakes: u64,
    /// Pointer frames put on screen.
    pub frames: u64,
    /// Overlay frames in which an annotation was drawn or faded.
    pub annot_frames: u64,
}

/// Completion handle for a queued animation.
#[derive(Debug)]
pub struct Ticket {
    rx: Option<Receiver<Done>>,
    done: Option<Done>,
}

impl Ticket {
    /// Block until the animation finishes.
    pub fn wait(mut self) -> Result<Done> {
        if let Some(d) = self.done {
            return Ok(d);
        }
        self.rx.take().ok_or(Error::Closed)?.recv().map_err(|_| Error::Closed)
    }

    /// Wait at most `ms` milliseconds. `Ok(None)` if it is still playing; the ticket stays usable.
    pub fn wait_timeout(&mut self, ms: u64) -> Result<Option<Done>> {
        if let Some(d) = self.done {
            return Ok(Some(d));
        }
        let rx = self.rx.as_ref().ok_or(Error::Closed)?;
        match rx.recv_timeout(std::time::Duration::from_millis(ms)) {
            Ok(d) => {
                self.done = Some(d);
                Ok(Some(d))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::Closed),
        }
    }

    /// The result if it has finished, without blocking.
    pub fn try_done(&mut self) -> Option<Done> {
        if self.done.is_none() {
            self.done = self.rx.as_ref().and_then(|rx| rx.try_recv().ok());
        }
        self.done
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The overlay window or its thread could not be created.
    Start(String),
    /// The overlay thread has stopped.
    Closed,
    /// An annotation request was rejected (bad geometry, unknown id, wrong kind of update).
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Start(e) => write!(f, "overlay failed to start: {e}"),
            Error::Closed => f.write_str("overlay is closed"),
            Error::Invalid(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

struct Inner {
    tx: Mutex<Option<Sender<Cmd>>>,
    hwnd: isize,
    thread: Mutex<Option<JoinHandle<()>>>,
    shared: Arc<engine::Shared>,
}

impl Inner {
    fn send(&self, cmd: Cmd) -> Result<()> {
        let guard = self.tx.lock().map_err(|_| Error::Closed)?;
        guard.as_ref().ok_or(Error::Closed)?.send(cmd).map_err(|_| Error::Closed)?;
        sys::wake(self.hwnd);
        Ok(())
    }

    fn stop(&self) {
        let tx = self.tx.lock().ok().and_then(|mut g| g.take());
        if let Some(tx) = tx {
            let _ = tx.send(Cmd::Quit);
            sys::wake(self.hwnd);
        }
        let handle = self.thread.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Handle to a running overlay. Cheap to clone and safe to share across threads; the overlay stops when
/// the last clone is dropped or `shutdown` is called.
#[derive(Clone)]
pub struct Overlay {
    inner: Arc<Inner>,
}

impl Overlay {
    /// Create the overlay windows on a dedicated thread with its own message loop. Nothing is drawn until
    /// the first move, pulse or `show`.
    pub fn start(opts: OverlayOptions) -> Result<Overlay> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let shared = Arc::new(engine::Shared::default());
        shared.accent.store(opts.accent as u64, Ordering::Relaxed);
        let flag = shared.clone();
        let thread = std::thread::Builder::new()
            .name("skyclimb-overlay".into())
            .spawn(move || engine::run(opts, rx, ready_tx, flag))
            .map_err(|e| Error::Start(e.to_string()))?;
        let hwnd = match ready_rx.recv() {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => {
                let _ = thread.join();
                return Err(Error::Start(e));
            }
            Err(_) => return Err(Error::Start("overlay thread exited".into())),
        };
        Ok(Overlay {
            inner: Arc::new(Inner {
                tx: Mutex::new(Some(tx)),
                hwnd,
                thread: Mutex::new(Some(thread)),
                shared,
            }),
        })
    }

    fn queue(&self, kind: ActionKind, wait: bool) -> Result<Ticket> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner.send(Cmd::Action {
            kind,
            sent: Instant::now(),
            reply,
        })?;
        let ticket = Ticket { rx: Some(rx), done: None };
        if wait {
            let d = ticket.wait()?;
            return Ok(Ticket { rx: None, done: Some(d) });
        }
        Ok(ticket)
    }

    /// Glide to a physical screen point along a slightly curved path with ease-out timing. Animations run
    /// in the order they were queued.
    pub fn move_to(&self, x: i32, y: i32, opts: MoveOptions) -> Result<Ticket> {
        self.queue(
            ActionKind::Move {
                to: (x, y),
                ms: opts.duration_ms,
                label: opts.label,
                rect: None,
            },
            opts.wait,
        )
    }

    /// Glide to the centre of a rect and briefly outline it.
    pub fn target_rect(&self, rect: Rect, opts: MoveOptions) -> Result<Ticket> {
        self.queue(
            ActionKind::Move {
                to: rect.center(),
                ms: opts.duration_ms,
                label: opts.label,
                rect: Some(rect),
            },
            opts.wait,
        )
    }

    /// A short ring at the pointer tip (about 150 ms) to show a click.
    pub fn click_pulse(&self) -> Result<Ticket> {
        self.queue(ActionKind::Pulse, false)
    }

    /// Set or clear the label beside the pointer (at most 40 characters), after the actions queued before it.
    pub fn set_label(&self, label: Option<String>) -> Result<Ticket> {
        self.queue(ActionKind::Label(label), false)
    }

    /// Fade the pointer in where it last was, after the actions queued before it.
    pub fn show(&self) -> Result<Ticket> {
        self.queue(ActionKind::Show, false)
    }

    /// Hide at once, skipping the queue, and drop everything queued (those tickets report `interrupted`).
    pub fn hide(&self) -> Result<()> {
        self.inner.send(Cmd::Hide)
    }

    /// Fade out once the actions queued before it have played, unless another action follows. The next move
    /// brings the pointer back where it was.
    pub fn park(&self) -> Result<Ticket> {
        self.queue(ActionKind::Park, false)
    }

    /// Change the speed for glides queued after this call.
    pub fn set_speed(&self, speed: Speed) -> Result<Ticket> {
        self.queue(ActionKind::Speed(speed), false)
    }

    /// Switch screenshot exclusion on or off while running. Applied when the overlay thread next wakes.
    pub fn set_capture_excluded(&self, on: bool) -> Result<()> {
        self.inner.send(Cmd::Capture(on))
    }

    /// Whether Windows reports the overlay as excluded from capture.
    pub fn capture_excluded(&self) -> bool {
        self.inner.shared.capture_excluded.load(Ordering::Relaxed)
    }

    /// Counters for checking frame pacing and that an idle overlay stays asleep.
    pub fn stats(&self) -> Stats {
        Stats {
            wakes: self.inner.shared.wakes.load(Ordering::Relaxed),
            frames: self.inner.shared.frames.load(Ordering::Relaxed),
            annot_frames: self.inner.shared.annot_frames.load(Ordering::Relaxed),
        }
    }

    /// Completes once every action queued before it has played.
    pub fn sync(&self) -> Result<Ticket> {
        self.queue(ActionKind::Barrier, false)
    }

    /// Out of queue: send the glide in progress to a new destination from wherever the pointer is now, and
    /// drop queued moves (their tickets report `interrupted`, as does the replaced glide's). Queued pulses
    /// and other actions stay. With no glide running, the move plays next. The ticket completes on arrival.
    pub fn retarget(&self, target: Target, label: Option<String>) -> Result<Ticket> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner.send(Cmd::Retarget {
            target,
            label,
            sent: Instant::now(),
            reply,
        })?;
        Ok(Ticket { rx: Some(rx), done: None })
    }

    /// Out of queue: snap a running glide to its end. Its ticket completes on the next frame.
    pub fn finish_now(&self) -> Result<()> {
        self.inner.send(Cmd::FinishNow)
    }

    // ------------------------------------------------------------ annotations

    /// Draw an annotation and return its id at once; it appears on the next frame (well under a
    /// millisecond when the overlay is idle). Annotations are independent of the pointer queue.
    pub fn annotate(&self, shape: Shape, opts: AnnotOptions) -> Result<AnnotId> {
        shape.validate().map_err(Error::Invalid)?;
        let id = self.inner.shared.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner.send(Cmd::Annotate {
            id,
            shape,
            opts,
            sent: Instant::now(),
        })?;
        Ok(id)
    }

    /// Rounded outline around `rect`. See [`HighlightStyle`].
    pub fn highlight(&self, rect: Rect, style: HighlightStyle, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::Highlight { rect, style, fill: false }, opts)
    }

    /// Hand-drawn ellipse around `rect` that draws itself on, for "click here".
    pub fn circle(&self, rect: Rect, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::Circle { rect, enclose: true }, opts)
    }

    /// Hand-drawn circle of `radius` around a point.
    pub fn circle_at(&self, x: i32, y: i32, radius: i32, opts: AnnotOptions) -> Result<AnnotId> {
        let rect = Rect::from_xywh(x - radius, y - radius, 2 * radius, 2 * radius);
        self.annotate(Shape::Circle { rect, enclose: false }, opts)
    }

    /// Curved arrow from one point to another.
    pub fn arrow(&self, from: (i32, i32), to: (i32, i32), opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::Arrow { from, to }, opts)
    }

    /// Curved arrow ending at the edge of `rect`, its tail in free space on `from_side` (or `Auto`).
    pub fn arrow_to(&self, rect: Rect, from_side: Side, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(
            Shape::ArrowTo {
                rect,
                from: None,
                side: from_side,
            },
            opts,
        )
    }

    /// Callout with up to 120 characters (three lines) and a leader line to the anchor.
    pub fn label(&self, text: impl Into<String>, anchor: Anchor, placement: Side, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(
            Shape::Label {
                text: text.into(),
                anchor,
                placement,
            },
            opts,
        )
    }

    /// Numbered step marker pinned to the top left corner of `rect`.
    pub fn badge(&self, n: u32, rect: Rect, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(
            Shape::Badge {
                n,
                rect,
                corner: Corner::TopLeft,
            },
            opts,
        )
    }

    /// Numbered marker centred on the point (x, y).
    pub fn marker(&self, n: u32, x: i32, y: i32, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(
            Shape::Badge {
                n,
                rect: Rect::from_xywh(x, y, 0, 0),
                corner: Corner::Center,
            },
            opts,
        )
    }

    /// Dim the monitors holding `rects`, leaving a hole around each. Releases its windows when cleared.
    pub fn spotlight(&self, rects: &[Rect], opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::Spotlight { rects: rects.to_vec() }, opts)
    }

    /// Smoothed freehand line through `points`.
    pub fn stroke(&self, points: &[(i32, i32)], opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::Stroke { points: points.to_vec() }, opts)
    }

    pub fn line(&self, from: (i32, i32), to: (i32, i32), opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::Line { from, to }, opts)
    }

    /// Free-standing text: a caption near the bottom of a monitor, or at a point.
    pub fn box_text(&self, text: impl Into<String>, pos: TextPos, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::BoxText { text: text.into(), pos }, opts)
    }

    /// Numbered tags for "show numbers", drawn in one pass and faded in over 90 ms. Re-lay them out with
    /// [`Overlay::update`] and [`Geom::Rects`] (same tags, new boxes) or [`Geom::Tags`] (tags added or
    /// removed); clear them like any annotation.
    pub fn hints(&self, tags: Vec<HintTag>, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::Hints { tags }, opts)
    }

    /// The 3 x 3 pointing grid over `area`. Narrow it with [`Overlay::update`] and [`Geom::Rect`] (the
    /// chosen cell); it slides into the cell.
    pub fn grid(&self, area: Rect, opts: AnnotOptions) -> Result<AnnotId> {
        self.annotate(Shape::Grid { area, depth: 0 }, opts)
    }

    /// Re-anchor an annotation; it slides to the new geometry over about 100 ms. Waits for the overlay
    /// thread to accept it (microseconds when idle).
    pub fn update(&self, id: AnnotId, geom: Geom) -> Result<()> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner.send(Cmd::Update {
            id,
            geom,
            sent: Instant::now(),
            reply,
        })?;
        rx.recv().map_err(|_| Error::Closed)?.map_err(Error::Invalid)
    }

    /// Play an annotation's entrance pulses again without fading it out (a target ring after the user has
    /// been idle for a while). Nothing happens with animations turned off in Windows.
    pub fn replay(&self, id: AnnotId) -> Result<()> {
        self.inner.send(Cmd::Replay(id))
    }

    /// Change an annotation's colour (a numbered badge lit while it is spoken about).
    pub fn recolor(&self, id: AnnotId, color: Color) -> Result<()> {
        self.inner.send(Cmd::Recolor(id, color))
    }

    /// The visual tokens in use now (Windows animation and high contrast settings applied).
    pub fn tokens(&self) -> Tokens {
        Tokens::system(self.inner.shared.accent.load(Ordering::Relaxed) as u32)
    }

    /// Fade out and remove annotations (about 150 ms). Returns how many matched.
    pub fn clear(&self, which: Clear) -> Result<usize> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner.send(Cmd::Clear { which, reply })?;
        rx.recv().map_err(|_| Error::Closed)
    }

    /// Live annotations, oldest first.
    pub fn list(&self) -> Result<Vec<AnnotInfo>> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner.send(Cmd::List(reply))?;
        rx.recv().map_err(|_| Error::Closed)
    }

    /// Show or hide every annotation at once (the pointer is unaffected). Lifetimes keep running.
    pub fn set_visible(&self, on: bool) -> Result<()> {
        self.inner.send(Cmd::Visible(on))
    }

    /// Call `f` each time the user dismisses a group with its cross, or everything with "Clear all".
    /// The annotations are already gone when it runs. It runs on a thread of its own, never the
    /// overlay thread, so it may call any `Overlay` method. A new callback replaces the old one.
    pub fn on_dismiss(&self, f: impl Fn(Dismissed) + Send + 'static) -> Result<()> {
        let (tx, rx) = mpsc::channel::<Dismissed>();
        std::thread::Builder::new()
            .name("skyclimb-overlay-dismiss".into())
            .spawn(move || {
                // Ends when the overlay stops or the callback is replaced (the sender is dropped).
                while let Ok(d) = rx.recv() {
                    f(d);
                }
            })
            .map_err(|e| Error::Start(e.to_string()))?;
        let mut g = self.inner.shared.dismissed.lock().map_err(|_| Error::Closed)?;
        *g = Some(tx);
        Ok(())
    }

    /// Where the pop-up's bar is, so "Clear all" sits just above it. Reply cards placed above the bar
    /// tell the overlay this too; this call is for a bar with no reply on screen. `None` forgets it
    /// ("Clear all" then goes near the bottom centre of the monitor).
    pub fn set_bar(&self, bar: Option<Rect>) -> Result<()> {
        self.inner.send(Cmd::Bar(bar))
    }

    /// Remove a dismiss set as if the user had pressed its cross (reported to [`Overlay::on_dismiss`]
    /// like one). Returns how many annotations went.
    pub fn dismiss(&self, set: impl Into<String>) -> Result<usize> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner.send(Cmd::Dismiss { set: set.into(), reply })?;
        rx.recv().map_err(|_| Error::Closed)
    }

    /// Stop the overlay thread and destroy its windows. Further calls on any clone return `Error::Closed`.
    pub fn shutdown(&self) {
        self.inner.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_arrow_into_a_numbered_target_ends_clear_of_its_badge() {
        for s in [1.0f32, 1.25, 1.5] {
            let px = |v: f32| (v * s).round() as i32;
            for (w, h) in [(84.0, 30.0), (60.0, 20.0), (40.0, 40.0)] {
                let t = Rect::from_xywh(px(300.0), px(200.0), px(w), px(h));
                // The badge sits on the ring's top left corner, 3 px outside the target.
                let badge = (t.left as f32 - 3.0 * s, t.top as f32 - 3.0 * s);
                for from in [
                    (px(150.0), px(180.0)),
                    (px(320.0), px(80.0)),
                    (px(330.0), px(360.0)),
                    (px(600.0), px(190.0)),
                ] {
                    let tip = arrow_end_clear_of_badge(from, (t.left + 2, t.top - 2), t, s);
                    let d = ((tip.0 as f32 - badge.0).powi(2) + (tip.1 as f32 - badge.1).powi(2)).sqrt();
                    // Badge radius about 11.5, its halo, and half the arrow head.
                    assert!(d >= 18.0 * s, "{s} {w}x{h} from {from:?}: tip {tip:?} is {d} from the badge");
                    let inside = tip.0 > t.left && tip.0 < t.right && tip.1 > t.top && tip.1 < t.bottom;
                    assert!(!inside, "tip {tip:?} inside {t:?}");
                    // Its last straight run passes the badge with room for the head too.
                    let (ax, ay, bx, by) = (from.0 as f32, from.1 as f32, tip.0 as f32, tip.1 as f32);
                    let (vx, vy) = (bx - ax, by - ay);
                    let k = (((badge.0 - ax) * vx + (badge.1 - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
                    let pass = ((ax + k * vx - badge.0).powi(2) + (ay + k * vy - badge.1).powi(2)).sqrt();
                    assert!(
                        pass >= 18.0 * s,
                        "{s} {w}x{h} from {from:?}: the arrow passes {pass} from the badge"
                    );
                }
                // An arrow aimed elsewhere on the target is left alone.
                let to = (t.right - 4, t.bottom - 4);
                assert_eq!(arrow_end_clear_of_badge((0, 0), to, t, s), to);
            }
        }
    }

    fn done() -> Done {
        Done {
            kind: Kind::Move,
            total_ms: 1.0,
            anim_ms: 1.0,
            first_frame_us: None,
            interrupted: false,
            at: (1, 2),
            dpi: 96,
        }
    }

    #[test]
    fn wait_timeout_returns_none_then_the_result() {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut t = Ticket { rx: Some(rx), done: None };
        assert!(matches!(t.wait_timeout(5), Ok(None)));
        tx.send(done()).unwrap();
        assert_eq!(t.wait_timeout(5).unwrap().unwrap().at, (1, 2));
        // Kept: asking again returns the same result.
        assert_eq!(t.try_done().unwrap().at, (1, 2));
        drop(tx);
        let (_, rx2) = mpsc::sync_channel::<Done>(1);
        let mut closed = Ticket { rx: Some(rx2), done: None };
        assert_eq!(closed.wait_timeout(1).unwrap_err(), Error::Closed);
    }

    #[test]
    fn updates_must_fit_the_kind() {
        let r = Rect::from_xywh(0, 0, 10, 10);
        let h = Shape::Highlight {
            rect: r,
            style: HighlightStyle::Pulse,
            fill: false,
        };
        let moved = h.with_geom(&Geom::Rect(Rect::from_xywh(5, 5, 10, 10))).unwrap();
        assert!(matches!(moved, Shape::Highlight { style: HighlightStyle::Pulse, rect, .. } if rect.left == 5));
        assert!(h.with_geom(&Geom::Points(vec![(1, 1)])).is_err());
        let a = Shape::Arrow { from: (0, 0), to: (1, 1) };
        assert!(a.with_geom(&Geom::Points(vec![(1, 1)])).is_err());
        assert!(a.with_geom(&Geom::Points(vec![(1, 1), (5, 5)])).is_ok());
        let sp = Shape::Spotlight { rects: vec![] };
        assert!(matches!(sp.with_geom(&Geom::Rects(vec![r, r])), Ok(Shape::Spotlight { rects }) if rects.len() == 2));
    }

    #[test]
    fn validation_rejects_bad_geometry() {
        let bad = Rect {
            left: 10,
            top: 10,
            right: 0,
            bottom: 20,
        };
        assert!(
            Shape::Highlight {
                rect: bad,
                style: HighlightStyle::Outline,
                fill: false
            }
            .validate()
            .is_err()
        );
        assert!(Shape::Stroke { points: vec![] }.validate().is_err());
        assert!(
            Shape::Label {
                text: "  ".into(),
                anchor: Anchor::Point(0, 0),
                placement: Side::Auto
            }
            .validate()
            .is_err()
        );
        assert!(
            Shape::Label {
                text: "Save".into(),
                anchor: Anchor::Point(0, 0),
                placement: Side::Auto
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn names_parse() {
        assert_eq!("above".parse::<Side>(), Ok(Side::Top));
        assert_eq!("marching".parse::<HighlightStyle>(), Ok(HighlightStyle::Marching));
        assert_eq!("warning".parse::<Color>(), Ok(Color::Warning));
        assert_eq!("bottom-right".parse::<Corner>(), Ok(Corner::BottomRight));
        assert!("purple".parse::<Color>().is_err());
    }
}
