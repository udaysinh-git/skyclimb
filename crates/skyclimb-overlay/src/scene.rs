//! Turns an annotation [`Shape`] into drawing ops. Pure geometry, no Win32; text arrives through
//! [`TextSource`] so tests and previews can use the same path as the overlay.
//!
//! Sizes are written in logical (96 dpi) pixels and scaled by the DPI of the monitor the annotation's
//! anchor is on, so a highlight on a 150% monitor has a 1.5x thicker stroke than one on a 100% monitor.

use std::sync::Arc;

use crate::draw::{self, Dash, IRect, Op, Pt};
use crate::raster::{Rgb, TextMask};
use crate::sys::MonitorInfo;
use crate::{Anchor, Corner, HighlightStyle, Rect, Shape, Side, TextPos};

/// Stroke width of every outline, circle, arrow and line, in logical pixels.
pub const STROKE: f32 = 2.5;
/// Freehand strokes are a little heavier so they read as handwriting.
const FREEHAND: f32 = 3.0;
/// Leader lines from a label to its target.
const LEADER: f32 = 1.5;
/// A faint light rim on each side of a stroke, so it still separates from a background of its own colour.
const HALO: f32 = 0.5;
const HALO_ALPHA: f32 = 0.5;

/// Text box colours: near-black panel, white text, a faint light edge.
pub const PANEL: Rgb = Rgb(0.082, 0.086, 0.098);
/// Opaque, so text under a label or caption never shows through.
const PANEL_ALPHA: f32 = 1.0;
pub const WHITE: Rgb = Rgb(1.0, 1.0, 1.0);
/// Spotlight scrim colour (`0xRRGGBB`) and opacity.
pub const SCRIM_RGB: u32 = 0x0A0B0F;
pub const SCRIM_ALPHA: f32 = 0.5;

/// Labels: text size, padding, widest line, lines.
const LABEL_PX: f32 = 13.0;
const LABEL_MAX_W: f32 = 260.0;
/// Captions.
const CAPTION_PX: f32 = 15.0;
const CAPTION_MAX_W: f32 = 560.0;
const MAX_LINES: usize = 3;

pub trait TextSource {
    /// `s` wrapped to at most `max_lines` lines no wider than `max_w` pixels, as a coverage mask.
    fn text(&mut self, s: &str, px: f32, bold: bool, max_w: f32, max_lines: usize) -> Option<Arc<TextMask>>;
}

/// The animated parts of a frame.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub color: Rgb,
    /// Text colour on a fill of `color` (badges).
    pub ink: Rgb,
    /// Draw-on progress, 0..=1.
    pub draw: f32,
    /// Marching dash offset, logical pixels.
    pub phase: f32,
    /// Keep a label on this side (while it slides to a new anchor).
    pub side: Option<Side>,
    /// Visual tokens for guide shapes.
    pub tok: crate::tokens::Tokens,
    /// Milliseconds since the annotation appeared (drives pulses, scale in and shake).
    pub age: f32,
}

impl Look {
    pub fn still(color: Rgb, ink: Rgb) -> Look {
        Look {
            color,
            ink,
            draw: 1.0,
            phase: 0.0,
            side: None,
            tok: crate::tokens::Tokens::standard(0xF2542D),
            age: 1.0e6,
        }
    }
}

/// Geometry facts about a built scene, for layout decisions and tests.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Logical-to-physical scale used.
    pub scale: f32,
    /// Arrow tip.
    pub tip: Option<Pt>,
    /// Label or caption box.
    pub text_box: Option<IRect>,
    /// Side a label or arrow tail ended up on.
    pub side: Option<Side>,
    /// Spotlight holes, after merging overlaps.
    pub holes: Vec<IRect>,
}

pub struct Scene {
    pub ops: Vec<Op>,
    pub facts: Facts,
}

fn fallback_monitor() -> MonitorInfo {
    let r = Rect {
        left: -32768,
        top: -32768,
        right: 32767,
        bottom: 32767,
    };
    MonitorInfo {
        rect: r,
        work: r,
        dpi: 96,
        primary: true,
    }
}

fn contains(r: &Rect, p: Pt) -> bool {
    p.0 >= r.left as f32 && p.0 < r.right as f32 && p.1 >= r.top as f32 && p.1 < r.bottom as f32
}

/// The monitor holding a point, or the nearest one.
pub fn monitor_at(mons: &[MonitorInfo], p: Pt) -> MonitorInfo {
    if let Some(m) = mons.iter().find(|m| contains(&m.rect, p)) {
        return *m;
    }
    mons.iter()
        .min_by(|a, b| gap2(&a.rect, p).total_cmp(&gap2(&b.rect, p)))
        .copied()
        .unwrap_or_else(fallback_monitor)
}

fn gap2(r: &Rect, p: Pt) -> f32 {
    let dx = (r.left as f32 - p.0).max(0.0).max(p.0 - r.right as f32);
    let dy = (r.top as f32 - p.1).max(0.0).max(p.1 - r.bottom as f32);
    dx * dx + dy * dy
}

fn centre(r: &Rect) -> Pt {
    ((r.left + r.right) as f32 * 0.5, (r.top + r.bottom) as f32 * 0.5)
}

fn irect(r: &Rect) -> IRect {
    IRect::new(r.left, r.top, r.right, r.bottom)
}

/// A float box (l, t, r, b).
type FBox = (f32, f32, f32, f32);

fn fbox(r: &Rect) -> FBox {
    (r.left as f32, r.top as f32, r.right as f32, r.bottom as f32)
}

/// Draw a path with its light halo underneath. Dashed paths get dashed halos, so the gaps stay clear.
#[allow(clippy::too_many_arguments)]
fn stroke(ops: &mut Vec<Op>, pts: Vec<Pt>, closed: bool, width: f32, s: f32, color: Rgb, dash: Option<Dash>, upto: Option<f32>) {
    ops.push(Op::Stroke {
        pts: pts.clone(),
        closed,
        width: width + 2.0 * HALO * s,
        color: WHITE,
        alpha: HALO_ALPHA,
        dash: dash.map(|d| Dash {
            on: d.on + 2.0 * HALO * s,
            off: d.off - 2.0 * HALO * s,
            phase: d.phase + HALO * s,
        }),
        upto,
    });
    ops.push(Op::Stroke {
        pts,
        closed,
        width,
        color,
        alpha: 1.0,
        dash,
        upto,
    });
}

