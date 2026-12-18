//! Drawing for the hint layer: numbered tags ("show numbers") and the 3 x 3 pointing grid ("show grid").
//! Pure geometry like `scene`, so it is tested and previewed headlessly.
//!
//! A tag is a small rounded chip: near-black with white semibold digits and a thin white rim. The dark
//! chip reads on light windows, the rim separates it from dark ones, and white on near-black is the
//! highest contrast text there is. The tag the user just named turns the accent colour. High contrast
//! mode uses the system window and highlight colours.
//!
//! Every tag of one set is one annotation: one scene, drawn into a few windows that hug the tags (see
//! [`windows`]), so a few hundred tags cost one pass and memory in proportion to the area they cover.
//! Label text is built from per-glyph masks (digits and capitals are rendered once per size) and kept,
//! so showing 500 tags does not render 500 strings through GDI.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use crate::draw::{self, IRect, Op, Pt};
use crate::raster::{Rgb, TextMask};
use crate::scene::{Facts, Look, TextSource, monitor_at};
use crate::sys::MonitorInfo;
use crate::{Rect, Shape};

/// Fade in of tags and the grid (the other annotations take 160 ms).
pub const APPEAR_MS: f64 = 90.0;
/// Tag text size at 100%, pixels.
const TAG_PX: f32 = 12.5;
/// Grid cell numbers at 100%, pixels.
const GRID_PX: f32 = 16.0;
/// Most windows one tag set uses.
pub const MAX_REGIONS: usize = 8;
/// Two windows merge when the empty area that adds is below this. Measured on Windows 11: presenting
/// a layered window costs about 1.3 ms on its own and about 2.4 ns per pixel, so one window less pays
/// for roughly half a million more pixels; this stays below that to keep memory down.
const MERGE_PX: i64 = 300_000;
/// Pieces the tiling may start from (the merge is cubic in this).
const START_PIECES: usize = 32;
/// Largest side of one window, in pixels.
const MAX_SIDE: i32 = 8192;

/// True for the shapes drawn here.
pub fn owns(s: &Shape) -> bool {
    matches!(s, Shape::Hints { .. } | Shape::Grid { .. })
}

#[derive(Clone, Copy)]
struct Chip {
    fill: Rgb,
    ink: Rgb,
    rim: Rgb,
    rim_alpha: f32,
    /// Rim width, logical pixels.
    rim_w: f32,
}

const NEAR_BLACK: u32 = 0x141519;

/// (normal, lit) chip colours.
fn chips(look: &Look) -> (Chip, Chip) {
    let tok = &look.tok;
    if tok.high_contrast {
        let base = Chip {
            fill: tok.panel,
            ink: tok.panel_text,
            rim: tok.accent,
            rim_alpha: 1.0,
            rim_w: 1.5,
        };
        return (
            base,
            Chip {
                fill: tok.accent,
                ink: tok.on_accent,
                ..base
            },
        );
    }
    let base = Chip {
        fill: Rgb::from_u32(NEAR_BLACK),
        ink: Rgb(1.0, 1.0, 1.0),
        rim: Rgb(1.0, 1.0, 1.0),
        rim_alpha: 0.92,
        rim_w: 1.0,
    };
    (
        base,
        Chip {
            fill: look.color,
            ink: look.ink,
            ..base
        },
    )
}

thread_local! {
    /// Composed label masks by (text, size in quarter pixels, font family generation).
    static LABELS: RefCell<HashMap<(String, i32, u64), Arc<TextMask>>> = RefCell::new(HashMap::new());
}

