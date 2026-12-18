//! Letting the user take away what the agent drew.
//!
//! Annotations that share a set key form one group: a mark with its label, numbered steps with their
//! arrows, a reply card with the marks it is about. Each group gets a small round close button (a
//! cross) at the top right corner of its bounds, placed clear of every target and label and kept on
//! the monitor. A reply card always shows it; marks show it only while the pointer is within about
//! 48 px, fading in over 100 ms, so the screen stays clean. With two or more groups on screen a
//! "Clear all" chip sits above the bar.
//!
//! Everything here is pure (geometry, the proximity state machine, the drawing ops), so it is unit
//! tested and rendered headlessly. The windows and the pointer hook live in `sys`.

use std::sync::Arc;

use crate::draw::{self, IRect, Op, Pt};
use crate::raster::Rgb;
use crate::scene::{Facts, TextSource};
use crate::sys::MonitorInfo;
use crate::{Anchor, AnnotId, AnnotOptions, Dismiss, ReplyKind, Shape};

/// Diameter of the visible button, logical pixels.
pub const CHIP_PX: f32 = 22.0;
/// Side of the square that takes the click, logical pixels (at least 24 at 100 %).
pub const HIT_PX: f32 = 28.0;
/// The button of a mark group shows when the pointer comes this close to the group, logical pixels.
pub const NEAR_PX: f32 = 48.0;
/// Once shown it stays until the pointer is this much further away (no flicker on the edge).
pub const LEAVE_PX: f32 = 12.0;
/// Fade in and out, milliseconds.
pub const FADE_MS: f64 = 100.0;
/// Marks that leave on their own this soon never get a button.
pub const SHORT_TTL_MS: u32 = 3000;
/// "Clear all" chip height, logical pixels.
pub const CLEAR_H: f32 = 28.0;
/// "Clear all" text size, logical pixels (the pill's buttons use 13).
pub const CLEAR_TEXT_PX: f32 = 13.0;
pub const CLEAR_LABEL: &str = "Clear all";
/// Groups the engine uses for its own state: approval prompts, the act ring, status lines, hint tags,
/// the grid, guided tasks and batch previews. `Dismiss::Auto` never offers a cross on these.
pub const OWN_GROUPS: &[&str] = &["approval", "act", "status", "hints", "grid", "guide", "preview"];

/// The set an annotation joins, or `None` when the user cannot dismiss it. See [`Dismiss::Auto`].
pub fn auto_set(shape: &Shape, opts: &AnnotOptions, id: AnnotId) -> Option<String> {
    match &opts.dismiss {
        Dismiss::Never => None,
        Dismiss::Set(k) => Some(k.clone()),
        Dismiss::Auto => {
            let own = opts.group.as_deref().is_some_and(|g| OWN_GROUPS.contains(&g));
            if let Shape::Reply { kind, .. } = shape {
                return (*kind != ReplyKind::Status && !own).then(|| opts.group.clone().unwrap_or_else(|| format!("reply-{id}")));
            }
            if own || opts.ttl_ms.is_some_and(|t| t <= SHORT_TTL_MS) || !is_mark(shape) {
                return None;
            }
            opts.group.clone()
        }
    }
}

/// Shapes a model draws to point things out (not hint tags, the grid or guide furniture).
fn is_mark(s: &Shape) -> bool {
    matches!(
        s,
        Shape::Highlight { .. }
            | Shape::Circle { .. }
            | Shape::Arrow { .. }
            | Shape::ArrowTo { .. }
            | Shape::Label { .. }
            | Shape::Badge { .. }
            | Shape::Spotlight { .. }
            | Shape::Stroke { .. }
            | Shape::Line { .. }
            | Shape::BoxText { .. }
            | Shape::Target { .. }
            | Shape::Callout { .. }
            | Shape::Connector { .. }
    )
}

fn ir(r: &crate::Rect) -> IRect {
    IRect::new(r.left, r.top, r.right, r.bottom)
}

fn point_box(x: i32, y: i32, half: i32) -> IRect {
    IRect::new(x - half, y - half, x + half, y + half)
}

/// What one annotation contributes to its group: where it is drawn, what a button must never cover,
/// and its card if it is a reply.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Member {
    /// Union of what it draws (a spotlight's dim panels left out).
    pub extent: Option<IRect>,
    /// The things it points at.
    pub targets: Vec<IRect>,
    /// Its text: a label, a callout, a step number, the text inside a reply card.
    pub labels: Vec<IRect>,
    /// A reply card's box.
    pub card: Option<IRect>,
    /// Small boxes along a drawn ring's stroke, which lies outside its target.
    pub strokes: Vec<IRect>,
}

/// Boxes along the ring `scene` draws for a circle (the same ellipse), each widened by the
/// stroke and its hand-drawn wobble, so a button never sits on the line.
fn ring_boxes(rect: &crate::Rect, enclose: bool, s: f32) -> Vec<IRect> {
    let (cx, cy) = ((rect.left + rect.right) as f32 * 0.5, (rect.top + rect.bottom) as f32 * 0.5);
    let (hw, hh) = (rect.width() as f32 * 0.5, rect.height() as f32 * 0.5);
    let (a, b) = if enclose {
        (hw * 1.42 + 8.0 * s, hh * 1.42 + 8.0 * s)
    } else {
        (hw, hh)
    };
    let (a, b) = (a.max(8.0 * s), b.max(8.0 * s));
    let pad = crate::scene::STROKE * s * 0.5 + 3.0 * s;
    (0..32)
        .map(|i| {
            let t = i as f32 * std::f32::consts::TAU / 32.0;
            let (x, y) = (cx + a * t.cos(), cy + b * t.sin());
            IRect::around(x - pad, y - pad, x + pad, y + pad, 0.0)
        })
        .collect()
}