/// A dark rounded panel with a faint edge.
fn panel(ops: &mut Vec<Op>, b: IRect, radius: f32, s: f32) {
    let (l, t, r, bt) = (b.l as f32, b.t as f32, b.r as f32, b.b as f32);
    ops.push(Op::Fill {
        l,
        t,
        r,
        b: bt,
        radius,
        color: PANEL,
        alpha: PANEL_ALPHA,
    });
    let inset = 0.5 * s;
    ops.push(Op::Stroke {
        pts: draw::round_rect_path(l + inset, t + inset, r - inset, bt - inset, radius - inset),
        closed: true,
        width: s,
        color: WHITE,
        alpha: 0.14,
        dash: None,
        upto: None,
    });
}

/// Build the ops for one frame of `shape`.
pub fn build(shape: &Shape, look: &Look, mons: &[MonitorInfo], text: &mut dyn TextSource) -> Scene {
    build_avoiding(shape, look, mons, text, &[])
}

/// Build the ops for one frame of `shape`, keeping text boxes clear of `avoid` (other labels and callouts).
pub fn build_avoiding(shape: &Shape, look: &Look, mons: &[MonitorInfo], text: &mut dyn TextSource, avoid: &[IRect]) -> Scene {
    let mut ops = Vec::new();
    let mut f = Facts::default();
    match shape {
        Shape::Highlight { rect, style, fill } => {
            let s = scale_at(mons, centre(rect));
            f.scale = s;
            let inf = 4.0 * s;
            let (l, t, r, b) = (
                rect.left as f32 - inf,
                rect.top as f32 - inf,
                rect.right as f32 + inf,
                rect.bottom as f32 + inf,
            );
            let radius = 6.0 * s;
            if *fill {
                ops.push(Op::Fill {
                    l,
                    t,
                    r,
                    b,
                    radius,
                    color: look.color,
                    alpha: 0.12,
                });
            }
            let dash = (*style == HighlightStyle::Marching).then(|| Dash {
                on: 8.0 * s,
                off: 6.0 * s,
                phase: -look.phase * s,
            });
            stroke(
                &mut ops,
                draw::round_rect_path(l, t, r, b, radius),
                true,
                STROKE * s,
                s,
                look.color,
                dash,
                None,
            );
        }
        Shape::Circle { rect, enclose } => {
            let c = centre(rect);
            let s = scale_at(mons, c);
            f.scale = s;
            let (hw, hh) = (rect.width() as f32 * 0.5, rect.height() as f32 * 0.5);
            let (a, b) = if *enclose {
                (hw * 1.42 + 8.0 * s, hh * 1.42 + 8.0 * s)
            } else {
                (hw, hh)
            };
            let pts = hand_ellipse(c, a.max(8.0 * s), b.max(8.0 * s));
            let len = draw::path_len(&pts, false);
            stroke(&mut ops, pts, false, STROKE * s, s, look.color, None, Some(len * look.draw));
        }
        Shape::Arrow { from, to } => {
            let (p0, p1) = ((from.0 as f32, from.1 as f32), (to.0 as f32, to.1 as f32));
            let s = scale_at(mons, p1);
            f.scale = s;
            let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
            let mid = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
            let ctrl = (mid.0 + dy * 0.16, mid.1 - dx * 0.16);
            arrow(&mut ops, p0, ctrl, p1, s, look);
            f.tip = Some(p1);
        }
        Shape::ArrowTo { rect, from, side } => {
            let c = centre(rect);
            let m = monitor_at(mons, c);
            let s = m.dpi as f32 / 96.0;
            f.scale = s;
            let (tail, ctrl, tip, used) = arrow_to_path(fbox(rect), from.map(|p| (p.0 as f32, p.1 as f32)), *side, &m.work, s);
            arrow(&mut ops, tail, ctrl, tip, s, look);
            f.tip = Some(tip);
            f.side = Some(used);
        }
        Shape::Label {
            text: t,
            anchor,
            placement,
        } => {
            let target = match anchor {
                Anchor::Rect(r) => fbox(r),
                Anchor::Point(x, y) => (*x as f32, *y as f32, *x as f32, *y as f32),
            };
            let c = ((target.0 + target.2) * 0.5, (target.1 + target.3) * 0.5);
            let m = monitor_at(mons, c);
            let s = m.dpi as f32 / 96.0;
            f.scale = s;
            let clean = crate::anim::clean_label(t, crate::MAX_TEXT_CHARS).unwrap_or_default();
            let Some(mask) = text.text(&clean, LABEL_PX * s, false, LABEL_MAX_W * s, MAX_LINES) else {
                return Scene { ops, facts: f };
            };
            let (px, py) = ((10.0 * s).round(), (6.0 * s).round());
            let (bw, bh) = (mask.w as f32 + 2.0 * px, mask.h as f32 + 2.0 * py);
            let want = look.side.unwrap_or(*placement);
            let (bx, used) = if avoid.is_empty() || look.side.is_some() {
                place_box(bw, bh, target, want, &m.work, s)
            } else {
                let mut order = vec![Side::Bottom, Side::Top, Side::Right, Side::Left];
                if want != Side::Auto {
                    order.retain(|sd| *sd != want);
                    order.insert(0, want);
                }
                crate::gscene::place_clear(bw, bh, target, &order, &m.work, s, avoid)
            };
            // Leader from the box edge to the target edge, ending in a small dot.
            let (a, b) = leader(bx, target, used, s);
            ops.push(Op::Stroke {
                pts: vec![a, b],
                closed: false,
                width: LEADER * s + 2.0 * HALO * s,
                color: WHITE,
                alpha: HALO_ALPHA,
                dash: None,
                upto: None,
            });
            ops.push(Op::Stroke {
                pts: vec![a, b],
                closed: false,
                width: LEADER * s,
                color: look.color,
                alpha: 1.0,
                dash: None,
                upto: None,
            });
            ops.push(Op::Disc {
                c: b,
                r: 3.5 * s + HALO * s,
                color: WHITE,
                alpha: HALO_ALPHA,
            });
            ops.push(Op::Disc {
                c: b,
                r: 3.5 * s,
                color: look.color,
                alpha: 1.0,
            });
            panel(&mut ops, bx, 6.0 * s, s);
            ops.push(Op::Text {
                x: bx.l + px as i32,
                y: bx.t + py as i32,
                mask,
                color: WHITE,
                alpha: 1.0,
            });
            f.text_box = Some(bx);
            f.side = Some(used);
        }
        Shape::Badge { n, rect, corner } => {
            let (l, t, r, b) = fbox(rect);
            let (cx, cy, ox, oy) = match corner {
                Corner::TopLeft => (l, t, -1.0, -1.0),
                Corner::TopRight => (r, t, 1.0, -1.0),
                Corner::BottomLeft => (l, b, -1.0, 1.0),
                Corner::BottomRight => (r, b, 1.0, 1.0),
                Corner::Center => ((l + r) * 0.5, (t + b) * 0.5, 0.0, 0.0),
            };
            let s = scale_at(mons, (cx, cy));
            f.scale = s;
            let d = 22.0 * s;
            let rad = d * 0.5;
            let mask = text.text(&n.to_string(), 12.5 * s, true, 200.0 * s, 1);
            let w = mask.as_ref().map_or(d, |m| (m.w as f32 + 12.0 * s).max(d));
            // Mostly outside the corner, but never off the monitor.
            let mr = monitor_at(mons, (cx, cy)).rect;
            let ring = 2.0 * s;
            let c = (
                (cx + ox * rad * 0.55).clamp(mr.left as f32 + w * 0.5 + ring, mr.right as f32 - w * 0.5 - ring),
                (cy + oy * rad * 0.55).clamp(mr.top as f32 + rad + ring, mr.bottom as f32 - rad - ring),
            );
            let (bl, bt) = ((c.0 - w * 0.5).round(), (c.1 - rad).round());
            ops.push(Op::Fill {
                l: bl - ring,
                t: bt - ring,
                r: bl + w + ring,
                b: bt + d + ring,
                radius: rad + ring,
                color: WHITE,
                alpha: 1.0,
            });
            ops.push(Op::Fill {
                l: bl,
                t: bt,
                r: bl + w,
                b: bt + d,
                radius: rad,
                color: look.color,
                alpha: 1.0,
            });
            if let Some(m) = mask {
                let x = (bl + (w - m.w as f32) * 0.5).round() as i32;
                let y = (bt + (d - m.h as f32) * 0.5).round() as i32;
                ops.push(Op::Text {
                    x,
                    y,
                    mask: m,
                    color: look.ink,
                    alpha: 1.0,
                });
            }
            f.text_box = Some(IRect::around(bl, bt, bl + w, bt + d, 0.0));
        }
        Shape::Spotlight { rects } => {
            let holes = spotlight_holes(rects, mons);
            f.holes = holes.iter().map(|h| h.0).collect();
            f.scale = scale_at(mons, rects.first().map_or((0.0, 0.0), centre));
            let list: Vec<MonitorInfo> = if mons.is_empty() { vec![fallback_monitor()] } else { mons.to_vec() };
            for m in list {
                let area = irect(&m.rect);
                let mine: Vec<(IRect, f32)> = holes.iter().filter(|h| !h.0.intersect(&area).is_empty()).copied().collect();
                if !rects.is_empty() && mine.is_empty() {
                    continue;
                }
                ops.push(Op::Scrim {
                    area,
                    holes: mine,
                    color: Rgb::from_u32(SCRIM_RGB),
                    alpha: SCRIM_ALPHA,
                });
            }
        }
        Shape::Stroke { points } => {
            let pts: Vec<Pt> = points.iter().map(|p| (p.0 as f32, p.1 as f32)).collect();
            let s = scale_at(mons, pts[0]);
            f.scale = s;
            let path = draw::smooth(&dedupe(&pts), 8);
            let len = draw::path_len(&path, false);
            stroke(&mut ops, path, false, FREEHAND * s, s, look.color, None, Some(len * look.draw));
        }
        Shape::Line { from, to } => {
            let (p0, p1) = ((from.0 as f32, from.1 as f32), (to.0 as f32, to.1 as f32));
            let s = scale_at(mons, p0);
            f.scale = s;
            let len = draw::path_len(&[p0, p1], false);
            stroke(
                &mut ops,
                vec![p0, p1],
                false,
                STROKE * s,
                s,
                look.color,
                None,
                Some(len * look.draw),
            );
        }
        Shape::BoxText { text: t, pos } => {
            let (m, at) = match pos {
                TextPos::Caption(i) => {
                    let m = i
                        .and_then(|i| mons.get(i).copied())
                        .or_else(|| mons.iter().find(|m| m.primary).copied())
                        .unwrap_or_else(fallback_monitor);
                    (m, None)
                }
                TextPos::At(x, y) => (monitor_at(mons, (*x as f32, *y as f32)), Some((*x as f32, *y as f32))),
            };
            let s = m.dpi as f32 / 96.0;
            f.scale = s;
            let clean = crate::anim::clean_label(t, crate::MAX_TEXT_CHARS).unwrap_or_default();
            let Some(mask) = text.text(&clean, CAPTION_PX * s, false, CAPTION_MAX_W * s, MAX_LINES) else {
                return Scene { ops, facts: f };
            };
            let (px, py) = ((14.0 * s).round(), (9.0 * s).round());
            let (bw, bh) = (mask.w as f32 + 2.0 * px, mask.h as f32 + 2.0 * py);
            let w = &m.work;
            let (x, y) = match at {
                Some((x, y)) => (x - bw * 0.5, y),
                None => ((w.left + w.right) as f32 * 0.5 - bw * 0.5, w.bottom as f32 - 56.0 * s - bh),
            };
            let bx = clamp_box((x, y, x + bw, y + bh), w, 8.0 * s);
            panel(&mut ops, bx, 8.0 * s, s);
            ops.push(Op::Text {
                x: bx.l + px as i32,
                y: bx.t + py as i32,
                mask,
                color: WHITE,
                alpha: 1.0,
            });
            f.text_box = Some(bx);
        }
        Shape::Hints { .. } | Shape::Grid { .. } => crate::hints_draw::build(shape, look, mons, text, &mut ops, &mut f),
        Shape::Reply {
            text: t,
            kind,
            about,
            near,
            at,
            avoid: extra,
        } => {
            let mut keep: Vec<IRect> = extra.iter().map(irect).collect();
            keep.extend_from_slice(avoid);
            crate::reply::build(
                t,
                *kind,
                about.as_ref(),
                near.as_ref(),
                *at,
                look,
                mons,
                text,
                &keep,
                &mut ops,
                &mut f,
            )
        }
        _ => crate::gscene::build(shape, look, mons, text, avoid, &mut ops, &mut f),
    }
    Scene { ops, facts: f }
}

