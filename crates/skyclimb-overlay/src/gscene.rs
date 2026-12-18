//! Drawing ops for the guide shapes (target rings, callouts, wedges, the step list, demonstration
//! trails and keycaps, connectors and the window scrim), in the visual language of [`crate::tokens`].
//! Pure geometry like `scene`, so it is tested and previewed headlessly.

use crate::draw::{self, Dash, IRect, Op, Pt};
use crate::raster::Rgb;
use crate::scene::{Facts, Look, TextSource, clamp_box, monitor_at, place_box};
use crate::tokens::{self, Tokens};
use crate::{Rect, Shape, Side, TargetState};

/// Callout text: size and widest line, logical pixels.
const CALLOUT_PX: f32 = 13.0;
const CALLOUT_W: f32 = 240.0;
const TAG_PX: f32 = 11.0;
const LIST_PX: f32 = 12.5;
const LIST_W: f32 = 240.0;

fn fbox(r: &Rect) -> (f32, f32, f32, f32) {
    (r.left as f32, r.top as f32, r.right as f32, r.bottom as f32)
}

fn irect(r: &Rect) -> IRect {
    IRect::new(r.left, r.top, r.right, r.bottom)
}

fn centre(r: &Rect) -> Pt {
    ((r.left + r.right) as f32 * 0.5, (r.top + r.bottom) as f32 * 0.5)
}

/// A stroke over its dark halo. Dashed strokes get dashed halos so the gaps stay clear.
#[allow(clippy::too_many_arguments)]
fn tstroke(ops: &mut Vec<Op>, pts: Vec<Pt>, closed: bool, width: f32, s: f32, color: Rgb, alpha: f32, tok: &Tokens, dash: Option<Dash>) {
    let hw = tok.halo_w * s;
    ops.push(Op::Stroke {
        pts: pts.clone(),
        closed,
        width: width + 2.0 * hw,
        color: tok.halo,
        alpha: tok.halo_alpha * alpha,
        dash: dash.map(|d| Dash {
            on: d.on + 2.0 * hw,
            off: (d.off - 2.0 * hw).max(1.0),
            phase: d.phase + hw,
        }),
        upto: None,
    });
    ops.push(Op::Stroke {
        pts,
        closed,
        width,
        color,
        alpha,
        dash,
        upto: None,
    });
}

/// The text panel: flat fill with a faint edge.
fn tpanel(ops: &mut Vec<Op>, b: IRect, radius: f32, s: f32, tok: &Tokens) {
    let (l, t, r, bt) = (b.l as f32, b.t as f32, b.r as f32, b.b as f32);
    ops.push(Op::Fill {
        l,
        t,
        r,
        b: bt,
        radius,
        color: tok.panel,
        alpha: 1.0,
    });
    let inset = 0.5 * s;
    let w = if tok.high_contrast { 2.0 * s } else { s };
    ops.push(Op::Stroke {
        pts: draw::round_rect_path(l + inset, t + inset, r - inset, bt - inset, radius - inset),
        closed: true,
        width: w,
        color: tok.panel_edge,
        alpha: tok.panel_edge_alpha,
        dash: None,
        upto: None,
    });
}

/// A small round glyph badge centred at `c`.
#[derive(Clone, Copy, PartialEq)]
enum Glyph {
    Check,
    Cross,
    Slash,
    Question,
}

#[allow(clippy::too_many_arguments)]
fn glyph(ops: &mut Vec<Op>, c: Pt, s: f32, fill: Rgb, ink: Rgb, tok: &Tokens, g: Glyph, text: &mut dyn TextSource) {
    let r = 8.0 * s;
    ops.push(Op::Disc {
        c,
        r: r + 1.5 * s,
        color: tok.halo,
        alpha: tok.halo_alpha,
    });
    ops.push(Op::Disc {
        c,
        r,
        color: fill,
        alpha: 1.0,
    });
    let w = 1.8 * s;
    let line = |ops: &mut Vec<Op>, pts: Vec<Pt>| {
        ops.push(Op::Stroke {
            pts,
            closed: false,
            width: w,
            color: ink,
            alpha: 1.0,
            dash: None,
            upto: None,
        })
    };
    match g {
        Glyph::Check => line(
            ops,
            vec![
                (c.0 - 3.6 * s, c.1 + 0.2 * s),
                (c.0 - 1.0 * s, c.1 + 2.8 * s),
                (c.0 + 3.8 * s, c.1 - 2.9 * s),
            ],
        ),
        Glyph::Cross => {
            let d = 3.0 * s;
            line(ops, vec![(c.0 - d, c.1 - d), (c.0 + d, c.1 + d)]);
            line(ops, vec![(c.0 - d, c.1 + d), (c.0 + d, c.1 - d)]);
        }
        Glyph::Slash => {
            ops.push(Op::Stroke {
                pts: circle(c, 4.2 * s, 24),
                closed: true,
                width: 1.5 * s,
                color: ink,
                alpha: 1.0,
                dash: None,
                upto: None,
            });
            let d = 2.9 * s;
            line(ops, vec![(c.0 - d, c.1 + d), (c.0 + d, c.1 - d)]);
        }
        Glyph::Question => {
            if let Some(m) = text.text("?", 11.5 * s, true, 40.0 * s, 1) {
                ops.push(Op::Text {
                    x: (c.0 - m.w as f32 * 0.5).round() as i32,
                    y: (c.1 - m.h as f32 * 0.5).round() as i32,
                    mask: m,
                    color: ink,
                    alpha: 1.0,
                });
            }
        }
    }
}