/// Work out a member from its shape and the scene drawn for it.
pub fn member(shape: &Shape, ops: &[Op], facts: &Facts) -> Member {
    let mut boxes = Vec::new();
    for op in ops {
        op.boxes(&mut boxes);
    }
    let extent = boxes.into_iter().reduce(|a, b| a.union(&b));
    let s = if facts.scale > 0.0 { facts.scale } else { 1.0 };
    let mut targets = Vec::new();
    match shape {
        Shape::Highlight { rect, .. }
        | Shape::Circle { rect, .. }
        | Shape::ArrowTo { rect, .. }
        | Shape::Badge { rect, .. }
        | Shape::Target { rect, .. }
        | Shape::Callout { rect, .. } => targets.push(ir(rect)),
        Shape::Label { anchor, .. } => targets.push(match anchor {
            Anchor::Rect(r) => ir(r),
            Anchor::Point(x, y) => point_box(*x, *y, (4.0 * s) as i32),
        }),
        Shape::Arrow { to, .. } | Shape::Trail { to, .. } => targets.push(point_box(to.0, to.1, (6.0 * s) as i32)),
        Shape::Connector { from, to, .. } => targets.extend([ir(from), ir(to)]),
        Shape::Spotlight { rects } => targets.extend(rects.iter().map(ir)),
        Shape::Reply { about: Some(r), .. } => targets.push(ir(r)),
        _ => {}
    }
    targets.retain(|r| !r.is_empty());
    let strokes = match shape {
        Shape::Circle { rect, enclose } => ring_boxes(rect, *enclose, s),
        _ => Vec::new(),
    };
    let mut labels = Vec::new();
    let mut card = None;
    if let Some(b) = facts.text_box {
        if matches!(shape, Shape::Reply { .. }) {
            card = Some(b);
            labels.push(card_text(b, s));
        } else {
            labels.push(b);
        }
    }
    Member {
        extent,
        targets,
        labels,
        card,
        strokes,
    }
}

/// The part of a reply card that holds text (the card less most of its padding).
pub fn card_text(card: IRect, s: f32) -> IRect {
    let (px, py) = ((12.0 * s) as i32, (8.0 * s) as i32);
    IRect::new(
        card.l + px,
        card.t + py,
        (card.r - px).max(card.l + px),
        (card.b - py).max(card.t + py),
    )
}

/// One group as the buttons see it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Group {
    pub bounds: IRect,
    pub card: Option<IRect>,
    pub targets: Vec<IRect>,
    pub labels: Vec<IRect>,
    /// Along drawn rings: the button keeps off the line itself.
    pub strokes: Vec<IRect>,
}

impl Group {
    pub fn of(members: &[&Member]) -> Option<Group> {
        let bounds = members.iter().filter_map(|m| m.extent).reduce(|a, b| a.union(&b))?;
        Some(Group {
            bounds,
            card: members.iter().rev().find_map(|m| m.card),
            targets: members.iter().flat_map(|m| m.targets.iter().copied()).collect(),
            labels: members.iter().flat_map(|m| m.labels.iter().copied()).collect(),
            strokes: members.iter().flat_map(|m| m.strokes.iter().copied()).collect(),
        })
    }

    /// The box the button sits on the corner of: the card when there is one.
    pub fn anchor(&self) -> IRect {
        self.card.unwrap_or(self.bounds)
    }

    /// What the button must keep clear of in this group.
    pub fn keep(&self) -> impl Iterator<Item = &IRect> {
        self.targets.iter().chain(self.labels.iter()).chain(self.strokes.iter())
    }
}

/// Distance from a point to a rect (0 inside).
pub fn dist(p: (i32, i32), r: &IRect) -> f32 {
    let dx = (r.l - p.0).max(0).max(p.0 - (r.r - 1)).max(0) as f32;
    let dy = (r.t - p.1).max(0).max(p.1 - (r.b - 1)).max(0) as f32;
    (dx * dx + dy * dy).sqrt()
}

fn dist_f(c: Pt, r: &IRect) -> f32 {
    let dx = (r.l as f32 - c.0).max(0.0).max(c.0 - r.r as f32);
    let dy = (r.t as f32 - c.1).max(0.0).max(c.1 - r.b as f32);
    (dx * dx + dy * dy).sqrt()
}

pub fn contains(r: &IRect, p: (i32, i32)) -> bool {
    p.0 >= r.l && p.0 < r.r && p.1 >= r.t && p.1 < r.b
}

/// Side of the hit square at scale `s` (whole pixels, even).
pub fn hit_side(s: f32) -> i32 {
    let v = (HIT_PX * s).round() as i32;
    v + (v & 1)
}

/// Radius of the visible disc at scale `s`.
pub fn chip_r(s: f32) -> f32 {
    CHIP_PX * 0.5 * s
}

/// The disc's box inside a hit square.
pub fn disc_box(hit: &IRect, s: f32) -> IRect {
    let (cx, cy) = ((hit.l + hit.r) as f32 * 0.5, (hit.t + hit.b) as f32 * 0.5);
    let r = chip_r(s);
    IRect::around(cx - r, cy - r, cx + r, cy + r, 0.0)
}