fn scale_at(mons: &[MonitorInfo], p: Pt) -> f32 {
    monitor_at(mons, p).dpi as f32 / 96.0
}

fn dedupe(pts: &[Pt]) -> Vec<Pt> {
    let mut out: Vec<Pt> = Vec::with_capacity(pts.len());
    for p in pts {
        if out.last().is_none_or(|q| (q.0 - p.0).abs() + (q.1 - p.1).abs() > 0.5) {
            out.push(*p);
        }
    }
    out
}

/// An ellipse drawn the way a hand draws it: a little more than one turn, slightly uneven, the end
/// overshooting the start just outside it.
fn hand_ellipse(c: Pt, a: f32, b: f32) -> Vec<Pt> {
    let start = -2.25f32;
    let sweep = std::f32::consts::TAU + 0.4;
    let per = std::f32::consts::PI * (a + b);
    let n = ((per / 3.0) as usize).clamp(64, 600);
    (0..=n)
        .map(|i| {
            let u = i as f32 / n as f32;
            let th = start + sweep * u;
            let k = 1.0 + 0.025 * (2.0 * th + 0.9).sin() + 0.035 * (u - 0.55);
            (c.0 + a * k * th.cos(), c.1 + b * k * th.sin())
        })
        .collect()
}

/// A curved arrow from `tail` through control point `ctrl` to `tip`, drawn up to `look.draw` of its length.
fn arrow(ops: &mut Vec<Op>, tail: Pt, ctrl: Pt, tip: Pt, s: f32, look: &Look) {
    let len = ((tip.0 - tail.0).powi(2) + (tip.1 - tail.1).powi(2)).sqrt();
    if len < 1.0 {
        return;
    }
    let n = ((len / 6.0) as usize).clamp(12, 96);
    let path = draw::quad(tail, ctrl, tip, n);
    let total = draw::path_len(&path, false);
    let shown = total * look.draw.clamp(0.0, 1.0);
    let head_len = (12.0 * s).min(total * 0.45);
    let head_w = 11.0 * s;
    let (end, _) = draw::point_at(&path, shown);
    let (back, _) = draw::point_at(&path, (shown - head_len).max(0.0));
    let (dx, dy) = (end.0 - back.0, end.1 - back.1);
    let dl = (dx * dx + dy * dy).sqrt();
    let shaft = (shown - head_len * 0.7).max(0.0);
    if shaft > 0.0 {
        stroke(ops, path, false, STROKE * s, s, look.color, None, Some(shaft));
    }
    if dl > 0.5 {
        let (ux, uy) = (dx / dl, dy / dl);
        let base = (end.0 - ux * head_len, end.1 - uy * head_len);
        let half = head_w * 0.5 * (dl / head_len).min(1.0);
        let tri = [
            end,
            (base.0 - uy * half, base.1 + ux * half),
            (base.0 + uy * half, base.1 - ux * half),
        ];
        // The triangle's corners are rounded by `round`, which grows it outward; pull it back so the tip
        // lands on `end`.
        let round = 0.8 * s;
        let pulled: Vec<Pt> = tri.iter().map(|p| (p.0 - ux * round * 1.6, p.1 - uy * round * 1.6)).collect();
        ops.push(Op::Poly {
            pts: pulled.clone(),
            round: round + HALO * s,
            color: WHITE,
            alpha: HALO_ALPHA,
        });
        ops.push(Op::Poly {
            pts: pulled,
            round,
            color: look.color,
            alpha: 1.0,
        });
    }
}