fn circle(c: Pt, r: f32, n: usize) -> Vec<Pt> {
    (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            (c.0 + r * a.cos(), c.1 + r * a.sin())
        })
        .collect()
}

/// A number pill centred at `c`: filled with the accent, or (later steps) a dark pill with a dashed edge.
#[allow(clippy::too_many_arguments)]
fn number(ops: &mut Vec<Op>, c: Pt, n: u32, s: f32, filled: bool, color: Rgb, tok: &Tokens, text: &mut dyn TextSource) -> IRect {
    let d = 20.0 * s;
    let mask = text.text(&n.to_string(), 11.5 * s, true, 100.0 * s, 1);
    let w = mask.as_ref().map_or(d, |m| (m.w as f32 + 11.0 * s).max(d));
    let (l, t) = ((c.0 - w * 0.5).round(), (c.1 - d * 0.5).round());
    let ring = 1.5 * s;
    ops.push(Op::Fill {
        l: l - ring,
        t: t - ring,
        r: l + w + ring,
        b: t + d + ring,
        radius: d * 0.5 + ring,
        color: tok.halo,
        alpha: tok.halo_alpha,
    });
    if filled {
        ops.push(Op::Fill {
            l,
            t,
            r: l + w,
            b: t + d,
            radius: d * 0.5,
            color,
            alpha: 1.0,
        });
    } else {
        ops.push(Op::Fill {
            l,
            t,
            r: l + w,
            b: t + d,
            radius: d * 0.5,
            color: tok.panel,
            alpha: 1.0,
        });
        ops.push(Op::Stroke {
            pts: draw::round_rect_path(l + 0.75 * s, t + 0.75 * s, l + w - 0.75 * s, t + d - 0.75 * s, d * 0.5 - 0.75 * s),
            closed: true,
            width: 1.5 * s,
            color,
            alpha: 1.0,
            dash: Some(Dash {
                on: 3.0 * s,
                off: 2.5 * s,
                phase: 0.0,
            }),
            upto: None,
        });
    }
    if let Some(m) = mask {
        ops.push(Op::Text {
            x: (l + (w - m.w as f32) * 0.5).round() as i32,
            y: (t + (d - m.h as f32) * 0.5).round() as i32,
            mask: m,
            color: if filled { tok.on_accent } else { color },
            alpha: 1.0,
        });
    }
    IRect::around(l, t, l + w, t + d, 0.0)
}

/// Clamp a point so a glyph of radius `r` stays on its monitor.
fn keep_on(mons: &[crate::sys::MonitorInfo], p: Pt, r: f32) -> Pt {
    let m = monitor_at(mons, p).rect;
    (
        p.0.clamp(m.left as f32 + r, m.right as f32 - r),
        p.1.clamp(m.top as f32 + r, m.bottom as f32 - r),
    )
}

