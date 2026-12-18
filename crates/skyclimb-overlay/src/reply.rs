//! The reply card: what the agent would have said, written on screen instead.
//!
//! With something to point at it is a callout beside that thing with a thin leader line to it, on that
//! thing's monitor, never over it and clear of the other marks. Without one it is a caption bubble above
//! the bar (or near the bottom of the monitor the user is working on). A status line is the same card,
//! smaller and one line. The card follows the Windows app theme like the pill, so the two look alike.
//! Pure geometry like `scene`: tested and rendered headlessly.

use crate::draw::{self, IRect, Op, Pt};
use crate::gscene::{hits, inside_work, place_clear};
use crate::raster::Rgb;
use crate::scene::{Facts, Look, TextSource, clamp_box, monitor_at};
use crate::sys::MonitorInfo;
use crate::{Rect, ReplyKind, Side};

/// Body text size, logical pixels (the pill's text is 14 to 15).
pub const REPLY_PX: f32 = 15.0;
/// Status line text size.
pub const STATUS_PX: f32 = 13.0;
/// Small heading over a question or a failure.
const TAG_PX: f32 = 11.5;
/// Widest line of a callout beside a thing, and of a caption bubble.
pub const CALLOUT_W: f32 = 380.0;
pub const BUBBLE_W: f32 = 520.0;
/// Most lines shown; longer text ends in an ellipsis.
pub const REPLY_LINES: usize = 8;
/// Longest text kept, in characters.
pub const MAX_REPLY_CHARS: usize = 600;
/// Gap between the bar and a bubble above it.
const BAR_GAP: f32 = 12.0;

/// How long a reply stays, in milliseconds: long enough to read (about 16 characters a second), at least
/// 2.5 s, at most 20 s. The pointer resting on it keeps it longer.
pub fn read_ms(text: &str) -> u32 {
    let n = text.chars().count() as u32;
    (1500 + n * 60).clamp(2500, 20_000)
}

/// The card's colours: the pill's surfaces in the app theme.
#[derive(Debug, Clone, Copy)]
pub struct Skin {
    pub surface: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
    pub edge: Rgb,
    pub edge_alpha: f32,
    pub shadow: f32,
}

impl Skin {
    pub fn dark() -> Skin {
        Skin {
            surface: Rgb::from_u32(0x1C1C1F),
            text: Rgb::from_u32(0xEDEDEF),
            muted: Rgb::from_u32(0xA1A1A9),
            edge: Rgb::from_u32(0xFFFFFF),
            edge_alpha: 0.12,
            shadow: 0.34,
        }
    }
    pub fn light() -> Skin {
        Skin {
            surface: Rgb::from_u32(0xFBFBFC),
            text: Rgb::from_u32(0x1B1B1F),
            muted: Rgb::from_u32(0x5F5F67),
            edge: Rgb::from_u32(0x000000),
            edge_alpha: 0.12,
            shadow: 0.16,
        }
    }
}

fn fbox(r: &Rect) -> (f32, f32, f32, f32) {
    (r.left as f32, r.top as f32, r.right as f32, r.bottom as f32)
}

fn irect(r: &Rect) -> IRect {
    IRect::new(r.left, r.top, r.right, r.bottom)
}

fn centre(r: &Rect) -> Pt {
    ((r.left + r.right) as f32 * 0.5, (r.top + r.bottom) as f32 * 0.5)
}

/// Text as shown: markdown marks and list bullets dropped, whitespace collapsed, at most
/// [`MAX_REPLY_CHARS`].
pub fn plain(s: &str) -> Option<String> {
    let mut out = String::new();
    for line in s.lines() {
        let l = line.trim();
        let l = l.trim_start_matches(['#', '>']).trim_start();
        let l = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")).unwrap_or(l);
        if l.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(l);
    }
    let out = out.replace("**", "").replace('`', "").replace("__", "");
    crate::anim::clean_label(&out, MAX_REPLY_CHARS)
}