/// Where a group's button goes: the hit square, on the top right corner of `anchor` when that is
/// clear, else moved out along that corner (then the other corners) until the disc keeps at least
/// 2 px from everything in `keep` (targets, labels, other buttons, the bar). Always inside `work`.
pub fn place_chip(anchor: IRect, keep: &[IRect], work: IRect, s: f32) -> IRect {
    let side = hit_side(s);
    let half = side as f32 * 0.5;
    let r = chip_r(s);
    let margin = 2.0 * s;
    let edge = 4.0 * s;
    let clamp = |c: Pt| -> Pt {
        let fit = |v: f32, lo: f32, hi: f32| if lo > hi { (lo + hi) * 0.5 } else { v.clamp(lo, hi) };
        (
            fit(c.0, work.l as f32 + edge + half, work.r as f32 - edge - half),
            fit(c.1, work.t as f32 + edge + half, work.b as f32 - edge - half),
        )
    };
    let square = |c: Pt| {
        let l = (c.0 - half).round() as i32;
        let t = (c.1 - half).round() as i32;
        IRect::new(l, t, l + side, t + side)
    };
    let clear = |c: Pt| keep.iter().all(|k| k.is_empty() || dist_f(c, k) >= r + margin);
    let (l, t, rr, b) = (anchor.l as f32, anchor.t as f32, anchor.r as f32, anchor.b as f32);
    let corners = [(rr, t, 1.0, -1.0), (l, t, -1.0, -1.0), (rr, b, 1.0, 1.0), (l, b, -1.0, 1.0)];
    let mut first = None;
    for (cx, cy, sx, sy) in corners {
        for k in 0..=10 {
            let d = k as f32 * r * 0.5;
            for (ax, ay) in [(1.0, 1.0), (1.0, 0.0), (0.0, 1.0)] {
                let c = clamp((cx + sx * d * ax, cy + sy * d * ay));
                first.get_or_insert(c);
                if clear(c) {
                    return square(c);
                }
            }
        }
    }
    square(first.unwrap_or((rr, t)))
}

/// What the overlay keeps clear of when placing buttons: every group's targets and labels, and the bar.
pub fn keep_all(groups: &[&Group], bar: Option<IRect>) -> Vec<IRect> {
    let mut v: Vec<IRect> = groups.iter().flat_map(|g| g.keep().copied()).collect();
    v.extend(bar);
    v
}

/// Buttons for every group, in order; each keeps clear of the ones placed before it.
pub fn place_all(groups: &[&Group], bar: Option<IRect>, mons: &[MonitorInfo]) -> Vec<(IRect, f32)> {
    let mut keep = keep_all(groups, bar);
    let mut out = Vec::with_capacity(groups.len());
    for g in groups {
        let a = g.anchor();
        let m = crate::scene::monitor_at(mons, ((a.l + a.r) as f32 * 0.5, (a.t + a.b) as f32 * 0.5));
        let s = m.dpi as f32 / 96.0;
        let hit = place_chip(a, &keep, ir(&m.work), s);
        keep.push(disc_box(&hit, s));
        out.push((hit, s));
    }
    out
}

/// Where "Clear all" goes: just above the bar (a row higher when a reply card is there), or near
/// the bottom centre of the monitor holding `at` when there is no bar. Clear of `keep`.
pub fn place_clear_all(w: f32, bar: Option<IRect>, at: Pt, mons: &[MonitorInfo], keep: &[IRect]) -> (IRect, f32) {
    let probe = bar.map_or(at, |b| ((b.l + b.r) as f32 * 0.5, (b.t + b.b) as f32 * 0.5));
    let s = crate::scene::monitor_at(mons, probe).dpi as f32 / 96.0;
    let h = (CLEAR_H * s).round();
    let bar_r = bar.map(|b| crate::Rect {
        left: b.l,
        top: b.t,
        right: b.r,
        bottom: b.b,
    });
    let (bx, _) = crate::reply::place_in(w, h, None, bar_r.as_ref(), at, mons, s, keep, true);
    (bx, s)
}

// ---------------------------------------------------------------- the proximity state machine

/// A 0..=1 opacity easing towards on or off over [`FADE_MS`]. Times are milliseconds on any clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fader {
    from: f32,
    to: f32,
    start: f64,
    ms: f64,
}

impl Default for Fader {
    fn default() -> Fader {
        Fader {
            from: 0.0,
            to: 0.0,
            start: 0.0,
            ms: FADE_MS,
        }
    }
}

impl Fader {
    pub fn alpha(&self, now: f64) -> f32 {
        if self.ms <= 0.0 {
            return self.to;
        }
        let t = ((now - self.start) / self.ms).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * crate::anim::ease_in_out(t) as f32
    }

    /// Head for on or off from wherever it is now. `motion` off makes it instant.
    pub fn set(&mut self, on: bool, now: f64, motion: bool) {
        let to = if on { 1.0 } else { 0.0 };
        if self.to != to {
            self.from = self.alpha(now);
            self.to = to;
            self.start = now;
            self.ms = if motion { FADE_MS } else { 0.0 };
        }
    }

    pub fn target(&self) -> bool {
        self.to > 0.5
    }

    /// Still fading.
    pub fn busy(&self, now: f64) -> bool {
        self.ms > 0.0 && now - self.start < self.ms && self.from != self.to
    }
}

/// One button's state: whether it shows, and hover and press.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Chip {
    /// Reply cards and "Clear all": shown whatever the pointer does.
    pub always: bool,
    pub fade: Fader,
    /// The pointer is near the group (with [`LEAVE_PX`] of hysteresis).
    pub near: bool,
    pub hover: bool,
    pub pressed: bool,
}

impl Chip {
    pub fn new(always: bool) -> Chip {
        Chip { always, ..Chip::default() }
    }

    /// Feed the pointer (`None`: unknown). `zone` is the group's bounds with its button; `hit` the
    /// button's hit square; `s` the scale.
    pub fn update(&mut self, pointer: Option<(i32, i32)>, zone: &IRect, hit: &IRect, s: f32, now: f64, motion: bool) {
        let d = pointer.map(|p| dist(p, zone));
        let enter = d.is_some_and(|d| d <= NEAR_PX * s);
        let stay = d.is_some_and(|d| d <= (NEAR_PX + LEAVE_PX) * s);
        self.near = enter || (self.near && stay);
        let on = self.always || self.near || self.pressed;
        self.fade.set(on, now, motion);
        self.hover = on && pointer.is_some_and(|p| contains(hit, p));
    }