/// Ops for one guide shape. `avoid`: boxes of other text on screen that a callout must keep clear of.
pub fn build(
    shape: &Shape,
    look: &Look,
    mons: &[crate::sys::MonitorInfo],
    text: &mut dyn TextSource,
    avoid: &[IRect],
    ops: &mut Vec<Op>,
    f: &mut Facts,
) {
    let tok = look.tok;
    let age = look.age as f64;
    match shape {
        Shape::Target { rect, state, n } => {
            let c = centre(rect);
            let s = monitor_at(mons, c).dpi as f32 / 96.0;
            f.scale = s;
            let dx = if *state == TargetState::Wrong {
                tokens::shake(age, tok.motion) * s
            } else {
                0.0
            };
            let grow = if matches!(state, TargetState::Active | TargetState::Done) {
                tokens::scale_in(age, tok.motion)
            } else {
                0.0
            };
            let pad = (3.0 + grow) * s;
            let (l, t, r, b) = fbox(rect);
            let (l, t, r, b) = (l - pad + dx, t - pad, r + pad + dx, b + pad);
            let radius = (6.0 * s).min((b - t) * 0.5).min((r - l) * 0.5);
            let path = draw::round_rect_path(l, t, r, b, radius);
            let color = look.color;
            let dash = |w: f32| {
                Some(Dash {
                    on: 6.0 * s + w,
                    off: 4.5 * s,
                    phase: 0.0,
                })
            };
            match state {
                TargetState::Active | TargetState::Done => {
                    tstroke(ops, path, true, tok.stroke * s, s, color, 1.0, &tok, None);
                    if *state == TargetState::Active
                        && let Some((g, a)) = tokens::pulse(age, tok.motion)
                    {
                        let e = g * 9.0 * s;
                        ops.push(Op::Stroke {
                            pts: draw::round_rect_path(l - e, t - e, r + e, b + e, radius + e),
                            closed: true,
                            width: 2.0 * s,
                            color,
                            alpha: a,
                            dash: None,
                            upto: None,
                        });
                    }
                }
                TargetState::Planned => tstroke(ops, path, true, (tok.stroke - 0.5) * s, s, color, 1.0, &tok, None),
                TargetState::Next => {
                    let w = tok.thin * s;
                    tstroke(ops, path, true, w, s, color, 0.8, &tok, dash(w));
                }
                TargetState::Candidate => {
                    let w = tok.stroke * s;
                    tstroke(ops, path, true, w, s, color, 1.0, &tok, dash(w));
                }
                TargetState::Disabled => tstroke(ops, path, true, tok.stroke * s, s, tok.neutral, 1.0, &tok, None),
                TargetState::Wrong => {
                    let w = tok.thin * s;
                    tstroke(ops, path, true, w, s, tok.neutral, 1.0, &tok, None);
                }
            }
            let corner = keep_on(mons, (r, t), 10.0 * s);
            match state {
                TargetState::Done => glyph(ops, corner, s, color, tok.on_accent, &tok, Glyph::Check, text),
                TargetState::Wrong => glyph(ops, corner, s, tok.neutral, tok.on_accent, &tok, Glyph::Cross, text),
                TargetState::Disabled => glyph(ops, corner, s, tok.neutral, tok.on_accent, &tok, Glyph::Slash, text),
                TargetState::Candidate => glyph(ops, corner, s, color, tok.on_accent, &tok, Glyph::Question, text),
                _ => {}
            }
            if let Some(n) = n {
                let at = keep_on(mons, (l, t), 12.0 * s);
                let filled = !matches!(state, TargetState::Next | TargetState::Candidate);
                let col = if *state == TargetState::Disabled { tok.neutral } else { color };
                f.text_box = Some(number(ops, at, *n, s, filled, col, &tok, text));
            }
        }
        Shape::Callout {
            text: t,
            rect,
            avoid: extra,
            tag,
        } => {
            let target = fbox(rect);
            let m = monitor_at(mons, centre(rect));
            let s = m.dpi as f32 / 96.0;
            f.scale = s;
            let clean = crate::anim::clean_label(t, crate::MAX_TEXT_CHARS).unwrap_or_default();
            let Some(body) = text.text(&clean, CALLOUT_PX * s, false, CALLOUT_W * s, 3) else {
                return;
            };
            let head = tag.as_deref().and_then(|g| text.text(g, TAG_PX * s, true, CALLOUT_W * s, 1));
            let (px, py) = ((11.0 * s).round(), (7.0 * s).round());
            let gap = (3.0 * s).round();
            let head_h = head.as_ref().map_or(0.0, |h| h.h as f32 + gap);
            let inner_w = body.w.max(head.as_ref().map_or(0, |h| h.w)) as f32;
            let (bw, bh) = (inner_w + 2.0 * px, body.h as f32 + head_h + 2.0 * py);
            let mut keep: Vec<IRect> = extra.iter().map(irect).collect();
            keep.extend_from_slice(avoid);
            let (bx, used) = place_clear(
                bw,
                bh,
                target,
                &[Side::Right, Side::Bottom, Side::Left, Side::Top],
                &m.work,
                s,
                &keep,
            );
            let (a, b) = leader(bx, target, used, s);
            tstroke(ops, vec![a, b], false, tok.thin * s, s, look.color, 1.0, &tok, None);
            tpanel(ops, bx, 6.0 * s, s, &tok);
            let mut y = bx.t + py as i32;
            if let Some(h) = head {
                let hh = h.h as i32;
                ops.push(Op::Text {
                    x: bx.l + px as i32,
                    y,
                    mask: h,
                    color: if tok.high_contrast { tok.panel_text } else { look.color },
                    alpha: 1.0,
                });
                y += hh + gap as i32;
            }
            ops.push(Op::Text {
                x: bx.l + px as i32,
                y,
                mask: body,
                color: tok.panel_text,
                alpha: 1.0,
            });
            f.text_box = Some(bx);
            f.side = Some(used);
        }
        Shape::Wedge { x, y, dir } => {
            let tip = (*x as f32, *y as f32);
            let s = monitor_at(mons, tip).dpi as f32 / 96.0;
            f.scale = s;
            let (len, half) = (13.0 * s, 9.0 * s);
            let (ux, uy) = match dir {
                Side::Left => (-1.0, 0.0),
                Side::Right => (1.0, 0.0),
                Side::Top => (0.0, -1.0),
                _ => (0.0, 1.0),
            };
            let base = (tip.0 - ux * len, tip.1 - uy * len);
            let tri = vec![
                tip,
                (base.0 - uy * half, base.1 + ux * half),
                (base.0 + uy * half, base.1 - ux * half),
            ];
            let round = 1.2 * s;
            ops.push(Op::Poly {
                pts: tri.clone(),
                round: round + tok.halo_w * s * 1.5,
                color: tok.halo,
                alpha: tok.halo_alpha,
            });
            ops.push(Op::Poly {
                pts: tri,
                round,
                color: look.color,
                alpha: 1.0,
            });
            f.tip = Some(tip);
        }
        Shape::StepList { items, near, avoid: extra } => {
            let m = monitor_at(mons, centre(near));
            let s = m.dpi as f32 / 96.0;
            f.scale = s;
            let rows: Vec<_> = items
                .iter()
                .map(|(t, st)| {
                    let clean = crate::anim::clean_label(t, 60).unwrap_or_default();
                    (text.text(&clean, LIST_PX * s, *st == TargetState::Active, LIST_W * s, 1), *st)
                })
                .collect();
            let (px, py) = ((10.0 * s).round(), (8.0 * s).round());
            let gcol = 18.0 * s;
            let gap = 8.0 * s;
            let row_h = (20.0 * s).round();
            let text_w = rows.iter().filter_map(|(m, _)| m.as_ref().map(|m| m.w)).max().unwrap_or(0) as f32;
            let (bw, bh) = (2.0 * px + gcol + gap + text_w, 2.0 * py + row_h * rows.len() as f32);
            let mut keep: Vec<IRect> = extra.iter().map(irect).collect();
            keep.extend_from_slice(avoid);
            let bx = dock(bw, bh, near, &m.work, s, &keep);
            tpanel(ops, bx, 7.0 * s, s, &tok);
            for (i, (mask, st)) in rows.into_iter().enumerate() {
                let top = bx.t as f32 + py + row_h * i as f32;
                let gc = (bx.l as f32 + px + gcol * 0.5, top + row_h * 0.5);
                match st {
                    TargetState::Done => {
                        ops.push(Op::Disc {
                            c: gc,
                            r: 7.5 * s,
                            color: look.color,
                            alpha: 1.0,
                        });
                        ops.push(Op::Stroke {
                            pts: vec![
                                (gc.0 - 3.3 * s, gc.1 + 0.2 * s),
                                (gc.0 - 0.9 * s, gc.1 + 2.6 * s),
                                (gc.0 + 3.5 * s, gc.1 - 2.7 * s),
                            ],
                            closed: false,
                            width: 1.7 * s,
                            color: tok.on_accent,
                            alpha: 1.0,
                            dash: None,
                            upto: None,
                        });
                    }
                    TargetState::Active => {
                        ops.push(Op::Disc {
                            c: gc,
                            r: 7.5 * s,
                            color: look.color,
                            alpha: 1.0,
                        });
                        if let Some(nm) = text.text(&(i + 1).to_string(), 10.5 * s, true, 40.0 * s, 1) {
                            ops.push(Op::Text {
                                x: (gc.0 - nm.w as f32 * 0.5).round() as i32,
                                y: (gc.1 - nm.h as f32 * 0.5).round() as i32,
                                mask: nm,
                                color: tok.on_accent,
                                alpha: 1.0,
                            });
                        }
                    }
                    TargetState::Wrong | TargetState::Disabled => {
                        let d = 2.8 * s;
                        for (a, b) in [
                            ((gc.0 - d, gc.1 - d), (gc.0 + d, gc.1 + d)),
                            ((gc.0 - d, gc.1 + d), (gc.0 + d, gc.1 - d)),
                        ] {
                            ops.push(Op::Stroke {
                                pts: vec![a, b],
                                closed: false,
                                width: 1.6 * s,
                                color: tok.muted,
                                alpha: 1.0,
                                dash: None,
                                upto: None,
                            });
                        }
                    }
                    _ => {
                        ops.push(Op::Stroke {
                            pts: circle(gc, 6.8 * s, 28),
                            closed: true,
                            width: 1.3 * s,
                            color: tok.muted,
                            alpha: 1.0,
                            dash: None,
                            upto: None,
                        });
                        if let Some(nm) = text.text(&(i + 1).to_string(), 10.0 * s, false, 40.0 * s, 1) {
                            ops.push(Op::Text {
                                x: (gc.0 - nm.w as f32 * 0.5).round() as i32,
                                y: (gc.1 - nm.h as f32 * 0.5).round() as i32,
                                mask: nm,
                                color: tok.muted,
                                alpha: 1.0,
                            });
                        }
                    }
                }
                if let Some(m) = mask {
                    let color = match st {
                        TargetState::Active => tok.panel_text,
                        _ => tok.muted,
                    };
                    ops.push(Op::Text {
                        x: (bx.l as f32 + px + gcol + gap).round() as i32,
                        y: (top + (row_h - m.h as f32) * 0.5).round() as i32,
                        mask: m,
                        color,
                        alpha: 1.0,
                    });
                }
            }
            f.text_box = Some(bx);
        }
        Shape::Trail { from, to } => {
            let (p0, p1) = ((from.0 as f32, from.1 as f32), (to.0 as f32, to.1 as f32));
            let s = monitor_at(mons, p0).dpi as f32 / 96.0;
            f.scale = s;
            let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
            let len = (dx * dx + dy * dy).sqrt();
            if len < 2.0 {
                return;
            }
            let mid = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
            let ctrl = (mid.0 + dy * 0.18, mid.1 - dx * 0.18);
            let n = ((len / 6.0) as usize).clamp(12, 96);
            let path = draw::quad(p0, ctrl, p1, n);
            let total = draw::path_len(&path, false);
            let head = (12.0 * s).min(total * 0.4);
            let (end, _) = draw::point_at(&path, total);
            let (back, _) = draw::point_at(&path, total - head);
            let shaft: Vec<Pt> = cut(&path, total - head * 0.7);
            let w = tok.stroke * s;
            tstroke(
                ops,
                shaft,
                false,
                w,
                s,
                look.color,
                1.0,
                &tok,
                Some(Dash {
                    on: 8.0 * s,
                    off: 6.0 * s,
                    phase: 0.0,
                }),
            );
            tstroke(ops, circle(p0, 6.0 * s, 28), true, tok.thin * s, s, look.color, 1.0, &tok, None);
            let (hx, hy) = (end.0 - back.0, end.1 - back.1);
            let hl = (hx * hx + hy * hy).sqrt().max(0.01);
            let (ux, uy) = (hx / hl, hy / hl);
            let base = (end.0 - ux * head, end.1 - uy * head);
            let half = 5.5 * s;
            let tri = vec![
                end,
                (base.0 - uy * half, base.1 + ux * half),
                (base.0 + uy * half, base.1 - ux * half),
            ];
            ops.push(Op::Poly {
                pts: tri.clone(),
                round: 0.8 * s + tok.halo_w * s,
                color: tok.halo,
                alpha: tok.halo_alpha,
            });
            ops.push(Op::Poly {
                pts: tri,
                round: 0.8 * s,
                color: look.color,
                alpha: 1.0,
            });
            f.tip = Some(end);
        }
        Shape::Keys { keys, x, y } => {
            let at = (*x as f32, *y as f32);
            let m = monitor_at(mons, at);
            let s = m.dpi as f32 / 96.0;
            f.scale = s;
            let masks: Vec<_> = keys
                .iter()
                .filter_map(|k| text.text(&crate::anim::clean_label(k, 16).unwrap_or_default(), 12.0 * s, true, 160.0 * s, 1))
                .collect();
            let plus = text.text("+", 12.0 * s, true, 40.0 * s, 1);
            let (cpx, cpy) = (8.0 * s, 5.0 * s);
            let sep = 5.0 * s;
            let h = masks.iter().map(|m| m.h).max().unwrap_or(0) as f32 + 2.0 * cpy;
            let pw = plus.as_ref().map_or(0.0, |p| p.w as f32 + 2.0 * sep);
            let total: f32 = masks.iter().map(|m| m.w as f32 + 2.0 * cpx).sum::<f32>() + pw * masks.len().saturating_sub(1) as f32;
            let b = clamp_box((at.0, at.1, at.0 + total, at.1 + h), &m.work, 4.0 * s);
            let mut cx = b.l as f32;
            let n = masks.len();
            for (i, mk) in masks.into_iter().enumerate() {
                let w = mk.w as f32 + 2.0 * cpx;
                let chip = IRect::around(cx, b.t as f32, cx + w, b.t as f32 + h, 0.0);
                tpanel(ops, chip, 5.0 * s, s, &tok);
                ops.push(Op::Stroke {
                    pts: vec![
                        (cx + 4.0 * s, b.t as f32 + h - 1.5 * s),
                        (cx + w - 4.0 * s, b.t as f32 + h - 1.5 * s),
                    ],
                    closed: false,
                    width: 2.0 * s,
                    color: look.color,
                    alpha: 1.0,
                    dash: None,
                    upto: None,
                });
                ops.push(Op::Text {
                    x: (cx + cpx).round() as i32,
                    y: (b.t as f32 + cpy).round() as i32,
                    mask: mk,
                    color: tok.panel_text,
                    alpha: 1.0,
                });
                cx += w;
                if i + 1 < n
                    && let Some(p) = &plus
                {
                    ops.push(Op::Fill {
                        l: cx + sep - 2.0 * s,
                        t: b.t as f32 + (h - p.h as f32) * 0.5 - 1.0 * s,
                        r: cx + sep + p.w as f32 + 2.0 * s,
                        b: b.t as f32 + (h + p.h as f32) * 0.5 + 1.0 * s,
                        radius: 3.0 * s,
                        color: tok.panel,
                        alpha: 0.85,
                    });
                    ops.push(Op::Text {
                        x: (cx + sep).round() as i32,
                        y: (b.t as f32 + (h - p.h as f32) * 0.5).round() as i32,
                        mask: p.clone(),
                        color: tok.panel_text,
                        alpha: 1.0,
                    });
                    cx += pw;
                }
            }
            f.text_box = Some(b);
        }
        Shape::Connector { from, to, tag } => {
            let m = monitor_at(mons, centre(to));
            let s = m.dpi as f32 / 96.0;
            f.scale = s;
            let pad = 3.0 * s;
            let grow = |r: &Rect| {
                let (l, t, rr, b) = fbox(r);
                (l - pad, t - pad, rr + pad, b + pad)
            };
            let (fa, ta) = (grow(from), grow(to));
            let (cf, ct) = (centre(from), centre(to));
            let (dx, dy) = (ct.0 - cf.0, ct.1 - cf.1);
            // Bow the connector so it arcs over what lies between the two controls instead of along them.
            let k = if dx.abs() >= dy.abs() { -dx.signum() } else { dy.signum() } * 0.2;
            let mid = ((cf.0 + ct.0) * 0.5, (cf.1 + ct.1) * 0.5);
            let ctrl = (mid.0 - dy * k, mid.1 + dx * k);
            let p0 = edge_toward(fa, ctrl);
            let p1 = edge_toward(ta, ctrl);
            let len = ((p1.0 - p0.0).powi(2) + (p1.1 - p0.1).powi(2)).sqrt();
            let n = ((len / 6.0) as usize).clamp(8, 64);
            tstroke(
                ops,
                draw::quad(p0, ctrl, p1, n),
                false,
                tok.thin * s,
                s,
                look.color,
                1.0,
                &tok,
                None,
            );
            let radius = (5.0 * s).min((ta.3 - ta.1) * 0.5);
            tstroke(
                ops,
                draw::round_rect_path(ta.0, ta.1, ta.2, ta.3, radius),
                true,
                tok.thin * s,
                s,
                look.color,
                1.0,
                &tok,
                None,
            );
            ops.push(Op::Disc {
                c: p0,
                r: 2.5 * s,
                color: look.color,
                alpha: 1.0,
            });
            let clean = crate::anim::clean_label(tag, 40).unwrap_or_default();
            if !clean.is_empty()
                && let Some(mk) = text.text(&clean, TAG_PX * s, true, 180.0 * s, 1)
            {
                let (px, py) = (6.0 * s, 3.0 * s);
                let (bw, bh) = (mk.w as f32 + 2.0 * px, mk.h as f32 + 2.0 * py);
                let mut keep: Vec<IRect> = vec![IRect::around(fa.0, fa.1, fa.2, fa.3, 2.0)];
                keep.extend_from_slice(avoid);
                // Above or below the related control, on the side away from the main one.
                let order = if cf.1 > ct.1 {
                    [Side::Top, Side::Right, Side::Left, Side::Bottom]
                } else {
                    [Side::Bottom, Side::Right, Side::Left, Side::Top]
                };
                let (bx, _) = place_clear_gap(bw, bh, ta, &order, &m.work, s, &keep, 6.0 * s);
                tpanel(ops, bx, 4.0 * s, s, &tok);
                ops.push(Op::Text {
                    x: (bx.l as f32 + px).round() as i32,
                    y: (bx.t as f32 + py).round() as i32,
                    mask: mk,
                    color: tok.panel_text,
                    alpha: 1.0,
                });
                f.text_box = Some(bx);
            }
        }
        Shape::Scrim { area, holes } => {
            if tok.high_contrast {
                return;
            }
            let s = monitor_at(mons, centre(area)).dpi as f32 / 96.0;
            f.scale = s;
            let p = (6.0 * s).round() as i32;
            let hs: Vec<(IRect, f32)> = holes
                .iter()
                .filter(|r| r.width() > 0 && r.height() > 0)
                .map(|r| (IRect::new(r.left - p, r.top - p, r.right + p, r.bottom + p), 8.0 * s))
                .collect();
            f.holes = hs.iter().map(|h| h.0).collect();
            ops.push(Op::Scrim {
                area: irect(area),
                holes: hs,
                color: Rgb::from_u32(crate::scene::SCRIM_RGB),
                alpha: crate::scene::SCRIM_ALPHA,
            });
        }
        _ => {}
    }
}