/// Where the card goes. `about` is the thing it is about (the card goes below it first, so a row of
/// buttons beside it stays visible); `near` is the bar; `at` picks the monitor when
/// there is neither (where the user is working). Returns the box, the side it took beside `about`, and the
/// monitor. Never over `about` or `avoid` when there is room anywhere on that monitor.
#[allow(clippy::too_many_arguments)]
pub fn place(
    bw: f32,
    bh: f32,
    about: Option<&Rect>,
    near: Option<&Rect>,
    at: Pt,
    mons: &[MonitorInfo],
    s: f32,
    avoid: &[IRect],
) -> (IRect, Option<Side>) {
    place_in(bw, bh, about, near, at, mons, s, avoid, false)
}

/// `place`; with `stack`, a box that finds its row above the bar taken goes on the row above that
/// (status lines of tasks running at once).
#[allow(clippy::too_many_arguments)]
pub fn place_in(
    bw: f32,
    bh: f32,
    about: Option<&Rect>,
    near: Option<&Rect>,
    at: Pt,
    mons: &[MonitorInfo],
    s: f32,
    avoid: &[IRect],
    stack: bool,
) -> (IRect, Option<Side>) {
    let mut keep: Vec<IRect> = avoid.to_vec();
    if let Some(bar) = near {
        keep.push(irect(bar));
    }
    if let Some(r) = about {
        let m = monitor_at(mons, centre(r));
        let (bx, side) = place_clear(
            bw,
            bh,
            fbox(r),
            &[Side::Bottom, Side::Right, Side::Top, Side::Left],
            &m.work,
            s,
            &keep,
        );
        return (bx, Some(side));
    }
    let m = monitor_at(mons, near.map_or(at, centre));
    let w = &m.work;
    let edge = 8.0 * s;
    let (cx, mut rows) = match near {
        Some(bar) => {
            let (l, t, r, b) = fbox(bar);
            let above = t - BAR_GAP * s - bh;
            let below = b + BAR_GAP * s;
            // Status lines of tasks running side by side stack upwards from the bar.
            let row = bh + 4.0 * s;
            let mut rows = vec![above];
            if stack {
                rows.extend((1..4).map(|k| above - k as f32 * row));
            }
            rows.push(below);
            ((l + r) * 0.5, rows)
        }
        None => ((w.left + w.right) as f32 * 0.5, vec![w.bottom as f32 - 72.0 * s - bh]),
    };
    // A row that would leave the work area is tried last.
    rows.sort_by_key(|y| !(*y >= w.top as f32 + edge && *y + bh <= w.bottom as f32 - edge));
    let step = bw * 0.5 + 12.0 * s;
    let margin = (4.0 * s).round() as i32;
    // A stacked status line keeps to the bar's centre line before stepping sideways.
    let order: Vec<(f32, f32)> = if stack {
        [0.0f32, -1.0, 1.0, -2.0, 2.0]
            .iter()
            .flat_map(|&k| rows.iter().map(move |&y| (y, k)))
            .collect()
    } else {
        rows.iter()
            .flat_map(|&y| [0.0f32, -1.0, 1.0, -2.0, 2.0].into_iter().map(move |k| (y, k)))
            .collect()
    };
    for (y, k) in order {
        {
            let x = cx - bw * 0.5 + k * step;
            let bx = clamp_box((x, y, x + bw, y + bh), w, edge);
            if inside_work(&bx, w, edge - 1.0) && !hits(&bx, &keep, margin) {
                return (bx, None);
            }
        }
    }
    (clamp_box((cx - bw * 0.5, rows[0], cx + bw * 0.5, rows[0] + bh), w, edge), None)
}