    /// A real press on the button. Ignored while it is not showing.
    pub fn press(&mut self) {
        if self.fade.target() {
            self.pressed = true;
        }
    }

    /// A real release: true when it completes a click (pressed, released over the button).
    pub fn release(&mut self, inside: bool) -> bool {
        let click = self.pressed && inside;
        self.pressed = false;
        click
    }

    pub fn cancel(&mut self) {
        self.pressed = false;
    }

    pub fn face(&self) -> Face {
        Face {
            hover: self.hover,
            pressed: self.pressed,
        }
    }
}

/// Pointer events from a button window (real input only; injected input never becomes one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonEvent {
    Press(isize),
    Release {
        hwnd: isize,
        inside: bool,
    },
    /// Capture lost: the press does not count.
    Cancel(isize),
}

/// skyclimb's injection signature in the high 16 bits of `dwExtraInfo` (skyclimb-input).
pub const SIGNATURE_BASE: u32 = 0x5C1B_0000;
const SIGNATURE_MASK: u32 = 0xFFFF_0000;
/// `LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED`.
const LLMHF_ANY_INJECTED: u32 = 0x1 | 0x2;

/// A low-level hook event that is not the user's own hand: injected by any program, or carrying
/// skyclimb's signature.
pub fn hook_injected(flags: u32, extra: usize) -> bool {
    flags & LLMHF_ANY_INJECTED != 0 || (extra as u32) & SIGNATURE_MASK == SIGNATURE_BASE
}

/// A button message counts only when Windows says it came from hardware and it does not carry
/// skyclimb's signature.
pub fn real_click(hardware: bool, extra: usize) -> bool {
    hardware && (extra as u32) & SIGNATURE_MASK != SIGNATURE_BASE
}

/// The pointer watch's zones: which ones the pointer is in, so the overlay is woken only when that
/// changes.
#[derive(Debug, Clone, Default)]
pub struct Zones {
    zones: Vec<IRect>,
    inside: Vec<bool>,
    pub pos: Option<(i32, i32)>,
}

impl Zones {
    pub fn set(&mut self, zones: Vec<IRect>) {
        self.inside = zones.iter().map(|z| self.pos.is_some_and(|p| contains(z, p))).collect();
        self.zones = zones;
    }

    /// Record a move. True when the pointer entered or left a zone.
    pub fn moved(&mut self, p: (i32, i32)) -> bool {
        self.pos = Some(p);
        let mut changed = false;
        for (z, inside) in self.zones.iter().zip(self.inside.iter_mut()) {
            let now = contains(z, p);
            if now != *inside {
                *inside = now;
                changed = true;
            }
        }
        changed
    }
}

/// Grow a rect by `d` on every side.
pub fn grow(r: &IRect, d: i32) -> IRect {
    IRect::new(r.l - d, r.t - d, r.r + d, r.b + d)
}

/// The zones to watch for one group: entering, leaving, and its button.
pub fn zones_for(zone: &IRect, hit: &IRect, s: f32) -> [IRect; 3] {
    [
        grow(zone, (NEAR_PX * s).ceil() as i32),
        grow(zone, ((NEAR_PX + LEAVE_PX) * s).ceil() as i32),
        *hit,
    ]
}

// ---------------------------------------------------------------- the look

/// Hover and press.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Face {
    pub hover: bool,
    pub pressed: bool,
}

/// The buttons' colours: the pill's and the reply card's surfaces in the app theme.
#[derive(Debug, Clone, Copy)]
pub struct ChipSkin {
    pub surface: Rgb,
    pub surface2: Rgb,
    pub line: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
    pub edge: Rgb,
    pub edge_alpha: f32,
    pub shadow: f32,
}

fn mix(a: Rgb, b: Rgb, k: f32) -> Rgb {
    Rgb(a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k, a.2 + (b.2 - a.2) * k)
}

impl ChipSkin {
    pub fn of(tok: &crate::tokens::Tokens) -> ChipSkin {
        if tok.high_contrast {
            return ChipSkin {
                surface: tok.panel,
                surface2: mix(tok.panel, tok.panel_text, 0.2),
                line: tok.panel_edge,
                text: tok.panel_text,
                muted: tok.panel_text,
                edge: tok.panel_edge,
                edge_alpha: 1.0,
                shadow: 0.0,
            };
        }
        let k = if tok.light {
            crate::reply::Skin::light()
        } else {
            crate::reply::Skin::dark()
        };
        let (surface2, line) = if tok.light {
            (Rgb::from_u32(0xEDEDF1), Rgb::from_u32(0xD9D9DE))
        } else {
            (Rgb::from_u32(0x2A2A30), Rgb::from_u32(0x3A3A41))
        };
        ChipSkin {
            surface: k.surface,
            surface2,
            line,
            text: k.text,
            muted: k.muted,
            edge: k.edge,
            edge_alpha: k.edge_alpha,
            shadow: k.shadow,
        }
    }

    fn fill(&self, f: Face) -> Rgb {
        if f.pressed {
            mix(self.surface, self.muted, 0.45)
        } else if f.hover {
            self.surface2
        } else {
            self.surface
        }
    }

    fn ink(&self, f: Face) -> Rgb {
        if f.pressed || f.hover { self.text } else { self.muted }
    }
}