/// A polyline cut at arc length `upto`.
fn cut(path: &[Pt], upto: f32) -> Vec<Pt> {
    let mut out = vec![path[0]];
    let mut run = 0.0;
    for w in path.windows(2) {
        let l = ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
        if run + l >= upto {
            let t = ((upto - run) / l.max(1e-3)).clamp(0.0, 1.0);
            out.push((w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t));
            return out;
        }
        run += l;
        out.push(w[1]);
    }
    out
}

/// Where the line from a box's centre toward `p` leaves the box.
fn edge_toward(b: (f32, f32, f32, f32), p: Pt) -> Pt {
    let c = ((b.0 + b.2) * 0.5, (b.1 + b.3) * 0.5);
    let (dx, dy) = (p.0 - c.0, p.1 - c.1);
    let (hx, hy) = ((b.2 - b.0) * 0.5, (b.3 - b.1) * 0.5);
    let tx = if dx.abs() > 1e-3 { hx / dx.abs() } else { f32::MAX };
    let ty = if dy.abs() > 1e-3 { hy / dy.abs() } else { f32::MAX };
    let k = tx.min(ty).min(1.0);
    (c.0 + dx * k, c.1 + dy * k)
}

pub(crate) fn hits(b: &IRect, avoid: &[IRect], m: i32) -> bool {
    avoid
        .iter()
        .any(|a| !IRect::new(a.l - m, a.t - m, a.r + m, a.b + m).intersect(b).is_empty())
}