/// A soft shadow under the card, then the card with a faint edge.
fn card(ops: &mut Vec<Op>, b: IRect, radius: f32, s: f32, skin: &Skin) {
    let (l, t, r, bt) = (b.l as f32, b.t as f32, b.r as f32, b.b as f32);
    for (grow, dy, a) in [(1.0, 1.0, 0.45), (4.0, 3.0, 0.18), (9.0, 6.0, 0.07)] {
        let g = grow * s;
        ops.push(Op::Fill {
            l: l - g,
            t: t - g + dy * s,
            r: r + g,
            b: bt + g + dy * s,
            radius: radius + g,
            color: Rgb(0.0, 0.0, 0.0),
            alpha: a * skin.shadow,
        });
    }
    ops.push(Op::Fill {
        l,
        t,
        r,
        b: bt,
        radius,
        color: skin.surface,
        alpha: 1.0,
    });
    let inset = 0.5 * s;
    ops.push(Op::Stroke {
        pts: draw::round_rect_path(l + inset, t + inset, r - inset, bt - inset, radius - inset),
        closed: true,
        width: s,
        color: skin.edge,
        alpha: skin.edge_alpha,
        dash: None,
        upto: None,
    });
}

/// Leader from the card's edge nearest the target to just outside the target, ending in a dot.
fn leader(ops: &mut Vec<Op>, bx: IRect, target: &Rect, s: f32, look: &Look) {
    let (l, t, r, b) = fbox(target);
    let (bl, bt, br, bb) = (bx.l as f32, bx.t as f32, bx.r as f32, bx.b as f32);
    let inset = 12.0 * s;
    let clampf = |v: f32, lo: f32, hi: f32| if lo > hi { (lo + hi) * 0.5 } else { v.clamp(lo, hi) };
    let (tx, ty) = ((l + r) * 0.5, (t + b) * 0.5);
    // The card edge facing the target.
    let a = if r <= bl {
        (bl, clampf(ty, bt + inset, bb - inset))
    } else if l >= br {
        (br, clampf(ty, bt + inset, bb - inset))
    } else if b <= bt {
        (clampf(tx, bl + inset, br - inset), bt)
    } else {
        (clampf(tx, bl + inset, br - inset), bb)
    };
    let gap = 4.0 * s;
    let (gl, gt, gr, gb) = (l - gap, t - gap, r + gap, b + gap);
    let mut p = (a.0.clamp(gl, gr), a.1.clamp(gt, gb));
    if p.0 > gl && p.0 < gr && p.1 > gt && p.1 < gb {
        let d = [
            (p.0 - gl, (gl, p.1)),
            (gr - p.0, (gr, p.1)),
            (p.1 - gt, (p.0, gt)),
            (gb - p.1, (p.0, gb)),
        ];
        p = d.iter().min_by(|x, y| x.0.total_cmp(&y.0)).map_or(p, |x| x.1);
    }
    let tok = &look.tok;
    let hw = tok.halo_w * s;
    let w = tok.thin * s;
    ops.push(Op::Stroke {
        pts: vec![a, p],
        closed: false,
        width: w + 2.0 * hw,
        color: tok.halo,
        alpha: tok.halo_alpha,
        dash: None,
        upto: None,
    });
    ops.push(Op::Stroke {
        pts: vec![a, p],
        closed: false,
        width: w,
        color: look.color,
        alpha: 1.0,
        dash: None,
        upto: None,
    });
    ops.push(Op::Disc {
        c: p,
        r: 3.5 * s + hw,
        color: tok.halo,
        alpha: tok.halo_alpha,
    });
    ops.push(Op::Disc {
        c: p,
        r: 3.5 * s,
        color: look.color,
        alpha: 1.0,
    });
}