/// Almost invisible paint over the whole hit area: a layered window lets clicks through where its
/// pixels are fully transparent, so the corners of the square need a trace of alpha to take a click.
fn catcher(ops: &mut Vec<Op>, r: &IRect) {
    ops.push(Op::Fill {
        l: r.l as f32,
        t: r.t as f32,
        r: r.r as f32,
        b: r.b as f32,
        radius: 0.0,
        color: Rgb(0.0, 0.0, 0.0),
        alpha: 2.0 / 255.0,
    });
}

fn cross(ops: &mut Vec<Op>, c: Pt, arm: f32, width: f32, color: Rgb) {
    for (dx, dy) in [(1.0, 1.0), (1.0, -1.0)] {
        ops.push(Op::Stroke {
            pts: vec![(c.0 - arm * dx, c.1 - arm * dy), (c.0 + arm * dx, c.1 + arm * dy)],
            closed: false,
            width,
            color,
            alpha: 1.0,
            dash: None,
            upto: None,
        });
    }
}

/// The round close button filling the hit square `hit`.
pub fn chip_ops(hit: &IRect, s: f32, skin: &ChipSkin, face: Face) -> Vec<Op> {
    let mut ops = Vec::with_capacity(8);
    catcher(&mut ops, hit);
    let c = ((hit.l + hit.r) as f32 * 0.5, (hit.t + hit.b) as f32 * 0.5);
    let r = chip_r(s) - if face.pressed { 0.75 * s } else { 0.0 };
    for (grow, dy, a) in [(1.0, 1.0, 0.45), (2.5, 1.5, 0.16)] {
        ops.push(Op::Disc {
            c: (c.0, c.1 + dy * s),
            r: r + grow * s,
            color: Rgb(0.0, 0.0, 0.0),
            alpha: a * skin.shadow,
        });
    }
    ops.push(Op::Disc {
        c,
        r,
        color: skin.fill(face),
        alpha: 1.0,
    });
    let ring: Vec<Pt> = (0..48)
        .map(|i| {
            let a = i as f32 / 48.0 * std::f32::consts::TAU;
            (c.0 + (r - 0.5 * s) * a.cos(), c.1 + (r - 0.5 * s) * a.sin())
        })
        .collect();
    ops.push(Op::Stroke {
        pts: ring,
        closed: true,
        width: s,
        color: skin.edge,
        alpha: skin.edge_alpha,
        dash: None,
        upto: None,
    });
    cross(&mut ops, c, 3.75 * s, 1.6 * s, skin.ink(face));
    ops
}

/// The "Clear all" label, and the chip's width for it.
pub fn clear_label(text: &mut dyn TextSource, s: f32) -> Option<(Arc<crate::raster::TextMask>, f32)> {
    let m = text.text(CLEAR_LABEL, CLEAR_TEXT_PX * s, true, 400.0 * s, 1)?;
    let w = (12.0 + 9.0 + 7.0 + 14.0) * s + m.w as f32;
    Some((m, w.round()))
}

/// The "Clear all" chip filling `b`: a pill with a cross and the words, in the pill's language.
pub fn clear_all_ops(b: &IRect, s: f32, skin: &ChipSkin, face: Face, label: Arc<crate::raster::TextMask>) -> Vec<Op> {
    let mut ops = Vec::with_capacity(10);
    let (l, t, r, bt) = (b.l as f32, b.t as f32, b.r as f32, b.b as f32);
    // The window is a little larger than the pill for its shadow; the pill itself takes the click.
    let pad = (3.0 * s).round();
    let (pl, pt, pr, pb) = (l + pad, t + pad, r - pad, bt - pad);
    catcher(&mut ops, &IRect::new(pl as i32, pt as i32, pr as i32, pb as i32));
    let radius = (pb - pt) * 0.5;
    for (grow, dy, a) in [(1.0, 1.0, 0.45), (2.5, 1.5, 0.16)] {
        let g = grow * s;
        ops.push(Op::Fill {
            l: pl - g,
            t: pt - g + dy * s,
            r: pr + g,
            b: pb + g + dy * s,
            radius: radius + g,
            color: Rgb(0.0, 0.0, 0.0),
            alpha: a * skin.shadow,
        });
    }
    let inset = if face.pressed { 0.75 * s } else { 0.0 };
    ops.push(Op::Fill {
        l: pl + inset,
        t: pt + inset,
        r: pr - inset,
        b: pb - inset,
        radius: radius - inset,
        color: skin.fill(face),
        alpha: 1.0,
    });
    let e = 0.5 * s;
    ops.push(Op::Stroke {
        pts: draw::round_rect_path(pl + e, pt + e, pr - e, pb - e, radius - e),
        closed: true,
        width: s,
        color: skin.edge,
        alpha: skin.edge_alpha,
        dash: None,
        upto: None,
    });
    let cy = (pt + pb) * 0.5;
    let cx = pl + 12.0 * s + 4.5 * s;
    cross(&mut ops, (cx, cy), 3.5 * s, 1.5 * s, skin.ink(face));
    let tx = (cx + 4.5 * s + 7.0 * s).round() as i32;
    let ty = (cy - label.h as f32 * 0.5).round() as i32;
    ops.push(Op::Text {
        x: tx,
        y: ty,
        mask: label,
        color: skin.text,
        alpha: 1.0,
    });
    ops
}

/// The window box for a "Clear all" pill box `pill` (room for the shadow).
pub fn clear_window(pill: &IRect, s: f32) -> IRect {
    grow(pill, (3.0 * s).round() as i32)
}