/// The label's coverage mask, cropped to its ink (every partly covered pixel kept, so antialiased
/// edges are never cut). Kept per label, so a refresh with the same labels renders no text.
fn label_mask(text: &mut dyn TextSource, s: &str, px: f32) -> Option<Arc<TextMask>> {
    let key = (s.to_string(), (px * 4.0).round() as i32, crate::dwtext::generation());
    if let Some(m) = LABELS.with(|c| c.borrow().get(&key).cloned()) {
        return Some(m);
    }
    let whole = text.text(s, px, true, 1000.0, 1)?;
    let (w, h, cov) = (whole.w, whole.h, &whole.cov);
    let ink = |c: u8| c > 0;
    let rows: Vec<usize> = (0..h).filter(|&y| cov[y * w..(y + 1) * w].iter().any(|&c| ink(c))).collect();
    let cols: Vec<usize> = (0..w).filter(|&x| (0..h).any(|y| ink(cov[y * w + x]))).collect();
    let (Some(&t), Some(&b), Some(&l), Some(&r)) = (rows.first(), rows.last(), cols.first(), cols.last()) else {
        return None;
    };
    let (cw, ch) = (r - l + 1, b - t + 1);
    let mut out = vec![0u8; cw * ch];
    for y in 0..ch {
        out[y * cw..(y + 1) * cw].copy_from_slice(&cov[(t + y) * w + l..(t + y) * w + l + cw]);
    }
    let m = Arc::new(TextMask { w: cw, h: ch, cov: out });
    LABELS.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= 4096 {
            c.clear();
        }
        c.insert(key, m.clone());
    });
    Some(m)
}

/// One chip with its text centred on the ink. Returns the chip's box.
#[allow(clippy::too_many_arguments)]
fn chip(
    ops: &mut Vec<Op>,
    b: (f32, f32, f32, f32),
    radius: f32,
    s: f32,
    c: &Chip,
    mask: Option<Arc<TextMask>>,
    pad: f32,
) -> (f32, f32, f32, f32) {
    let (mut l, t, mut r, bt) = b;
    if let Some(m) = &mask {
        let need = m.w as f32 + 2.0 * pad;
        if need > r - l {
            let d = ((need - (r - l)) * 0.5).ceil();
            l -= d;
            r += d;
        }
    }
    let rw = c.rim_w * s;
    let radius = radius.min((bt - t) * 0.5);
    ops.push(Op::Fill {
        l: l - rw,
        t: t - rw,
        r: r + rw,
        b: bt + rw,
        radius: radius + rw,
        color: c.rim,
        alpha: c.rim_alpha,
    });
    ops.push(Op::Fill {
        l,
        t,
        r,
        b: bt,
        radius,
        color: c.fill,
        alpha: 1.0,
    });
    if let Some(m) = mask {
        let x = (l + (r - l - m.w as f32) * 0.5).round() as i32;
        let y = (t + (bt - t - m.h as f32) * 0.5).round() as i32;
        ops.push(Op::Text {
            x,
            y,
            mask: m,
            color: c.ink,
            alpha: 1.0,
        });
    }
    (l, t, r, bt)
}

fn scale(mons: &[MonitorInfo], p: Pt) -> f32 {
    monitor_at(mons, p).dpi as f32 / 96.0
}