/// Build the reply card.
#[allow(clippy::too_many_arguments)]
pub fn build(
    text_in: &str,
    kind: ReplyKind,
    about: Option<&Rect>,
    near: Option<&Rect>,
    at: (i32, i32),
    look: &Look,
    mons: &[MonitorInfo],
    text: &mut dyn TextSource,
    avoid: &[IRect],
    ops: &mut Vec<Op>,
    f: &mut Facts,
) {
    let at = (at.0 as f32, at.1 as f32);
    let m = monitor_at(mons, about.or(near).map_or(at, centre));
    let s = m.dpi as f32 / 96.0;
    f.scale = s;
    let skin = if look.tok.light { Skin::light() } else { Skin::dark() };
    let Some(clean) = plain(text_in) else { return };
    let status = kind == ReplyKind::Status;
    let (px, max_w, lines) = match (status, about.is_some()) {
        (true, _) => (STATUS_PX, BUBBLE_W, 1),
        (false, true) => (REPLY_PX, CALLOUT_W, REPLY_LINES),
        (false, false) => (REPLY_PX, BUBBLE_W, REPLY_LINES),
    };
    let Some(body) = text.text(&clean, px * s, false, max_w * s, lines) else {
        return;
    };
    let tag = match kind {
        ReplyKind::Question => Some("Question"),
        ReplyKind::Failed => Some("Did not work"),
        _ => None,
    };
    let head = tag.and_then(|g| text.text(g, TAG_PX * s, true, max_w * s, 1));
    let (padx, pady) = if status {
        ((10.0 * s).round(), (5.0 * s).round())
    } else {
        ((14.0 * s).round(), (10.0 * s).round())
    };
    // A status line starts with a small live dot in the accent.
    let dot = if status { (12.0 * s).round() } else { 0.0 };
    let gap = (3.0 * s).round();
    let head_h = head.as_ref().map_or(0.0, |h| h.h as f32 + gap);
    let inner_w = (body.w as f32 + dot).max(head.as_ref().map_or(0.0, |h| h.w as f32));
    let (bw, bh) = (inner_w + 2.0 * padx, body.h as f32 + head_h + 2.0 * pady);
    let (bx, side) = place_in(bw, bh, about, near, at, mons, s, avoid, status);
    if let Some(r) = about {
        leader(ops, bx, r, s, look);
    }
    let radius = if status { (bh * 0.5).min(14.0 * s) } else { 10.0 * s };
    card(ops, bx, radius, s, &skin);
    let x = bx.l + padx as i32;
    let mut y = bx.t + pady as i32;
    if let Some(h) = head {
        let hh = h.h as i32;
        ops.push(Op::Text {
            x,
            y,
            mask: h,
            color: look.color,
            alpha: 1.0,
        });
        y += hh + gap as i32;
    }
    if status {
        ops.push(Op::Disc {
            c: (x as f32 + 3.5 * s, y as f32 + body.h as f32 * 0.5),
            r: 3.5 * s,
            color: look.color,
            alpha: 1.0,
        });
    }
    ops.push(Op::Text {
        x: x + dot as i32,
        y,
        mask: body,
        color: if status { skin.muted } else { skin.text },
        alpha: 1.0,
    });
    f.text_box = Some(bx);
    f.side = side;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::tests_support::FakeText;
    use crate::{Rect, Shape};

    fn mon(x: i32, y: i32, w: i32, h: i32, dpi: u32, primary: bool) -> MonitorInfo {
        let r = Rect::from_xywh(x, y, w, h);
        MonitorInfo {
            rect: r,
            work: Rect {
                bottom: r.bottom - (48 * dpi / 96) as i32,
                ..r
            },
            dpi,
            primary,
        }
    }

    /// The owner's layout: a 150% monitor on the left, a 100% one at x = 2560.
    fn two() -> Vec<MonitorInfo> {
        vec![mon(0, 0, 2560, 1440, 144, true), mon(2560, 0, 1920, 1080, 96, false)]
    }

    fn reply(text: &str, about: Option<Rect>, near: Option<Rect>, at: (i32, i32), avoid: Vec<Rect>) -> Shape {
        Shape::Reply {
            text: text.into(),
            kind: ReplyKind::Answer,
            about,
            near,
            at,
            avoid,
        }
    }

    fn boxed(shape: &Shape) -> (IRect, Facts) {
        let look = Look::still(Rgb::from_u32(0xF2542D), Rgb(1.0, 1.0, 1.0));
        let sc = crate::scene::build_avoiding(shape, &look, &two(), &mut FakeText, &[]);
        (sc.facts.text_box.expect("a card"), sc.facts)
    }

    fn ir(r: &Rect) -> IRect {
        IRect::new(r.left, r.top, r.right, r.bottom)
    }

    fn inside(b: &IRect, r: &Rect) -> bool {
        b.l >= r.left && b.r <= r.right && b.t >= r.top && b.b <= r.bottom
    }

    const LONG: &str = "The Export button is in the File menu, under Save As. It writes a PDF of the open \
                        document to the folder you used last time; pick another folder in the dialog that \
                        opens if you want it somewhere else, then press Save and wait for the bar to fill.";

    #[test]
    fn a_callout_never_covers_its_target_and_stays_on_its_monitor() {
        let ms = two();
        for (target, label) in [
            (Rect::from_xywh(600, 400, 120, 32), "middle of the 150% monitor"),
            (Rect::from_xywh(2560 + 20, 20, 90, 28), "top left of the second monitor"),
            (
                Rect::from_xywh(2560 + 1920 - 110, 20, 100, 28),
                "top right corner of the second monitor",
            ),
            (
                Rect::from_xywh(2560 + 1920 - 110, 1080 - 48 - 40, 100, 30),
                "bottom right, above the taskbar",
            ),
            (
                Rect::from_xywh(2560 - 130, 700, 120, 30),
                "right edge of the first monitor, next to the second",
            ),
            (Rect::from_xywh(2560, 500, 60, 30), "left edge of the second monitor"),
        ] {
            for text in ["Here.", LONG] {
                let (b, f) = boxed(&reply(text, Some(target), None, (0, 0), vec![]));
                assert!(b.intersect(&ir(&target)).is_empty(), "{label}: {b:?} covers {target:?}");
                let m = monitor_at(&ms, centre(&target));
                assert!(inside(&b, &m.work), "{label}: {b:?} leaves {:?}", m.work);
                assert!(f.side.is_some());
            }
        }
    }

    #[test]
    fn a_callout_keeps_clear_of_the_other_marks_and_the_bar() {
        let target = Rect::from_xywh(2560 + 400, 300, 100, 30);
        let right = Rect::from_xywh(2560 + 520, 200, 500, 250);
        let bar = Rect::from_xywh(2560 + 300, 340, 400, 40);
        let (b, _) = boxed(&reply("Click here to export", Some(target), Some(bar), (0, 0), vec![right]));
        for r in [target, right, bar] {
            assert!(b.intersect(&ir(&r)).is_empty(), "{b:?} covers {r:?}");
        }
    }

    #[test]
    fn a_caption_sits_above_the_bar_on_the_bars_monitor() {
        let bar = Rect::from_xywh(2560 + 760, 960, 400, 44);
        let (b, _) = boxed(&reply(LONG, None, Some(bar), (100, 100), vec![]));
        assert!(b.b <= bar.top, "{b:?} not above {bar:?}");
        assert!(b.intersect(&ir(&bar)).is_empty());
        assert!(inside(&b, &two()[1].work), "{b:?}");
        // Centred over the bar when there is room.
        let (cx, bcx) = ((b.l + b.r) / 2, (bar.left + bar.right) / 2);
        assert!((cx - bcx).abs() <= 2, "{cx} vs {bcx}");
        // A bar at the top of the screen: the caption goes below it.
        let top_bar = Rect::from_xywh(900, 10, 400, 44);
        let (b, _) = boxed(&reply("Done.", None, Some(top_bar), (0, 0), vec![]));
        assert!(b.t >= top_bar.bottom, "{b:?}");
        // A bar at a monitor's corner: the caption is pulled onto the screen.
        let corner = Rect::from_xywh(2560 + 1920 - 220, 1080 - 48 - 50, 210, 44);
        let (b, _) = boxed(&reply(LONG, None, Some(corner), (0, 0), vec![]));
        assert!(inside(&b, &two()[1].work), "{b:?}");
        assert!(b.intersect(&ir(&corner)).is_empty());
    }

    #[test]
    fn a_caption_without_a_bar_goes_to_the_monitor_the_user_is_on() {
        let (b, f) = boxed(&reply("Saved.", None, None, (2560 + 300, 300), vec![]));
        assert!(inside(&b, &two()[1].work), "{b:?}");
        assert_eq!(f.scale, 1.0);
        let (b, f) = boxed(&reply("Saved.", None, None, (300, 300), vec![]));
        assert!(inside(&b, &two()[0].work), "{b:?}");
        assert_eq!(f.scale, 1.5);
    }

    #[test]
    fn a_caption_steps_aside_for_marks_under_it() {
        let bar = Rect::from_xywh(2560 + 760, 960, 400, 44);
        let (first, _) = boxed(&reply("Saved.", None, Some(bar), (0, 0), vec![]));
        let mark = Rect {
            left: first.l,
            top: first.t,
            right: first.r,
            bottom: first.b,
        };
        let (b, _) = boxed(&reply("Saved.", None, Some(bar), (0, 0), vec![mark]));
        assert!(b.intersect(&first).is_empty(), "{b:?} {first:?}");
    }

    #[test]
    fn status_lines_of_tasks_side_by_side_stack_above_the_bar() {
        let status = |text: &str, avoid: Vec<Rect>| Shape::Reply {
            text: text.into(),
            kind: ReplyKind::Status,
            about: None,
            near: Some(Rect::from_xywh(2560 + 760, 960, 400, 44)),
            at: (0, 0),
            avoid,
        };
        let bar = Rect::from_xywh(2560 + 760, 960, 400, 44);
        let rect = |b: &IRect| Rect {
            left: b.l,
            top: b.t,
            right: b.r,
            bottom: b.b,
        };
        let (one, _) = boxed(&status("Typing in Name\u{2026}", vec![]));
        let (two, _) = boxed(&status("Opening the app\u{2026}", vec![rect(&one)]));
        let (three, _) = boxed(&status("Finding it\u{2026}", vec![rect(&one), rect(&two)]));
        // Each one row higher, none over another or the bar, all on the bar's centre line.
        assert!(one.b <= bar.top && two.b <= one.t && three.b <= two.t, "{one:?} {two:?} {three:?}");
        let bcx = (bar.left + bar.right) / 2;
        for b in [one, two, three] {
            assert!(b.intersect(&ir(&bar)).is_empty());
            assert!(((b.l + b.r) / 2 - bcx).abs() <= 2, "{b:?}");
        }
        assert!(
            one.t - two.b < 12 && two.t - three.b < 12,
            "rows stay close: {one:?} {two:?} {three:?}"
        );
    }

    #[test]
    fn long_text_wraps_and_ends_in_an_ellipsis() {
        let long = LONG.repeat(4);
        let p = plain(&long).unwrap();
        assert!(p.chars().count() <= MAX_REPLY_CHARS);
        assert!(p.ends_with('\u{2026}'));
        let (b, f) = boxed(&reply(&long, None, Some(Rect::from_xywh(2560 + 760, 960, 400, 44)), (0, 0), vec![]));
        // At most the bubble width plus padding, and several lines tall.
        assert!((b.r - b.l) as f32 <= BUBBLE_W * f.scale + 40.0, "{b:?}");
        assert!(b.b - b.t > 60, "{b:?}");
    }

    #[test]
    fn markdown_is_dropped() {
        assert_eq!(
            plain("**Export** is in `File`.\n\n- then Save").unwrap(),
            "Export is in File. then Save"
        );
        assert_eq!(plain("  \n "), None);
    }

    #[test]
    fn reading_time_scales_with_length() {
        assert_eq!(read_ms("Done."), 2500);
        assert!(read_ms(LONG) > 10_000);
        assert_eq!(read_ms(&LONG.repeat(10)), 20_000);
    }
}