pub(crate) fn inside_work(b: &IRect, work: &Rect, m: f32) -> bool {
    b.l as f32 >= work.left as f32 + m
        && b.r as f32 <= work.right as f32 - m
        && b.t as f32 >= work.top as f32 + m
        && b.b as f32 <= work.bottom as f32 - m
}

/// Place a `bw` x `bh` box beside `target`, trying `order` sides and a few shifts along each, so it
/// stays inside the work area and clear of the target and of `avoid`. Falls back to `place_box`.
pub fn place_clear(bw: f32, bh: f32, target: (f32, f32, f32, f32), order: &[Side], work: &Rect, s: f32, avoid: &[IRect]) -> (IRect, Side) {
    place_clear_gap(bw, bh, target, order, work, s, avoid, 14.0 * s)
}

#[allow(clippy::too_many_arguments)]
fn place_clear_gap(
    bw: f32,
    bh: f32,
    target: (f32, f32, f32, f32),
    order: &[Side],
    work: &Rect,
    s: f32,
    avoid: &[IRect],
    gap: f32,
) -> (IRect, Side) {
    let m = 8.0 * s;
    let (l, t, r, b) = target;
    let (cx, cy) = ((l + r) * 0.5, (t + b) * 0.5);
    let own = IRect::around(l, t, r, b, 2.0 * s);
    let mut all: Vec<IRect> = avoid.to_vec();
    all.push(own);
    let margin = (4.0 * s).round() as i32;
    for &sd in order {
        let base = match sd {
            Side::Top => (cx - bw * 0.5, t - gap - bh),
            Side::Right => (r + gap, cy - bh * 0.5),
            Side::Left => (l - gap - bw, cy - bh * 0.5),
            _ => (cx - bw * 0.5, b + gap),
        };
        let along_x = matches!(sd, Side::Top | Side::Bottom | Side::Auto);
        let step = if along_x { bw * 0.5 + 8.0 * s } else { bh * 0.6 + 6.0 * s };
        for k in [0.0f32, 1.0, -1.0, 2.0, -2.0, 3.0, -3.0] {
            let (mut x, mut y) = base;
            if along_x {
                x += k * step;
                x = x.min(work.right as f32 - m - bw).max(work.left as f32 + m);
            } else {
                y += k * step;
                y = y.min(work.bottom as f32 - m - bh).max(work.top as f32 + m);
            }
            let bx = IRect::new(x.round() as i32, y.round() as i32, (x + bw).round() as i32, (y + bh).round() as i32);
            if inside_work(&bx, work, m - 1.0) && !hits(&bx, &all, margin) {
                return (bx, sd);
            }
        }
    }
    let want = order.first().copied().unwrap_or(Side::Auto);
    place_box(bw, bh, target, want, work, s)
}