/// Tail, control point, tip and the side used for an arrow ending at the edge of `r`.
pub fn arrow_to_path(r: FBox, from: Option<Pt>, side: Side, work: &Rect, s: f32) -> (Pt, Pt, Pt, Side) {
    let gap = 5.0 * s;
    let (l, t, rt, b) = r;
    let c = ((l + rt) * 0.5, (t + b) * 0.5);
    let reach = 104.0 * s;
    if let Some(p) = from {
        let (dx, dy) = (p.0 - c.0, p.1 - c.1);
        let (hx, hy) = ((rt - l) * 0.5 + gap, (b - t) * 0.5 + gap);
        let tx = if dx.abs() > 1e-3 { hx / dx.abs() } else { f32::MAX };
        let ty = if dy.abs() > 1e-3 { hy / dy.abs() } else { f32::MAX };
        let k = tx.min(ty).min(1.0);
        let tip = (c.0 + dx * k, c.1 + dy * k);
        let (n, used) = if tx < ty {
            if dx < 0.0 {
                ((-1.0, 0.0), Side::Left)
            } else {
                ((1.0, 0.0), Side::Right)
            }
        } else if dy < 0.0 {
            ((0.0, -1.0), Side::Top)
        } else {
            ((0.0, 1.0), Side::Bottom)
        };
        let d = ((p.0 - tip.0).powi(2) + (p.1 - tip.1).powi(2)).sqrt();
        let ctrl = (tip.0 + n.0 * d * 0.5, tip.1 + n.1 * d * 0.5);
        return (p, ctrl, tip, used);
    }
    let space = |sd: Side| match sd {
        Side::Left => l - work.left as f32,
        Side::Right => work.right as f32 - rt,
        Side::Top => t - work.top as f32,
        Side::Bottom => work.bottom as f32 - b,
        Side::Auto => 0.0,
    };
    let need = reach + 24.0 * s;
    let order = [Side::Left, Side::Right, Side::Bottom, Side::Top];
    let used = match side {
        Side::Auto => order.iter().copied().find(|sd| space(*sd) >= need).unwrap_or_else(|| {
            order
                .iter()
                .copied()
                .max_by(|a, b| space(*a).total_cmp(&space(*b)))
                .unwrap_or(Side::Left)
        }),
        sd => sd,
    };
    let (tip, n) = match used {
        Side::Left => ((l - gap, c.1), (-1.0, 0.0)),
        Side::Right => ((rt + gap, c.1), (1.0, 0.0)),
        Side::Top => ((c.0, t - gap), (0.0, -1.0)),
        _ => ((c.0, b + gap), (0.0, 1.0)),
    };
    // Swing the tail to the side with more room along the edge, preferring up and left.
    let (tx, ty) = if n.0 != 0.0 {
        (0.0, if c.1 - work.top as f32 > reach { -1.0 } else { 1.0 })
    } else {
        (if c.0 - work.left as f32 > reach { -1.0 } else { 1.0 }, 0.0)
    };
    let m = 10.0 * s;
    let tail = (
        (tip.0 + n.0 * reach + tx * reach * 0.55).clamp(work.left as f32 + m, work.right as f32 - m),
        (tip.1 + n.1 * reach + ty * reach * 0.55).clamp(work.top as f32 + m, work.bottom as f32 - m),
    );
    let ctrl = (tip.0 + n.0 * reach * 0.75, tip.1 + n.1 * reach * 0.75);
    (tail, ctrl, tip, used)
}