/// Ops for a hint shape.
pub fn build(shape: &Shape, look: &Look, mons: &[MonitorInfo], text: &mut dyn TextSource, ops: &mut Vec<Op>, f: &mut Facts) {
    let (normal, lit) = chips(look);
    match shape {
        Shape::Hints { tags } => {
            ops.reserve(tags.len() * 3);
            // Monitors are few; remember the last one hit, tags come in reading order.
            let mut last: Option<(Rect, f32)> = None;
            for t in tags {
                let r = t.rect;
                let c = ((r.left + r.right) as f32 * 0.5, (r.top + r.bottom) as f32 * 0.5);
                let s = match last {
                    Some((m, s)) if c.0 >= m.left as f32 && c.0 < m.right as f32 && c.1 >= m.top as f32 && c.1 < m.bottom as f32 => s,
                    _ => {
                        let m = monitor_at(mons, c);
                        let s = m.dpi as f32 / 96.0;
                        last = Some((m.rect, s));
                        s
                    }
                };
                f.scale = s;
                let mask = label_mask(text, &t.text, TAG_PX * s);
                let style = if t.lit { &lit } else { &normal };
                chip(
                    ops,
                    (r.left as f32, r.top as f32, r.right as f32, r.bottom as f32),
                    4.0 * s,
                    s,
                    style,
                    mask,
                    3.0 * s,
                );
            }
        }
        Shape::Grid { area, .. } => {
            let a = *area;
            let s = scale(mons, ((a.left + a.right) as f32 * 0.5, (a.top + a.bottom) as f32 * 0.5));
            f.scale = s;
            let tok = &look.tok;
            let (l, t, r, b) = (a.left as f32, a.top as f32, a.right as f32, a.bottom as f32);
            let x = |k: i64| a.left as f32 + (a.width() as i64 * k / 3) as f32;
            let y = |k: i64| a.top as f32 + (a.height() as i64 * k / 3) as f32;
            let line_w = if tok.high_contrast { 2.0 * s } else { 1.5 * s };
            let halo = if tok.high_contrast { tok.halo } else { Rgb(0.0, 0.0, 0.0) };
            let ink = if tok.high_contrast { tok.accent } else { Rgb(1.0, 1.0, 1.0) };
            let seg = |ops: &mut Vec<Op>, p: Vec<Pt>, closed: bool, w: f32| {
                ops.push(Op::Stroke {
                    pts: p.clone(),
                    closed,
                    width: w + 2.0 * s,
                    color: halo,
                    alpha: 0.55,
                    dash: None,
                    upto: None,
                });
                ops.push(Op::Stroke {
                    pts: p,
                    closed,
                    width: w,
                    color: ink,
                    alpha: 0.95,
                    dash: None,
                    upto: None,
                });
            };
            // The outer edge sits just inside the area so it stays on screen.
            let i = line_w * 0.5 + s;
            seg(
                ops,
                vec![(l + i, t + i), (r - i, t + i), (r - i, b - i), (l + i, b - i)],
                true,
                line_w,
            );
            for k in 1..3 {
                seg(ops, vec![(x(k), t + i), (x(k), b - i)], false, line_w);
                seg(ops, vec![(l + i, y(k)), (r - i, y(k))], false, line_w);
            }
            let cell_h = a.height() as f32 / 3.0;
            let cell_w = a.width() as f32 / 3.0;
            // Numbers shrink with small cells but never below 10 px.
            let px = (GRID_PX * s).min(cell_h * 0.45).min(cell_w * 0.45).max(10.0);
            let k = px / (GRID_PX * s);
            for n in 0..9i64 {
                let (col, row) = (n % 3, n / 3);
                let cx = (x(col) + x(col + 1)) * 0.5;
                let cy = (y(row) + y(row + 1)) * 0.5;
                let mask = label_mask(text, &(n + 1).to_string(), px);
                let (hw, hh) = (12.0 * s * k, 12.0 * s * k);
                chip(ops, (cx - hw, cy - hh, cx + hw, cy + hh), hh, s, &normal, mask, 4.0 * s * k);
            }
        }
        _ => {}
    }
}

/// The windows a hint shape needs: tight groups of tags (at most [`MAX_REGIONS`], never overlapping),
/// or the usual layout for the grid.
pub fn windows(shape: &Shape, ops: &[Op], screen: IRect) -> Vec<IRect> {
    match shape {
        Shape::Hints { .. } => tag_regions(ops, screen),
        _ => draw::layout(ops, screen),
    }
}

/// Cover every op with a few rectangles that hug what is drawn: mark the tiles the ops touch, join
/// runs of tiles into rectangles, shrink each to what it holds, then merge the pair that wastes least
/// while merging is cheaper than another window (or there are more than [`MAX_REGIONS`]).
pub fn tag_regions(ops: &[Op], screen: IRect) -> Vec<IRect> {
    let mut raw = Vec::with_capacity(ops.len());
    for op in ops {
        op.boxes(&mut raw);
    }
    let boxes: Vec<IRect> = raw.into_iter().map(|b| b.intersect(&screen)).filter(|b| !b.is_empty()).collect();
    if boxes.is_empty() {
        return Vec::new();
    }
    let mut tile = 64;
    let mut regions = loop {
        let r = tiled(&boxes, tile);
        if r.len() <= START_PIECES || tile >= 4096 {
            break r;
        }
        tile *= 2;
    };
    // The pieces never overlap. Merge the pair that adds the least empty area while that is cheap or
    // there are too many windows; a merged box also takes in every piece it now overlaps, so windows
    // never overlap either.
    while regions.len() > 1 {
        // Rank pairs by the plain union first; only the few best take the slower absorb step.
        let mut pairs: Vec<(i64, usize, usize)> = Vec::with_capacity(regions.len() * regions.len() / 2);
        for i in 0..regions.len() {
            for j in i + 1..regions.len() {
                let u = regions[i].union(&regions[j]);
                pairs.push((u.area() - regions[i].area() - regions[j].area(), i, j));
            }
        }
        let few = pairs.len().min(8);
        pairs.select_nth_unstable_by_key(few - 1, |p| p.0);
        let mut best: Option<(i64, Vec<usize>, IRect)> = None;
        for &(_, i, j) in &pairs[..few] {
            let (u, set) = absorb(&regions, regions[i].union(&regions[j]), vec![i, j]);
            let waste = u.area() - set.iter().map(|&k| regions[k].area()).sum::<i64>();
            if best.as_ref().is_none_or(|b| waste < b.0) {
                best = Some((waste, set, u));
            }
        }
        let Some((waste, mut set, u)) = best else { break };
        if waste > MERGE_PX && regions.len() <= MAX_REGIONS {
            break;
        }
        set.sort_unstable_by(|a, b| b.cmp(a));
        for k in set {
            regions.swap_remove(k);
        }
        regions.push(u);
    }
    for r in &mut regions {
        r.r = r.r.min(r.l + MAX_SIDE);
        r.b = r.b.min(r.t + MAX_SIDE);
    }
    regions
}