/// Dock a panel beside a window: outside its right edge, else its left, else inside a bottom corner,
/// clear of `avoid` and on the window's monitor.
fn dock(bw: f32, bh: f32, near: &Rect, work: &Rect, s: f32, avoid: &[IRect]) -> IRect {
    let g = 10.0 * s;
    let (l, t, r, b) = fbox(near);
    let top = t.max(work.top as f32 + g);
    let tries = [
        (r + g, top),
        (l - g - bw, top),
        (r - g - bw, b - g - bh),
        (l + g, b - g - bh),
        (r - g - bw, t + g),
    ];
    let margin = (4.0 * s).round() as i32;
    for (x, y) in tries {
        let bx = IRect::new(x.round() as i32, y.round() as i32, (x + bw).round() as i32, (y + bh).round() as i32);
        if inside_work(&bx, work, 2.0) && !hits(&bx, avoid, margin) {
            return bx;
        }
    }
    clamp_box((r + g, top, r + g + bw, top + bh), work, 4.0 * s)
}

/// Leader endpoints: from the point of the box nearest the target to the nearest point just outside the
/// target, so the line is short and straight on any side.
fn leader(bx: IRect, target: (f32, f32, f32, f32), _side: Side, s: f32) -> (Pt, Pt) {
    let (l, t, r, b) = target;
    let gap = 4.0 * s;
    let (bl, bt, br, bb) = (bx.l as f32, bx.t as f32, bx.r as f32, bx.b as f32);
    let inset = 8.0 * s;
    let tc = ((l + r) * 0.5, (t + b) * 0.5);
    let clamp = |v: f32, lo: f32, hi: f32| if lo > hi { (lo + hi) * 0.5 } else { v.clamp(lo, hi) };
    // Nearest point on the box edge facing the target.
    let ax = clamp(tc.0, bl + inset, br - inset);
    let ay = clamp(tc.1, bt + inset.min((bb - bt) * 0.5), bb - inset.min((bb - bt) * 0.5));
    let a = if tc.0 >= bl && tc.0 <= br || (ax > bl + inset && ax < br - inset) {
        (ax, if tc.1 < bt { bt } else { bb })
    } else if r < bl {
        (bl, ay)
    } else if l > br {
        (br, ay)
    } else {
        (ax, if tc.1 < bt { bt } else { bb })
    };
    let (gl, gt, gr, gb) = (l - gap, t - gap, r + gap, b + gap);
    let p = (a.0.clamp(gl, gr), a.1.clamp(gt, gb));
    // Keep the end on the grown outline, not inside it.
    let p = if p.0 > gl && p.0 < gr && p.1 > gt && p.1 < gb {
        let d = [
            (p.0 - gl, (gl, p.1)),
            (gr - p.0, (gr, p.1)),
            (p.1 - gt, (p.0, gt)),
            (gb - p.1, (p.0, gb)),
        ];
        d.iter().min_by(|x, y| x.0.total_cmp(&y.0)).map_or(p, |x| x.1)
    } else {
        p
    };
    (a, p)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{self, tests_support::FakeText};
    use crate::sys::MonitorInfo;

    fn mons() -> Vec<MonitorInfo> {
        let r = Rect::from_xywh(0, 0, 1920, 1080);
        vec![MonitorInfo {
            rect: r,
            work: Rect { bottom: 1032, ..r },
            dpi: 96,
            primary: true,
        }]
    }

    fn built(shape: &Shape, avoid: &[IRect]) -> scene::Scene {
        let look = Look::still(Rgb::from_u32(0xF2542D), Rgb(1.0, 1.0, 1.0));
        scene::build_avoiding(shape, &look, &mons(), &mut FakeText, avoid)
    }

    #[test]
    fn callout_prefers_the_right_and_avoids_other_targets() {
        let r = Rect::from_xywh(400, 300, 80, 26);
        let sc = built(
            &Shape::Callout {
                text: "Open the File menu".into(),
                rect: r,
                avoid: vec![],
                tag: Some("Step 1 of 4".into()),
            },
            &[],
        );
        assert_eq!(sc.facts.side, Some(Side::Right));
        // Something in the way on the right: it goes below instead and never covers it.
        let blocker = Rect::from_xywh(490, 240, 400, 140);
        let sc = built(
            &Shape::Callout {
                text: "Open the File menu".into(),
                rect: r,
                avoid: vec![blocker],
                tag: None,
            },
            &[],
        );
        let b = sc.facts.text_box.unwrap();
        assert!(
            IRect::new(blocker.left, blocker.top, blocker.right, blocker.bottom)
                .intersect(&b)
                .is_empty(),
            "{b:?}"
        );
        assert!(IRect::new(r.left, r.top, r.right, r.bottom).intersect(&b).is_empty());
    }

    #[test]
    fn callouts_keep_clear_of_each_other() {
        let r = Rect::from_xywh(400, 300, 80, 26);
        let first = built(
            &Shape::Callout {
                text: "First".into(),
                rect: r,
                avoid: vec![],
                tag: None,
            },
            &[],
        )
        .facts
        .text_box
        .unwrap();
        let second = built(
            &Shape::Callout {
                text: "Second callout".into(),
                rect: Rect::from_xywh(400, 330, 80, 26),
                avoid: vec![],
                tag: None,
            },
            &[first],
        )
        .facts
        .text_box
        .unwrap();
        assert!(first.intersect(&second).is_empty(), "{first:?} {second:?}");
    }

    #[test]
    fn active_ring_hugs_and_leaves_the_control_clear() {
        let r = Rect::from_xywh(300, 300, 90, 28);
        let sc = built(
            &Shape::Target {
                rect: r,
                state: TargetState::Active,
                n: None,
            },
            &[],
        );
        let cv = draw::render(&sc.ops, IRect::new(280, 280, 410, 350));
        for y in r.top + 1..r.bottom - 1 {
            for x in r.left + 1..r.right - 1 {
                assert_eq!(cv.rgba_at(x, y)[3], 0.0, "ink inside the control at ({x},{y})");
            }
        }
        assert!(cv.rgba_at(r.center().0, r.top - 3)[3] > 0.9);
        assert!(cv.rgba_at(r.center().0, r.top - 12)[3] < 0.05);
    }

    #[test]
    fn step_list_docks_outside_the_window_when_there_is_room() {
        let win = Rect::from_xywh(100, 100, 600, 400);
        let sc = built(
            &Shape::StepList {
                items: vec![
                    ("Open File".into(), TargetState::Done),
                    ("Choose Export".into(), TargetState::Active),
                ],
                near: win,
                avoid: vec![],
            },
            &[],
        );
        let b = sc.facts.text_box.unwrap();
        assert!(b.l >= win.right, "{b:?}");
        // No room on either side: inside a bottom corner, clear of the targets.
        let wide = Rect::from_xywh(0, 0, 1920, 1000);
        let target = Rect::from_xywh(1700, 900, 100, 30);
        let sc = built(
            &Shape::StepList {
                items: vec![("One".into(), TargetState::Active)],
                near: wide,
                avoid: vec![target],
            },
            &[],
        );
        let b = sc.facts.text_box.unwrap();
        assert!(IRect::new(1700, 900, 1800, 930).intersect(&b).is_empty(), "{b:?}");
    }

    #[test]
    fn wedge_tip_is_where_asked() {
        let sc = built(
            &Shape::Wedge {
                x: 500,
                y: 600,
                dir: Side::Bottom,
            },
            &[],
        );
        let cv = draw::render(&sc.ops, IRect::new(480, 570, 520, 620));
        assert!(cv.rgba_at(500, 598)[3] > 0.5);
        assert!(cv.rgba_at(500, 606)[3] < 0.05);
    }

    #[test]
    fn scrim_is_window_only_and_off_in_high_contrast() {
        let area = Rect::from_xywh(100, 100, 400, 300);
        let sc = built(
            &Shape::Scrim {
                area,
                holes: vec![Rect::from_xywh(200, 200, 50, 20)],
            },
            &[],
        );
        let cv = draw::render(&sc.ops, IRect::new(0, 0, 600, 500));
        assert!(cv.rgba_at(50, 50)[3] == 0.0);
        assert!(cv.rgba_at(120, 120)[3] > 0.3);
        assert!(cv.rgba_at(225, 210)[3] == 0.0);
        let mut look = Look::still(Rgb::from_u32(0xF2542D), Rgb(1.0, 1.0, 1.0));
        look.tok = Tokens::standard(0xF2542D).high_contrast(0x00FFFF, 0, 0, 0xFFFFFF);
        let sc = scene::build_avoiding(&Shape::Scrim { area, holes: vec![] }, &look, &mons(), &mut FakeText, &[]);
        assert!(sc.ops.is_empty());
    }
}