/// The reply that should join a mark group: the newest group with a target the reply is about.
pub fn join_for(about: &IRect, candidates: &[(String, IRect)]) -> Option<String> {
    let a = grow(about, 2);
    candidates
        .iter()
        .rev()
        .find(|(_, r)| !a.intersect(r).is_empty())
        .map(|(k, _)| k.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Look, tests_support::FakeText};
    use crate::{AnnotOptions, Color, HighlightStyle, Rect, Side};

    fn mon(x: i32, y: i32, w: i32, h: i32, dpi: u32) -> MonitorInfo {
        let r = Rect::from_xywh(x, y, w, h);
        MonitorInfo {
            rect: r,
            work: Rect {
                bottom: r.bottom - (48 * dpi / 96) as i32,
                ..r
            },
            dpi,
            primary: x == 0,
        }
    }

    fn build(shape: &Shape, mons: &[MonitorInfo]) -> Member {
        let look = Look::still(Rgb::from_u32(0xF2542D), Rgb(1.0, 1.0, 1.0));
        let sc = crate::scene::build_avoiding(shape, &look, mons, &mut FakeText, &[]);
        member(shape, &sc.ops, &sc.facts)
    }

    fn disc_clear(hit: &IRect, s: f32, r: &IRect) -> bool {
        let c = ((hit.l + hit.r) as f32 * 0.5, (hit.t + hit.b) as f32 * 0.5);
        dist_f(c, r) >= chip_r(s) + 1.0 * s
    }

    #[test]
    fn auto_sets_follow_the_rules() {
        let r = Rect::from_xywh(10, 10, 50, 20);
        let hl = Shape::Highlight {
            rect: r,
            style: HighlightStyle::Outline,
            fill: false,
        };
        assert_eq!(auto_set(&hl, &AnnotOptions::group("marks"), 1).as_deref(), Some("marks"));
        assert_eq!(auto_set(&hl, &AnnotOptions::default(), 1), None, "no group, no set");
        assert_eq!(auto_set(&hl, &AnnotOptions::group("marks").ttl(2500), 1), None, "short lived");
        assert_eq!(
            auto_set(&hl, &AnnotOptions::group("marks").ttl(90_000), 1).as_deref(),
            Some("marks")
        );
        for g in OWN_GROUPS {
            assert_eq!(auto_set(&hl, &AnnotOptions::group(*g), 1), None, "{g}");
        }
        assert_eq!(
            auto_set(&hl, &AnnotOptions::group("approval").dismiss_as("x"), 1).as_deref(),
            Some("x")
        );
        assert_eq!(auto_set(&hl, &AnnotOptions::group("marks").keep(), 1), None);
        let reply = |kind| Shape::Reply {
            text: "Hi".into(),
            kind,
            about: None,
            near: None,
            at: (0, 0),
            avoid: vec![],
        };
        assert_eq!(
            auto_set(&reply(ReplyKind::Answer), &AnnotOptions::group("reply").ttl(2500), 7).as_deref(),
            Some("reply")
        );
        assert_eq!(
            auto_set(&reply(ReplyKind::Answer), &AnnotOptions::default(), 7).as_deref(),
            Some("reply-7")
        );
        assert_eq!(auto_set(&reply(ReplyKind::Status), &AnnotOptions::group("status"), 7), None);
        assert_eq!(auto_set(&reply(ReplyKind::Status), &AnnotOptions::group("x"), 7), None);
        let hints = Shape::Grid {
            area: Rect::from_xywh(0, 0, 90, 90),
            depth: 0,
        };
        assert_eq!(auto_set(&hints, &AnnotOptions::group("marks"), 1), None);
    }

    #[test]
    fn a_reply_joins_the_newest_group_it_is_about() {
        let c = vec![
            ("m1".to_string(), IRect::new(0, 0, 50, 20)),
            ("m2".to_string(), IRect::new(100, 0, 150, 20)),
            ("m3".to_string(), IRect::new(100, 0, 150, 20)),
        ];
        assert_eq!(join_for(&IRect::new(100, 0, 150, 20), &c).as_deref(), Some("m3"));
        assert_eq!(join_for(&IRect::new(0, 0, 50, 20), &c).as_deref(), Some("m1"));
        assert_eq!(join_for(&IRect::new(400, 400, 450, 420), &c), None);
    }

    /// The button never covers a target or a label, and stays on its monitor, at 100, 125 and 150 %,
    /// in the middle of the screen and at every edge and corner.
    #[test]
    fn placement_keeps_clear_of_targets_and_labels_and_stays_on_screen() {
        for dpi in [96u32, 120, 144] {
            let s = dpi as f32 / 96.0;
            let px = |v: f32| (v * s).round() as i32;
            let mons = vec![mon(0, 0, px(1600.0), px(900.0), dpi), mon(px(1600.0), 0, 1920, 1080, 96)];
            let work = mons[0].work;
            let (w, h) = (px(110.0), px(30.0));
            let spots = [
                (px(600.0), px(400.0), "middle"),
                (work.right - w - 2, 2, "top right corner"),
                (2, 2, "top left corner"),
                (work.right - w - 2, work.bottom - h - 2, "bottom right corner"),
                (2, work.bottom - h - 2, "bottom left corner"),
                (px(700.0), 0, "top edge"),
                (work.right - w, px(400.0), "right edge next to the other monitor"),
            ];
            for (x, y, name) in spots {
                let target = Rect::from_xywh(x, y, w, h);
                let shapes = [
                    vec![Shape::Highlight {
                        rect: target,
                        style: HighlightStyle::Outline,
                        fill: false,
                    }],
                    vec![
                        Shape::Circle {
                            rect: target,
                            enclose: true,
                        },
                        Shape::Label {
                            text: "Save your work here".into(),
                            anchor: crate::Anchor::Rect(target),
                            placement: Side::Auto,
                        },
                    ],
                    vec![
                        Shape::Target {
                            rect: target,
                            state: crate::TargetState::Active,
                            n: Some(2),
                        },
                        Shape::ArrowTo {
                            rect: target,
                            from: None,
                            side: Side::Auto,
                        },
                    ],
                    vec![Shape::Reply {
                        text: "Export saves a PDF copy of this report.".into(),
                        kind: ReplyKind::Answer,
                        about: Some(target),
                        near: None,
                        at: (0, 0),
                        avoid: vec![],
                    }],
                ];
                for (i, set) in shapes.iter().enumerate() {
                    let members: Vec<Member> = set.iter().map(|sh| build(sh, &mons)).collect();
                    let refs: Vec<&Member> = members.iter().collect();
                    let g = Group::of(&refs).expect("drawn");
                    let placed = place_all(&[&g], None, &mons);
                    let (hit, sc) = placed[0];
                    assert_eq!(sc, s);
                    assert!(hit.w() >= (24.0 * s) as i32, "{name}: hit {hit:?} too small");
                    for k in g.keep() {
                        assert!(disc_clear(&hit, s, k), "{dpi} {name} set {i}: button {hit:?} covers {k:?}");
                    }
                    assert!(
                        hit.l >= work.left && hit.t >= work.top && hit.r <= work.right && hit.b <= work.bottom,
                        "{dpi} {name} set {i}: {hit:?} leaves {work:?}"
                    );
                    // Near the anchor's top right corner when there is room there.
                    if name == "middle" {
                        let a = g.anchor();
                        let c = ((hit.l + hit.r) / 2, (hit.t + hit.b) / 2);
                        assert!(c.0 >= a.r - px(16.0) && c.1 <= a.t + px(16.0), "{dpi} set {i}: {c:?} vs {a:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_reply_cards_button_sits_on_its_corner_clear_of_the_text() {
        let mons = vec![mon(0, 0, 1600, 900, 96)];
        let card = IRect::new(400, 300, 700, 360);
        let g = Group {
            bounds: card,
            card: Some(card),
            targets: vec![],
            labels: vec![card_text(card, 1.0)],
            strokes: vec![],
        };
        let (hit, s) = place_all(&[&g], None, &mons)[0];
        let c = ((hit.l + hit.r) / 2, (hit.t + hit.b) / 2);
        assert_eq!(c, (700, 300), "on the corner");
        assert!(disc_clear(&hit, s, &card_text(card, s)));
    }

    #[test]
    fn a_button_keeps_off_a_ring_at_the_screen_edge() {
        // A ring round a control in a window's top right corner: the ring reaches past the
        // work area's top, so the corner spot is clamped down onto the line unless the stroke
        // counts as something to keep clear of.
        for dpi in [96u32, 144] {
            let s = dpi as f32 / 96.0;
            let k = |v: f32| (v * s).round() as i32;
            let mons = vec![mon(0, 0, k(900.0), k(560.0), dpi)];
            let target = crate::Rect::from_xywh(k(836.0), k(28.0), k(32.0), k(30.0));
            let strokes = ring_boxes(&target, true, s);
            let g = Group {
                bounds: strokes.iter().copied().reduce(|a, b| a.union(&b)).unwrap(),
                targets: vec![ir(&target)],
                strokes: strokes.clone(),
                ..Group::default()
            };
            let (hit, s2) = place_all(&[&g], None, &mons)[0];
            for r in &strokes {
                assert!(disc_clear(&hit, s2, r), "{dpi}: {hit:?} on the ring at {r:?}");
            }
        }
    }

    #[test]
    fn two_buttons_never_overlap() {
        let mons = vec![mon(0, 0, 1600, 900, 96)];
        let a = Group {
            bounds: IRect::new(400, 300, 500, 330),
            ..Group::default()
        };
        let b = Group {
            bounds: IRect::new(400, 300, 500, 331),
            ..Group::default()
        };
        let p = place_all(&[&a, &b], None, &mons);
        assert!(disc_box(&p[0].0, 1.0).intersect(&disc_box(&p[1].0, 1.0)).is_empty(), "{p:?}");
    }

    #[test]
    fn hit_testing_scales_with_dpi() {
        for (dpi, side) in [(96u32, 28), (120, 36), (144, 42)] {
            let s = dpi as f32 / 96.0;
            assert_eq!(hit_side(s), side);
            assert!(hit_side(s) as f32 >= 24.0 * s);
            let hit = place_chip(IRect::new(500, 500, 600, 530), &[], IRect::new(0, 0, 1920, 1080), s);
            assert_eq!((hit.w(), hit.h()), (side, side));
            // Every corner of the square takes the click; one pixel outside does not.
            for p in [(hit.l, hit.t), (hit.r - 1, hit.t), (hit.l, hit.b - 1), (hit.r - 1, hit.b - 1)] {
                assert!(contains(&hit, p), "{dpi}: {p:?}");
            }
            for p in [(hit.l - 1, hit.t), (hit.r, hit.t), (hit.l, hit.b), (hit.l, hit.t - 1)] {
                assert!(!contains(&hit, p), "{dpi}: {p:?}");
            }
            // The catcher paints the whole square, so the layered window takes clicks at its corners.
            let ops = chip_ops(&hit, s, &ChipSkin::of(&crate::tokens::Tokens::default()), Face::default());
            let cv = draw::render(&ops, hit);
            for p in [(hit.l, hit.t), (hit.r - 1, hit.b - 1)] {
                assert!(cv.alpha_at(p.0, p.1) > 0.0, "{dpi}: corner {p:?} would let the click through");
            }
        }
    }

    #[test]
    fn the_button_fades_in_near_the_group_and_out_away_from_it() {
        let zone = IRect::new(500, 500, 600, 530);
        let hit = IRect::new(590, 476, 618, 504);
        let mut c = Chip::new(false);
        // Far: hidden.
        c.update(Some((800, 515)), &zone, &hit, 1.0, 0.0, true);
        assert!(!c.near && c.fade.alpha(0.0) == 0.0);
        // Within 48 px: fades in over 100 ms.
        c.update(Some((640, 515)), &zone, &hit, 1.0, 10.0, true);
        assert!(c.near && c.fade.busy(60.0));
        assert!(c.fade.alpha(60.0) > 0.0 && c.fade.alpha(60.0) < 1.0);
        assert_eq!(c.fade.alpha(110.0), 1.0);
        // A little further than 48 px: still shown (hysteresis).
        c.update(Some((654, 515)), &zone, &hit, 1.0, 200.0, true);
        assert!(c.near && c.fade.alpha(300.0) == 1.0);
        // Well away: fades out.
        c.update(Some((700, 515)), &zone, &hit, 1.0, 400.0, true);
        assert!(!c.near);
        assert_eq!(c.fade.alpha(510.0), 0.0);
        // Over the button: hover.
        c.update(Some((600, 490)), &zone, &hit, 1.0, 600.0, true);
        assert!(c.hover && c.near);
        // Pressed, then the pointer slips away: stays while pressed.
        c.press();
        c.update(Some((900, 900)), &zone, &hit, 1.0, 700.0, true);
        assert!(c.pressed && c.fade.target() && !c.hover);
        assert!(!c.release(false), "released off the button: no click");
        // Unknown pointer: hidden. At 150 %, 48 px becomes 72.
        c.update(None, &zone, &hit, 1.0, 800.0, true);
        assert!(!c.fade.target());
        c.update(Some((600 + 70, 515)), &zone, &hit, 1.5, 900.0, true);
        assert!(c.near);
        // Reduced motion: no fade.
        let mut d = Chip::new(false);
        d.update(Some((640, 515)), &zone, &hit, 1.0, 0.0, false);
        assert_eq!(d.fade.alpha(0.0), 1.0);
        // Reply cards: always.
        let mut r = Chip::new(true);
        r.update(None, &zone, &hit, 1.0, 0.0, false);
        assert!(r.fade.target());
    }

    #[test]
    fn a_click_needs_a_press_and_a_release_on_the_button() {
        let mut c = Chip::new(true);
        c.fade.set(true, 0.0, false);
        assert!(!c.release(true), "a release with no press is not a click");
        c.press();
        assert!(c.release(true));
        c.press();
        c.cancel();
        assert!(!c.release(true), "capture lost");
        // Hidden buttons ignore presses.
        let mut h = Chip::new(false);
        h.press();
        assert!(!h.release(true));
    }

    #[test]
    fn injected_input_never_counts() {
        // LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED, skyclimb's signature.
        assert!(hook_injected(0x1, 0));
        assert!(hook_injected(0x2, 0));
        assert!(hook_injected(0, 0x5C1B_1234));
        assert!(!hook_injected(0, 0));
        assert!(!hook_injected(0, 0x1234_5678));
        // Button messages: hardware only, and never with the signature.
        assert!(real_click(true, 0));
        assert!(!real_click(false, 0));
        assert!(!real_click(true, 0x5C1B_00FF));
    }

    #[test]
    fn the_watch_wakes_only_on_zone_crossings() {
        let mut z = Zones::default();
        z.set(vec![IRect::new(0, 0, 100, 100), IRect::new(90, 90, 120, 120)]);
        assert!(!z.moved((300, 300)));
        assert!(!z.moved((310, 300)));
        assert!(z.moved((50, 50)));
        assert!(!z.moved((60, 50)));
        assert!(z.moved((95, 95)));
        assert!(z.moved((115, 115)));
        assert!(z.moved((300, 300)));
        // New zones take the pointer's place from its last position: no false crossing.
        z.set(vec![IRect::new(250, 250, 350, 350)]);
        assert!(!z.moved((301, 300)));
        assert!(z.moved((400, 400)));
    }

    #[test]
    fn clear_all_sits_above_the_bar_clear_of_a_reply() {
        let mons = vec![mon(0, 0, 1920, 1080, 96)];
        let bar = IRect::new(790, 970, 1130, 1014);
        let (b, s) = place_clear_all(110.0, Some(bar), (0.0, 0.0), &mons, &[]);
        assert_eq!(s, 1.0);
        assert!(b.b <= bar.t && b.t >= bar.t - 60, "{b:?}");
        assert!(((b.l + b.r) / 2 - 960).abs() <= 2);
        let reply = IRect::new(b.l - 100, b.t - 4, b.r + 100, b.b + 4);
        let (b2, _) = place_clear_all(110.0, Some(bar), (0.0, 0.0), &mons, &[reply]);
        assert!(b2.intersect(&reply).is_empty() && b2.b <= bar.t, "{b2:?}");
        let (b3, _) = place_clear_all(110.0, None, (300.0, 300.0), &mons, &[]);
        assert!(b3.b <= mons[0].work.bottom && b3.t > 900, "{b3:?}");
    }

    #[test]
    fn a_mark_and_its_label_make_one_group() {
        let mons = vec![mon(0, 0, 1600, 900, 96)];
        let t = Rect::from_xywh(600, 400, 100, 30);
        let ring = build(&Shape::Circle { rect: t, enclose: true }, &mons);
        let label = build(
            &Shape::Label {
                text: "Here".into(),
                anchor: crate::Anchor::Rect(t),
                placement: Side::Auto,
            },
            &mons,
        );
        let g = Group::of(&[&ring, &label]).unwrap();
        assert!(g.bounds.union(&ring.extent.unwrap()) == g.bounds && g.bounds.union(&label.extent.unwrap()) == g.bounds);
        assert_eq!(g.labels.len(), 1);
        assert!(g.targets.contains(&ir(&t)));
        let _ = Color::Accent;
    }
}