/// Move a box inside the work area, keeping `m` pixels clear of its edges, rounded to whole pixels.
pub(crate) fn clamp_box(b: FBox, w: &Rect, m: f32) -> IRect {
    let (bw, bh) = (b.2 - b.0, b.3 - b.1);
    let x = b.0.min(w.right as f32 - m - bw).max(w.left as f32 + m);
    let y = b.1.min(w.bottom as f32 - m - bh).max(w.top as f32 + m);
    let (x, y) = (x.round(), y.round());
    IRect::new(x as i32, y as i32, (x + bw).round() as i32, (y + bh).round() as i32)
}

/// Place a `bw` x `bh` label box beside `target` on `want` (or the first side with room for `Auto`),
/// inside the work area and clear of the target.
pub fn place_box(bw: f32, bh: f32, target: FBox, want: Side, work: &Rect, s: f32) -> (IRect, Side) {
    let gap = 26.0 * s;
    let m = 8.0 * s;
    let (l, t, r, b) = target;
    let cx = (l + r) * 0.5;
    let cy = (t + b) * 0.5;
    let raw = |sd: Side| -> FBox {
        let (x, y) = match sd {
            Side::Top => (cx - bw * 0.5, t - gap - bh),
            Side::Right => (r + gap, cy - bh * 0.5),
            Side::Left => (l - gap - bw, cy - bh * 0.5),
            _ => (cx - bw * 0.5, b + gap),
        };
        (x, y, x + bw, y + bh)
    };
    let fits = |bx: FBox| {
        bx.0 >= work.left as f32 + m && bx.2 <= work.right as f32 - m && bx.1 >= work.top as f32 + m && bx.3 <= work.bottom as f32 - m
    };
    // Slide along the edge into the work area; the side only fits if the box is then fully inside.
    let slide = |sd: Side| -> FBox {
        let mut bx = raw(sd);
        let (dx, dy) = match sd {
            Side::Top | Side::Bottom | Side::Auto => {
                let x = bx.0.min(work.right as f32 - m - bw).max(work.left as f32 + m);
                (x - bx.0, 0.0)
            }
            Side::Left | Side::Right => {
                let y = bx.1.min(work.bottom as f32 - m - bh).max(work.top as f32 + m);
                (0.0, y - bx.1)
            }
        };
        bx = (bx.0 + dx, bx.1 + dy, bx.2 + dx, bx.3 + dy);
        bx
    };
    let order = [Side::Bottom, Side::Top, Side::Right, Side::Left];
    // An explicit side is honoured when it has room; otherwise it behaves like auto.
    let pick = match want {
        Side::Auto => None,
        sd => Some(sd).filter(|sd| fits(slide(*sd))),
    }
    .or_else(|| order.iter().copied().find(|sd| fits(slide(*sd))));
    let used = pick.unwrap_or_else(|| {
        // Nothing fits: take the side that keeps the most of the box on screen.
        let visible = |bx: FBox| {
            let w = (bx.2.min(work.right as f32) - bx.0.max(work.left as f32)).max(0.0);
            let h = (bx.3.min(work.bottom as f32) - bx.1.max(work.top as f32)).max(0.0);
            w * h
        };
        order
            .iter()
            .copied()
            .max_by(|a, b| visible(slide(*a)).total_cmp(&visible(slide(*b))))
            .unwrap_or(Side::Bottom)
    });
    // Staying on screen wins over clearing the target when nothing fits.
    (clamp_box(slide(used), work, m), used)
}

/// Leader line endpoints: from the box edge facing the target to just outside the target edge.
fn leader(bx: IRect, target: FBox, side: Side, s: f32) -> (Pt, Pt) {
    let (l, t, r, b) = target;
    let gap = 3.0 * s;
    let inset = 10.0 * s;
    let (bl, bt, br, bb) = (bx.l as f32, bx.t as f32, bx.r as f32, bx.b as f32);
    let clamp = |v: f32, lo: f32, hi: f32| if lo > hi { (lo + hi) * 0.5 } else { v.clamp(lo, hi) };
    match side {
        Side::Top | Side::Bottom => {
            let x = clamp(clamp((l + r) * 0.5, bl + inset, br - inset), l, r);
            let bxp = clamp(x, bl + inset, br - inset);
            if side == Side::Top {
                ((bxp, bb), (x, t - gap))
            } else {
                ((bxp, bt), (x, b + gap))
            }
        }
        _ => {
            let y = clamp(clamp((t + b) * 0.5, bt + inset, bb - inset), t, b);
            let byp = clamp(y, bt + inset, bb - inset);
            if side == Side::Left {
                ((br, byp), (l - gap, y))
            } else {
                ((bl, byp), (r + gap, y))
            }
        }
    }
}