/// Grow `u` until it overlaps none of the other regions, taking in each one it touches.
fn absorb(regions: &[IRect], mut u: IRect, mut set: Vec<usize>) -> (IRect, Vec<usize>) {
    loop {
        let hit = (0..regions.len()).find(|k| !set.contains(k) && !regions[*k].intersect(&u).is_empty());
        let Some(k) = hit else { return (u, set) };
        u = u.union(&regions[k]);
        set.push(k);
    }
}

/// Rectangles of touched `t`-pixel tiles, each shrunk to the boxes inside it.
fn tiled(boxes: &[IRect], t: i32) -> Vec<IRect> {
    let mut occ: BTreeSet<(i32, i32)> = BTreeSet::new();
    for b in boxes {
        for ty in b.t.div_euclid(t)..=(b.b - 1).div_euclid(t) {
            for tx in b.l.div_euclid(t)..=(b.r - 1).div_euclid(t) {
                occ.insert((ty, tx));
            }
        }
    }
    // Runs of tiles along each row.
    let mut runs: Vec<(i32, i32, i32)> = Vec::new();
    for &(row, col) in &occ {
        match runs.last_mut() {
            Some((r, _, c1)) if *r == row && *c1 + 1 == col => *c1 = col,
            _ => runs.push((row, col, col)),
        }
    }
    // Stack runs with the same span in consecutive rows.
    let mut rects: Vec<(i32, i32, i32, i32)> = Vec::new();
    let mut open: HashMap<(i32, i32), usize> = HashMap::new();
    for (row, c0, c1) in runs {
        match open.get(&(c0, c1)) {
            Some(&i) if rects[i].1 + 1 == row => rects[i].1 = row,
            _ => {
                open.insert((c0, c1), rects.len());
                rects.push((row, row, c0, c1));
            }
        }
    }
    let mut out: Vec<IRect> = Vec::with_capacity(rects.len());
    for (r0, r1, c0, c1) in rects {
        let cell = IRect::new(c0 * t, r0 * t, (c1 + 1) * t, (r1 + 1) * t);
        let tight = boxes
            .iter()
            .map(|b| b.intersect(&cell))
            .filter(|b| !b.is_empty())
            .reduce(|a, b| a.union(&b));
        if let Some(tb) = tight {
            out.push(tb);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HintTag;
    use crate::scene::{self, tests_support::FakeText};

    fn mons() -> Vec<MonitorInfo> {
        let r = Rect::from_xywh(0, 0, 2560, 1440);
        vec![MonitorInfo {
            rect: r,
            work: r,
            dpi: 144,
            primary: true,
        }]
    }

    fn tags(n: usize) -> Vec<HintTag> {
        (0..n)
            .map(|i| {
                let (x, y) = (40 + (i as i32 % 20) * 110, 40 + (i as i32 / 20) * 40);
                HintTag {
                    text: (i + 1).to_string(),
                    rect: Rect::from_xywh(x, y, 33, 24),
                    target: Rect::from_xywh(x + 18, y + 12, 90, 30),
                    lit: i == 3,
                }
            })
            .collect()
    }

    fn built(shape: &Shape) -> scene::Scene {
        let look = Look::still(Rgb::from_u32(0xF2542D), Rgb(1.0, 1.0, 1.0));
        scene::build(shape, &look, &mons(), &mut FakeText)
    }

    #[test]
    fn windows_cover_every_tag_and_never_overlap() {
        let shape = Shape::Hints { tags: tags(300) };
        let sc = built(&shape);
        let screen = IRect::new(0, 0, 2560, 1440);
        let w = windows(&shape, &sc.ops, screen);
        assert!(!w.is_empty() && w.len() <= MAX_REGIONS, "{}", w.len());
        for i in 0..w.len() {
            for j in i + 1..w.len() {
                assert!(w[i].intersect(&w[j]).is_empty());
            }
        }
        let mut b = Vec::new();
        for op in &sc.ops {
            op.boxes(&mut b);
        }
        for bx in b {
            for (x, y) in [(bx.l, bx.t), (bx.r - 1, bx.b - 1)] {
                assert!(w.iter().any(|r| x >= r.l && x < r.r && y >= r.t && y < r.b), "({x},{y})");
            }
        }
    }

    #[test]
    fn a_column_of_tags_uses_a_narrow_strip() {
        let col: Vec<HintTag> = (0..200)
            .map(|i| HintTag {
                text: (i + 1).to_string(),
                rect: Rect::from_xywh(100, 20 + i * 30, 33, 24),
                target: Rect::from_xywh(120, 20 + i * 30, 600, 30),
                lit: false,
            })
            .collect();
        let shape = Shape::Hints { tags: col };
        let sc = built(&shape);
        let w = windows(&shape, &sc.ops, IRect::new(0, 0, 2560, 10_000));
        let area: i64 = w.iter().map(IRect::area).sum();
        // About 40 px wide by 6000 tall, far less than a full-width window.
        assert!(area < 60 * 6100, "{area} {w:?}");
    }

    #[test]
    fn tags_draw_text_inside_the_chip_and_light_up() {
        let t = tags(5);
        let sc = built(&Shape::Hints { tags: t.clone() });
        let cv = draw::render(&sc.ops, IRect::new(0, 0, 800, 200));
        // The chip centre is opaque; far outside is clear.
        let (cx, cy) = t[0].rect.center();
        assert!(cv.rgba_at(cx, cy)[3] > 0.99);
        assert_eq!(cv.rgba_at(t[0].rect.right + 6, cy)[3], 0.0);
        // The lit tag (index 3) uses the accent fill.
        let r = t[3].rect;
        let p = cv.rgba_at(r.left + 3, r.top + 3);
        assert!(p[0] > 0.8 && p[2] < 0.4, "{p:?}");
    }

    #[test]
    #[ignore]
    fn time_parts() {
        let shape = Shape::Hints { tags: tags(400) };
        let sc = built(&shape);
        let screen = IRect::new(0, 0, 2560, 1440);
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let w = windows(&shape, &sc.ops, screen);
            let t_layout = t.elapsed();
            let t = std::time::Instant::now();
            let mut px = 0;
            for r in &w {
                px += draw::render_bgra(&sc.ops, *r, |p, _, _| std::hint::black_box(p).len());
            }
            let stripes = t.elapsed();
            let t = std::time::Instant::now();
            for r in &w {
                std::hint::black_box(draw::render(&sc.ops, *r).to_bgra());
            }
            eprintln!(
                "windows {} px {px} layout {t_layout:?} stripes {stripes:?} whole {:?}",
                w.len(),
                t.elapsed()
            );
        }
    }

    #[test]
    fn grid_numbers_sit_in_their_cells() {
        let area = Rect::from_xywh(0, 0, 900, 600);
        let sc = built(&Shape::Grid { area, depth: 0 });
        let texts: Vec<(i32, i32)> = sc
            .ops
            .iter()
            .filter_map(|o| match o {
                Op::Text { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 9);
        for (n, (x, y)) in texts.iter().enumerate() {
            let (col, row) = (n as i32 % 3, n as i32 / 3);
            assert!(*x > col * 300 && *x < (col + 1) * 300 && *y > row * 200 && *y < (row + 1) * 200);
        }
    }
}