/// Spotlight holes: each rect grown by a margin scaled for its monitor, overlapping holes merged.
pub fn spotlight_holes(rects: &[Rect], mons: &[MonitorInfo]) -> Vec<(IRect, f32)> {
    let mut holes: Vec<(IRect, f32)> = rects
        .iter()
        .filter(|r| r.width() > 0 && r.height() > 0)
        .map(|r| {
            let s = scale_at(mons, centre(r));
            let p = (8.0 * s).round() as i32;
            (IRect::new(r.left - p, r.top - p, r.right + p, r.bottom + p), 10.0 * s)
        })
        .collect();
    loop {
        let mut merged = false;
        'o: for i in 0..holes.len() {
            for j in i + 1..holes.len() {
                if !holes[i].0.intersect(&holes[j].0).is_empty() {
                    let u = holes[i].0.union(&holes[j].0);
                    let rad = holes[i].1.max(holes[j].1);
                    holes[i] = (u, rad);
                    holes.swap_remove(j);
                    merged = true;
                    break 'o;
                }
            }
        }
        if !merged {
            break;
        }
    }
    holes
}

/// Geometry part way from `a` to `b` (for `update` slides). Shapes that cannot blend jump to `b`.
pub fn lerp(a: &Shape, b: &Shape, t: f32) -> Shape {
    let lr = |x: &Rect, y: &Rect| Rect {
        left: mix(x.left, y.left, t),
        top: mix(x.top, y.top, t),
        right: mix(x.right, y.right, t),
        bottom: mix(x.bottom, y.bottom, t),
    };
    let lp = |x: (i32, i32), y: (i32, i32)| (mix(x.0, y.0, t), mix(x.1, y.1, t));
    let mut out = b.clone();
    match (a, &mut out) {
        (Shape::Highlight { rect: x, .. }, Shape::Highlight { rect, .. })
        | (Shape::Circle { rect: x, .. }, Shape::Circle { rect, .. })
        | (Shape::ArrowTo { rect: x, .. }, Shape::ArrowTo { rect, .. })
        | (Shape::Badge { rect: x, .. }, Shape::Badge { rect, .. }) => *rect = lr(x, rect),
        (Shape::Label { anchor: x, .. }, Shape::Label { anchor, .. }) => match (x, anchor) {
            (Anchor::Rect(x), Anchor::Rect(y)) => *y = lr(x, y),
            (Anchor::Point(x0, y0), Anchor::Point(x1, y1)) => (*x1, *y1) = lp((*x0, *y0), (*x1, *y1)),
            _ => {}
        },
        (Shape::Spotlight { rects: x }, Shape::Spotlight { rects }) if x.len() == rects.len() => {
            for (r, x) in rects.iter_mut().zip(x) {
                *r = lr(x, r);
            }
        }
        (Shape::Stroke { points: x }, Shape::Stroke { points }) if x.len() == points.len() => {
            for (p, x) in points.iter_mut().zip(x) {
                *p = lp(*x, *p);
            }
        }
        (Shape::Arrow { from: f0, to: t0 }, Shape::Arrow { from, to }) | (Shape::Line { from: f0, to: t0 }, Shape::Line { from, to }) => {
            *from = lp(*f0, *from);
            *to = lp(*t0, *to);
        }
        (
            Shape::BoxText {
                pos: TextPos::At(x0, y0), ..
            },
            Shape::BoxText {
                pos: TextPos::At(x1, y1), ..
            },
        ) => {
            (*x1, *y1) = lp((*x0, *y0), (*x1, *y1));
        }
        // Tags that keep their text slide; new ones appear in place.
        (Shape::Hints { tags: x }, Shape::Hints { tags }) => {
            let was: std::collections::HashMap<&str, &Rect> = x.iter().map(|t| (t.text.as_str(), &t.rect)).collect();
            for t in tags.iter_mut() {
                if let Some(r) = was.get(t.text.as_str()) {
                    t.rect = lr(r, &t.rect);
                }
            }
        }
        (Shape::Grid { area: x, .. }, Shape::Grid { area, .. }) => *area = lr(x, area),
        _ => {}
    }
    out
}

fn mix(a: i32, b: i32, t: f32) -> i32 {
    (a as f32 + (b - a) as f32 * t).round() as i32
}

/// Greedy word wrap to at most `max_lines` lines of `max_w`; words wider than a line are split, and text
/// that does not fit ends with an ellipsis.
pub fn wrap(text: &str, max_w: f32, max_lines: usize, measure: &mut dyn FnMut(&str) -> f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut overflow = false;
    'words: for word in text.split_whitespace() {
        let mut word = word.to_string();
        loop {
            let candidate = if cur.is_empty() { word.clone() } else { format!("{cur} {word}") };
            if measure(&candidate) <= max_w {
                cur = candidate;
                break;
            }
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
                if lines.len() == max_lines {
                    overflow = true;
                    break 'words;
                }
                continue;
            }
            // A single word wider than the line: split it.
            let chars: Vec<char> = word.chars().collect();
            let mut k = chars.len();
            while k > 1 && measure(&chars[..k].iter().collect::<String>()) > max_w {
                k -= 1;
            }
            lines.push(chars[..k].iter().collect());
            word = chars[k..].iter().collect();
            if lines.len() == max_lines {
                overflow = !word.is_empty();
                break 'words;
            }
            if word.is_empty() {
                break;
            }
        }
    }
    if !cur.is_empty() {
        if lines.len() < max_lines {
            lines.push(cur);
        } else {
            overflow = true;
        }
    }
    if overflow && let Some(last) = lines.last_mut() {
        loop {
            let candidate = format!("{}\u{2026}", last.trim_end());
            if measure(&candidate) <= max_w || last.is_empty() {
                *last = candidate;
                break;
            }
            last.pop();
        }
    }
    lines
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    /// Fixed-width fake text: 7 px per char, 16 px per line, solid coverage.
    pub struct FakeText;
    impl TextSource for FakeText {
        fn text(&mut self, s: &str, px: f32, _bold: bool, max_w: f32, max_lines: usize) -> Option<Arc<TextMask>> {
            let cw = px * 0.55;
            let lines = wrap(s, max_w, max_lines, &mut |t| t.chars().count() as f32 * cw);
            let w = lines.iter().map(|l| (l.chars().count() as f32 * cw).ceil() as usize).max()?;
            let h = (px * 1.3).ceil() as usize * lines.len();
            Some(Arc::new(TextMask {
                w,
                h,
                cov: vec![255; w * h],
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::FakeText;
    use super::*;
    use crate::draw::render;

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

    fn two() -> Vec<MonitorInfo> {
        vec![mon(0, 0, 2560, 1440, 144), mon(2560, 0, 1920, 1080, 96)]
    }

    fn look() -> Look {
        Look::still(Rgb::from_u32(0xF2542D), WHITE)
    }

    fn whole(sc: &Scene) -> draw::Canvas {
        let b = draw::bounds(&sc.ops).expect("scene draws something");
        render(&sc.ops, b)
    }

    #[test]
    fn highlight_rings_the_rect_and_leaves_its_inside_clear() {
        let mons = two();
        let r = Rect::from_xywh(400, 300, 200, 40);
        let sc = build(
            &Shape::Highlight {
                rect: r,
                style: HighlightStyle::Outline,
                fill: false,
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        let cv = whole(&sc);
        let b = draw::bounds(&sc.ops).unwrap();
        // The bounding box hugs the rect: outline 4 px out at 150% (6 px), stroke plus halo.
        assert!(b.l >= r.left - 14 && b.l <= r.left - 6, "{b:?}");
        assert!(b.b <= r.bottom + 14 && b.b >= r.bottom + 6, "{b:?}");
        // The stroke sits 6 px outside the rect on every side.
        let (cx, cy) = r.center();
        for (x, y) in [(cx, r.top - 6), (cx, r.bottom + 5), (r.left - 6, cy), (r.right + 5, cy)] {
            assert!(cv.alpha_at(x, y) > 0.95, "({x}, {y}) {}", cv.alpha_at(x, y));
        }
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                assert_eq!(cv.alpha_at(x, y), 0.0, "({x}, {y}) inside the target");
            }
        }
    }

    #[test]
    fn stroke_width_follows_the_monitor_dpi() {
        let mons = two();
        let width_at = |r: Rect| {
            let sc = build(
                &Shape::Highlight {
                    rect: r,
                    style: HighlightStyle::Outline,
                    fill: false,
                },
                &look(),
                &mons,
                &mut FakeText,
            );
            let cv = whole(&sc);
            // Count opaque accent-coloured pixels down a column through the top edge.
            let x = r.center().0;
            (r.top - 20..r.top)
                .filter(|&y| {
                    let p = cv.rgba_at(x, y);
                    p[3] > 0.5 && p[0] > p[2] + 0.3
                })
                .count()
        };
        let at150 = width_at(Rect::from_xywh(400, 300, 200, 40));
        let at100 = width_at(Rect::from_xywh(3000, 300, 200, 40));
        assert!(at150 >= 3 && at100 >= 2 && at150 > at100, "150%: {at150}, 100%: {at100}");
        let s150 = build(
            &Shape::Line {
                from: (10, 10),
                to: (90, 10),
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        let s100 = build(
            &Shape::Line {
                from: (2600, 10),
                to: (2690, 10),
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        assert_eq!(s150.facts.scale, 1.5);
        assert_eq!(s100.facts.scale, 1.0);
    }

    #[test]
    fn arrow_to_ends_at_the_rect_edge_from_free_space() {
        let mons = two();
        let r = Rect::from_xywh(1200, 600, 160, 40);
        for side in [Side::Auto, Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let sc = build(&Shape::ArrowTo { rect: r, from: None, side }, &look(), &mons, &mut FakeText);
            let tip = sc.facts.tip.unwrap();
            // The tip is outside the rect and within 10 px (5 logical) of the edge on its side.
            let dx = (r.left as f32 - tip.0).max(tip.0 - r.right as f32).max(0.0);
            let dy = (r.top as f32 - tip.1).max(tip.1 - r.bottom as f32).max(0.0);
            let d = dx.max(dy);
            assert!(d > 0.0 && d <= 10.0, "{side:?}: tip {tip:?} is {d} px from the edge");
            let cv = whole(&sc);
            // Ink at the tip, none inside the rect.
            let near = (-3..=3).any(|dx| (-3..=3).any(|dy| cv.alpha_at(tip.0 as i32 + dx, tip.1 as i32 + dy) > 0.5));
            assert!(near, "{side:?}: no ink at the tip");
            for y in (r.top + 1..r.bottom - 1).step_by(2) {
                for x in (r.left + 1..r.right - 1).step_by(2) {
                    assert_eq!(cv.alpha_at(x, y), 0.0, "{side:?} drew inside the target at ({x}, {y})");
                }
            }
        }
        // Near the left edge of the monitor the tail goes elsewhere.
        let edge = Rect::from_xywh(10, 600, 100, 30);
        let sc = build(
            &Shape::ArrowTo {
                rect: edge,
                from: None,
                side: Side::Auto,
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        assert_ne!(sc.facts.side, Some(Side::Left));
        let b = draw::bounds(&sc.ops).unwrap();
        assert!(b.l >= 0, "{b:?}");
    }

    #[test]
    fn arrow_tip_is_drawn_at_the_tip() {
        let mons = two();
        let sc = build(
            &Shape::Arrow {
                from: (500, 500),
                to: (800, 400),
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        let cv = whole(&sc);
        // Ink within 2 px of the tip, nothing 4 px beyond it.
        let near = (-2..=2).any(|dx| (-2..=2).any(|dy| cv.alpha_at(800 + dx - 1, 400 + dy) > 0.5));
        assert!(near);
        assert!(cv.alpha_at(806, 398) < 0.05);
    }

    #[test]
    fn label_sits_inside_the_work_area_clear_of_its_target() {
        let mons = two();
        let w = mons[0].work;
        let long = "Open the File menu, then choose Export and pick PNG from the list of formats near the bottom of it";
        let cases = [
            Rect::from_xywh(1200, 600, 160, 40),
            Rect::from_xywh(5, 5, 60, 30),
            Rect::from_xywh(2480, 1340, 70, 40),
            Rect::from_xywh(2400, 10, 150, 30),
            Rect::from_xywh(0, 0, 2560, 1300),
        ];
        for r in cases {
            for placement in [Side::Auto, Side::Top, Side::Bottom, Side::Left, Side::Right] {
                let sc = build(
                    &Shape::Label {
                        text: long.into(),
                        anchor: Anchor::Rect(r),
                        placement,
                    },
                    &look(),
                    &mons,
                    &mut FakeText,
                );
                let b = sc.facts.text_box.unwrap();
                assert!(
                    b.l >= w.left && b.t >= w.top && b.r <= w.right && b.b <= w.bottom,
                    "{r:?} {placement:?} {b:?}"
                );
                let hits = b.l < r.right && b.r > r.left && b.t < r.bottom && b.b > r.top;
                // A target that fills the monitor leaves no room; every other case must not overlap.
                if r.height() < 1000 && placement == Side::Auto {
                    assert!(!hits, "{r:?} {placement:?} {b:?}");
                }
            }
        }
        // Auto prefers below when there is room.
        let sc = build(
            &Shape::Label {
                text: "Save".into(),
                anchor: Anchor::Rect(cases[0]),
                placement: Side::Auto,
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        assert_eq!(sc.facts.side, Some(Side::Bottom));
        // At the bottom edge it goes above.
        let sc = build(
            &Shape::Label {
                text: "Save".into(),
                anchor: Anchor::Rect(cases[2]),
                placement: Side::Auto,
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        assert_eq!(sc.facts.side, Some(Side::Top));
    }

    #[test]
    fn spotlight_dims_outside_and_clears_the_holes() {
        let mons = two();
        let r = Rect::from_xywh(800, 500, 300, 60);
        let sc = build(&Shape::Spotlight { rects: vec![r] }, &look(), &mons, &mut FakeText);
        // Only the monitor holding the rect is dimmed.
        assert_eq!(sc.ops.len(), 1);
        let cv = render(&sc.ops, IRect::new(700, 400, 1200, 660));
        assert_eq!(cv.alpha_at(950, 530), 0.0);
        assert!((cv.alpha_at(720, 420) - SCRIM_ALPHA).abs() < 0.01);
        // Hole margin is 8 logical px (12 at 150%).
        assert_eq!(cv.alpha_at(800 - 11, 530), 0.0);
        assert!(cv.alpha_at(800 - 14, 530) > 0.45);
        // Its windows only need the rounded corner bands.
        let mut boxes = Vec::new();
        sc.ops[0].boxes(&mut boxes);
        assert_eq!(boxes.len(), 2);
        assert!(boxes.iter().all(|b| b.h() <= 17));
    }

    #[test]
    fn circle_draws_on_and_encloses() {
        let mons = two();
        let r = Rect::from_xywh(1000, 700, 120, 36);
        let shape = Shape::Circle { rect: r, enclose: true };
        let full = build(&shape, &look(), &mons, &mut FakeText);
        let half = build(&shape, &Look { draw: 0.5, ..look() }, &mons, &mut FakeText);
        let ink = |sc: &Scene| {
            let cv = render(&sc.ops, IRect::new(900, 600, 1220, 840));
            (0..cv.h as i32)
                .flat_map(|y| (0..cv.w as i32).map(move |x| (x, y)))
                .filter(|&(x, y)| cv.alpha_at(900 + x, 600 + y) > 0.5)
                .count()
        };
        let (a, b) = (ink(&full), ink(&half));
        assert!(b * 10 > a * 3 && b * 10 < a * 7, "full {a}, half {b}");
        let cv = whole(&full);
        for (x, y) in [(r.left, r.top), (r.right - 1, r.bottom - 1), r.center()] {
            assert_eq!(cv.alpha_at(x, y), 0.0, "corner ({x}, {y}) covered");
        }
    }

    #[test]
    fn badge_is_pinned_to_the_corner() {
        let mons = two();
        let r = Rect::from_xywh(600, 600, 200, 40);
        let sc = build(
            &Shape::Badge {
                n: 2,
                rect: r,
                corner: Corner::TopRight,
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        let b = sc.facts.text_box.unwrap();
        assert!(b.l < r.right && b.r > r.right && b.t < r.top && b.b > r.top, "{b:?}");
        assert_eq!(b.h(), 33);
    }

    #[test]
    fn a_marker_is_centred_on_its_point() {
        let mons = two();
        let sc = build(
            &Shape::Badge {
                n: 3,
                rect: Rect::from_xywh(700, 500, 0, 0),
                corner: Corner::Center,
            },
            &look(),
            &mons,
            &mut FakeText,
        );
        let b = sc.facts.text_box.unwrap();
        assert!(((b.l + b.r) / 2 - 700).abs() <= 1 && ((b.t + b.b) / 2 - 500).abs() <= 1, "{b:?}");
    }

    #[test]
    fn wrap_breaks_words_caps_lines_and_ellipsises() {
        let mut m = |s: &str| s.chars().count() as f32;
        assert_eq!(wrap("one two three", 7.0, 3, &mut m), vec!["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4.0, 3, &mut m), vec!["abcd", "efgh", "ij"]);
        let cut = wrap("aa bb cc dd ee ff gg", 5.0, 2, &mut m);
        assert_eq!(cut.len(), 2);
        assert!(cut[1].ends_with('\u{2026}') && cut[1].chars().count() <= 5);
    }

    #[test]
    fn lerp_moves_rects_half_way() {
        let a = Shape::Highlight {
            rect: Rect::from_xywh(0, 0, 10, 10),
            style: HighlightStyle::Outline,
            fill: false,
        };
        let b = Shape::Highlight {
            rect: Rect::from_xywh(100, 50, 10, 10),
            style: HighlightStyle::Outline,
            fill: false,
        };
        assert_eq!(
            lerp(&a, &b, 0.5),
            Shape::Highlight {
                rect: Rect::from_xywh(50, 25, 10, 10),
                style: HighlightStyle::Outline,
                fill: false
            }
        );
    }
}
