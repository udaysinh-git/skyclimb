//! Antialiased vector drawing for annotations, into premultiplied pixels. Pure, no Win32.
//!
//! A scene is a list of [`Op`]s in physical screen coordinates (pixel edges on integers). It is drawn into
//! a [`Canvas`] that covers any screen region, so the same scene can be split over several small windows
//! (see [`layout`]) or drawn whole for tests and previews. Strokes are polylines with round joins and caps,
//! evaluated as distance to the nearest segment per pixel, which keeps thick curves smooth at any scale.

use std::sync::Arc;

use crate::raster::{Rgb, TextMask, sd_polygon, sd_round_box};

pub type Pt = (f32, f32);

/// Integer screen rect, right and bottom exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IRect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl IRect {
    pub fn new(l: i32, t: i32, r: i32, b: i32) -> IRect {
        IRect { l, t, r, b }
    }
    /// The smallest integer rect holding the float box grown by `pad`.
    pub fn around(l: f32, t: f32, r: f32, b: f32, pad: f32) -> IRect {
        IRect {
            l: (l - pad).floor() as i32,
            t: (t - pad).floor() as i32,
            r: (r + pad).ceil() as i32,
            b: (b + pad).ceil() as i32,
        }
    }
    pub fn w(&self) -> i32 {
        self.r - self.l
    }
    pub fn h(&self) -> i32 {
        self.b - self.t
    }
    pub fn is_empty(&self) -> bool {
        self.r <= self.l || self.b <= self.t
    }
    pub fn area(&self) -> i64 {
        if self.is_empty() { 0 } else { self.w() as i64 * self.h() as i64 }
    }
    pub fn union(&self, o: &IRect) -> IRect {
        IRect::new(self.l.min(o.l), self.t.min(o.t), self.r.max(o.r), self.b.max(o.b))
    }
    pub fn intersect(&self, o: &IRect) -> IRect {
        IRect::new(self.l.max(o.l), self.t.max(o.t), self.r.min(o.r), self.b.min(o.b))
    }
}

/// Dash pattern along a stroke, in physical pixels. `phase` shifts the pattern along the path.
#[derive(Debug, Clone, Copy)]
pub struct Dash {
    pub on: f32,
    pub off: f32,
    pub phase: f32,
}

#[derive(Debug, Clone)]
pub enum Op {
    /// A polyline of width `width` with round joins and caps. `upto` draws only the first that many pixels
    /// of its length (draw-on animation).
    Stroke {
        pts: Vec<Pt>,
        closed: bool,
        width: f32,
        color: Rgb,
        alpha: f32,
        dash: Option<Dash>,
        upto: Option<f32>,
    },
    /// A filled polygon with corners rounded by `round`.
    Poly {
        pts: Vec<Pt>,
        round: f32,
        color: Rgb,
        alpha: f32,
    },
    /// A filled rounded rectangle.
    Fill {
        l: f32,
        t: f32,
        r: f32,
        b: f32,
        radius: f32,
        color: Rgb,
        alpha: f32,
    },
    Disc {
        c: Pt,
        r: f32,
        color: Rgb,
        alpha: f32,
    },
    /// Text coverage placed with its top left at (x, y).
    Text {
        x: i32,
        y: i32,
        mask: Arc<TextMask>,
        color: Rgb,
        alpha: f32,
    },
    /// A translucent scrim over `area` with rounded holes. Windows draw the flat part with a solid
    /// layered panel; only the rounded hole corners need pixels, so [`Op::boxes`] reports just those.
    Scrim {
        area: IRect,
        holes: Vec<(IRect, f32)>,
        color: Rgb,
        alpha: f32,
    },
}

fn seg_box(a: Pt, b: Pt, pad: f32) -> IRect {
    IRect::around(a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1), pad)
}

impl Op {
    /// Tight boxes around what this op can touch, used to decide which windows a scene needs.
    pub fn boxes(&self, out: &mut Vec<IRect>) {
        match self {
            Op::Stroke {
                pts, closed, width, upto, ..
            } => {
                let pad = width * 0.5 + 1.0;
                if pts.len() == 1 {
                    out.push(seg_box(pts[0], pts[0], pad));
                }
                let mut run = 0.0;
                for (a, b) in segments(pts, *closed) {
                    if upto.is_some_and(|u| run > u) {
                        break;
                    }
                    run += dist(a, b);
                    out.push(seg_box(a, b, pad));
                }
            }
            Op::Poly { pts, round, .. } => {
                let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                for p in pts {
                    (l, t, r, b) = (l.min(p.0), t.min(p.1), r.max(p.0), b.max(p.1));
                }
                if !pts.is_empty() {
                    out.push(IRect::around(l, t, r, b, round + 1.0));
                }
            }
            Op::Fill { l, t, r, b, .. } => out.push(IRect::around(*l, *t, *r, *b, 1.0)),
            Op::Disc { c, r, .. } => out.push(IRect::around(c.0 - r, c.1 - r, c.0 + r, c.1 + r, 1.0)),
            Op::Text { x, y, mask, .. } => out.push(IRect::new(*x, *y, x + mask.w as i32, y + mask.h as i32)),
            Op::Scrim { area, holes, .. } => {
                for (h, radius) in holes {
                    let band = radius.ceil() as i32 + 1;
                    for b in [
                        IRect::new(h.l, h.t, h.r, (h.t + band).min(h.b)),
                        IRect::new(h.l, (h.b - band).max(h.t), h.r, h.b),
                    ] {
                        let b = b.intersect(area);
                        if !b.is_empty() {
                            out.push(b);
                        }
                    }
                }
            }
        }
    }
}

fn dist(a: Pt, b: Pt) -> f32 {
    ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt()
}

fn segments(pts: &[Pt], closed: bool) -> impl Iterator<Item = (Pt, Pt)> + '_ {
    let n = pts.len();
    let extra = if closed && n > 2 { 1 } else { 0 };
    (0..n.saturating_sub(1) + extra).map(move |i| (pts[i], pts[(i + 1) % n]))
}

/// Total length of a polyline.
pub fn path_len(pts: &[Pt], closed: bool) -> f32 {
    segments(pts, closed).map(|(a, b)| dist(a, b)).sum()
}

/// The point at arc length `s` along an open polyline, and the unit direction there.
pub fn point_at(pts: &[Pt], s: f32) -> (Pt, Pt) {
    let mut run = 0.0;
    let mut last = ((0.0, 0.0), (1.0, 0.0));
    for (a, b) in segments(pts, false) {
        let l = dist(a, b);
        if l <= 0.0 {
            continue;
        }
        let d = ((b.0 - a.0) / l, (b.1 - a.1) / l);
        if run + l >= s {
            let t = ((s - run) / l).clamp(0.0, 1.0);
            return ((a.0 + d.0 * l * t, a.1 + d.1 * l * t), d);
        }
        run += l;
        last = (b, d);
    }
    if pts.len() == 1 {
        return (pts[0], (1.0, 0.0));
    }
    last
}

/// Premultiplied RGBA pixels for one screen region.
pub struct Canvas {
    pub x0: i32,
    pub y0: i32,
    pub w: usize,
    pub h: usize,
    px: Vec<[f32; 4]>,
    cov: Vec<f32>,
    /// Canvas-clipped boxes ops drew into, so packing a sparse canvas skips the empty rest.
    drawn: Vec<IRect>,
    /// Set when an op without boxes (a scrim) drew, or too many boxes were kept.
    drawn_all: bool,
}

impl Canvas {
    pub fn new(region: IRect) -> Canvas {
        let (w, h) = (region.w().max(0) as usize, region.h().max(0) as usize);
        Canvas {
            x0: region.l,
            y0: region.t,
            w,
            h,
            px: vec![[0.0; 4]; w * h],
            cov: Vec::new(),
            drawn: Vec::new(),
            drawn_all: false,
        }
    }

    fn note_drawn(&mut self, op: &Op) {
        if self.drawn_all {
            return;
        }
        if matches!(op, Op::Scrim { .. }) || self.drawn.len() > 8192 {
            self.drawn_all = true;
            self.drawn.clear();
            return;
        }
        let start = self.drawn.len();
        op.boxes(&mut self.drawn);
        let region = self.region();
        // Boxes are grown 1 px: antialiased edges may spill past an op's nominal box.
        let mut k = start;
        while k < self.drawn.len() {
            let b = self.drawn[k];
            let g = IRect::new(b.l - 1, b.t - 1, b.r + 1, b.b + 1).intersect(&region);
            // A chip's fill and text sit inside its rim: keep only the outer box.
            let inside = self.drawn[start.saturating_sub(4)..start].iter().any(|o| o.intersect(&g) == g);
            if g.is_empty() || inside {
                self.drawn.swap_remove(k);
            } else {
                self.drawn[k] = g;
                k += 1;
            }
        }
    }

    pub fn region(&self) -> IRect {
        IRect::new(self.x0, self.y0, self.x0 + self.w as i32, self.y0 + self.h as i32)
    }

    #[inline]
    fn over(&mut self, i: usize, c: Rgb, a: f32) {
        if a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let p = &mut self.px[i];
        let k = 1.0 - a;
        p[0] = c.0 * a + p[0] * k;
        p[1] = c.1 * a + p[1] * k;
        p[2] = c.2 * a + p[2] * k;
        p[3] = a + p[3] * k;
    }

    /// Canvas-local pixel bounds of a screen rect, clipped. Empty ranges when outside.
    fn clip(&self, r: IRect) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let c = r.intersect(&self.region());
        if c.is_empty() {
            return (0..0, 0..0);
        }
        (
            (c.l - self.x0) as usize..(c.r - self.x0) as usize,
            (c.t - self.y0) as usize..(c.b - self.y0) as usize,
        )
    }

    #[inline]
    fn centre(&self, x: usize, y: usize) -> Pt {
        (self.x0 as f32 + x as f32 + 0.5, self.y0 as f32 + y as f32 + 0.5)
    }

    pub fn draw(&mut self, op: &Op) {
        self.note_drawn(op);
        match op {
            Op::Stroke {
                pts,
                closed,
                width,
                color,
                alpha,
                dash,
                upto,
            } => self.stroke(pts, *closed, *width, *color, *alpha, *dash, *upto),
            Op::Poly { pts, round, color, alpha } => {
                let mut b = Vec::new();
                op.boxes(&mut b);
                let Some(bb) = b.first() else { return };
                let (xs, ys) = self.clip(*bb);
                for y in ys {
                    for x in xs.clone() {
                        let d = sd_polygon(self.centre(x, y), pts) - round;
                        self.over(y * self.w + x, *color, alpha * (0.5 - d).clamp(0.0, 1.0));
                    }
                }
            }
            Op::Fill {
                l,
                t,
                r,
                b,
                radius,
                color,
                alpha,
            } => {
                let (xs, ys) = self.clip(IRect::around(*l, *t, *r, *b, 1.0));
                let c = ((l + r) * 0.5, (t + b) * 0.5);
                let half = ((r - l) * 0.5, (b - t) * 0.5);
                let rad = radius.min(half.0).min(half.1).max(0.0);
                for y in ys {
                    for x in xs.clone() {
                        let d = sd_round_box(self.centre(x, y), c, half, rad);
                        self.over(y * self.w + x, *color, alpha * (0.5 - d).clamp(0.0, 1.0));
                    }
                }
            }
            Op::Disc { c, r, color, alpha } => {
                let (xs, ys) = self.clip(IRect::around(c.0 - r, c.1 - r, c.0 + r, c.1 + r, 1.0));
                for y in ys {
                    for x in xs.clone() {
                        let d = dist(self.centre(x, y), *c) - r;
                        self.over(y * self.w + x, *color, alpha * (0.5 - d).clamp(0.0, 1.0));
                    }
                }
            }
            Op::Text { x, y, mask, color, alpha } => {
                let (xs, ys) = self.clip(IRect::new(*x, *y, x + mask.w as i32, y + mask.h as i32));
                let lut = crate::raster::text_alpha(*color);
                for cy in ys {
                    for cx in xs.clone() {
                        let mx = (self.x0 + cx as i32 - x) as usize;
                        let my = (self.y0 + cy as i32 - y) as usize;
                        let c = mask.cov[my * mask.w + mx];
                        if c > 0 {
                            self.over(cy * self.w + cx, *color, alpha * lut[c as usize]);
                        }
                    }
                }
            }
            Op::Scrim { area, holes, color, alpha } => {
                let (xs, ys) = self.clip(*area);
                for y in ys {
                    for x in xs.clone() {
                        let p = self.centre(x, y);
                        let mut out = 1.0f32;
                        for (h, radius) in holes {
                            let (hl, ht, hr, hb) = (h.l as f32, h.t as f32, h.r as f32, h.b as f32);
                            if p.0 < hl - 1.0 || p.0 > hr + 1.0 || p.1 < ht - 1.0 || p.1 > hb + 1.0 {
                                continue;
                            }
                            let c = ((hl + hr) * 0.5, (ht + hb) * 0.5);
                            let half = ((hr - hl) * 0.5, (hb - ht) * 0.5);
                            let d = sd_round_box(p, c, half, radius.min(half.0).min(half.1));
                            out = out.min((0.5 + d).clamp(0.0, 1.0));
                        }
                        self.over(y * self.w + x, *color, alpha * out);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke(&mut self, pts: &[Pt], closed: bool, width: f32, color: Rgb, alpha: f32, dash: Option<Dash>, upto: Option<f32>) {
        if pts.is_empty() || self.w == 0 || self.h == 0 {
            return;
        }
        let hw = width * 0.5;
        if self.cov.len() != self.w * self.h {
            self.cov = vec![0.0; self.w * self.h];
        }
        // Coverage is the max over segments, so joins are not blended twice.
        let mut touched: Option<IRect> = None;
        let single = [(pts[0], pts[0])];
        let segs: Vec<(Pt, Pt)> = if pts.len() == 1 {
            single.to_vec()
        } else {
            segments(pts, closed).collect()
        };
        let mut run = 0.0f32;
        for (a, mut b) in segs {
            let mut len = dist(a, b);
            if let Some(u) = upto {
                if run >= u {
                    break;
                }
                if run + len > u && len > 0.0 {
                    let t = (u - run) / len;
                    b = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                    len = u - run;
                }
            }
            let bx = seg_box(a, b, hw + 1.0);
            let (xs, ys) = self.clip(bx);
            if !xs.is_empty() && !ys.is_empty() {
                let c = bx.intersect(&self.region());
                touched = Some(touched.map_or(c, |t| t.union(&c)));
            }
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let l2 = dx * dx + dy * dy;
            for y in ys {
                for x in xs.clone() {
                    let p = self.centre(x, y);
                    let t = if l2 > 0.0 {
                        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let q = (a.0 + dx * t, a.1 + dy * t);
                    let mut c = (hw + 0.5 - dist(p, q)).clamp(0.0, 1.0);
                    if c <= 0.0 {
                        continue;
                    }
                    if let Some(ds) = dash {
                        let period = ds.on + ds.off;
                        let m = (run + t * len + ds.phase).rem_euclid(period);
                        let along = if m < ds.on {
                            (m.min(ds.on - m) + 0.5).clamp(0.0, 1.0)
                        } else {
                            (0.5 - (m - ds.on).min(period - m)).clamp(0.0, 1.0)
                        };
                        c *= along;
                    }
                    let i = y * self.w + x;
                    if c > self.cov[i] {
                        self.cov[i] = c;
                    }
                }
            }
            run += len;
        }
        if let Some(t) = touched {
            let (xs, ys) = self.clip(t);
            for y in ys {
                for x in xs.clone() {
                    let i = y * self.w + x;
                    let c = std::mem::take(&mut self.cov[i]);
                    if c > 0.0 {
                        self.over(i, color, alpha * c);
                    }
                }
            }
        }
    }

    /// Pixels as `0xAARRGGBB` with premultiplied colour, the layout `UpdateLayeredWindow` expects.
    /// A canvas on `buf`, which must hold only zeros (any length; it grows as needed).
    fn on_zeroed(region: IRect, mut buf: Vec<[f32; 4]>) -> Canvas {
        let (w, h) = (region.w().max(0) as usize, region.h().max(0) as usize);
        if buf.len() < w * h {
            buf.resize(w * h, [0.0; 4]);
        }
        Canvas {
            x0: region.l,
            y0: region.t,
            w,
            h,
            px: buf,
            cov: Vec::new(),
            drawn: Vec::new(),
            drawn_all: false,
        }
    }

    /// The pixel buffer back, zeroed where ops drew so it can be reused.
    fn into_zeroed(mut self) -> Vec<[f32; 4]> {
        let n = self.w * self.h;
        if self.drawn_all {
            self.px[..n].fill([0.0; 4]);
        } else {
            for r in &self.drawn {
                for y in (r.t - self.y0) as usize..(r.b - self.y0) as usize {
                    let row = y * self.w;
                    self.px[row + (r.l - self.x0) as usize..row + (r.r - self.x0) as usize].fill([0.0; 4]);
                }
            }
        }
        self.px
    }

    /// Pack into `out` (w * h, all zero), touching only drawn pixels.
    fn pack_into(&self, out: &mut [u32]) {
        if self.drawn_all {
            for (o, p) in out.iter_mut().zip(&self.px) {
                *o = pack(*p);
            }
            return;
        }
        for r in &self.drawn {
            for y in (r.t - self.y0) as usize..(r.b - self.y0) as usize {
                let row = y * self.w;
                for x in (r.l - self.x0) as usize..(r.r - self.x0) as usize {
                    out[row + x] = pack(self.px[row + x]);
                }
            }
        }
    }

    #[cfg(test)]
    pub fn to_bgra(&self) -> Vec<u32> {
        let mut out = vec![0u32; self.w * self.h];
        self.pack_into(&mut out);
        out
    }

    /// Multiply every pixel's opacity (premultiplied, so colour too).
    pub fn scale_alpha(&mut self, k: f32) {
        for p in &mut self.px {
            *p = p.map(|v| v * k);
        }
    }

    /// Alpha at a screen pixel, 0..=1. For tests.
    #[cfg(test)]
    pub fn alpha_at(&self, x: i32, y: i32) -> f32 {
        if x < self.x0 || y < self.y0 || x >= self.x0 + self.w as i32 || y >= self.y0 + self.h as i32 {
            return 0.0;
        }
        self.px[(y - self.y0) as usize * self.w + (x - self.x0) as usize][3]
    }

    /// Premultiplied (r, g, b, a) at a screen pixel. For tests and previews.
    pub fn rgba_at(&self, x: i32, y: i32) -> [f32; 4] {
        if x < self.x0 || y < self.y0 || x >= self.x0 + self.w as i32 || y >= self.y0 + self.h as i32 {
            return [0.0; 4];
        }
        self.px[(y - self.y0) as usize * self.w + (x - self.x0) as usize]
    }
}

/// One premultiplied pixel as `0xAARRGGBB`.
#[inline]
fn pack([r, g, b, a]: [f32; 4]) -> u32 {
    if a <= 0.0 {
        return 0;
    }
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let a8 = q(a);
    // Rounding must never make a colour channel exceed alpha.
    let c = |v: f32| q(v).min(a8);
    (a8 << 24) | (c(r) << 16) | (c(g) << 8) | c(b)
}

thread_local! {
    /// A stripe of float pixels, all zero between uses (about 1 MB for a 2560 px wide window).
    static STRIPE: std::cell::RefCell<Vec<[f32; 4]>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Rows per stripe in [`render_into`].
const STRIPE_ROWS: i32 = 24;

/// Like [`render_into`], into a fresh buffer handed to `f` with its width and height.
pub fn render_bgra<R>(ops: &[Op], region: IRect, f: impl FnOnce(&[u32], usize, usize) -> R) -> R {
    let (w, h) = (region.w().max(0) as usize, region.h().max(0) as usize);
    let mut out = vec![0u32; w * h];
    render_into(ops, region, &mut out);
    f(&out, w, h)
}

/// Draw every op that touches `region` into `out` (`w * h` pixels, any contents), packed as
/// `UpdateLayeredWindow` takes them. The same pixels as `render(ops, region).to_bgra()`, made a stripe
/// of rows at a time in a small buffer this thread keeps, so a large, mostly empty window (a set of
/// hint tags) costs about what its drawn pixels cost rather than four floats per pixel of its area.
pub fn render_into(ops: &[Op], region: IRect, out: &mut [u32]) {
    let w = region.w().max(0) as usize;
    out.fill(0);
    let mut boxes = Vec::new();
    let relevant: Vec<(usize, Option<IRect>)> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| {
            if let Op::Scrim { area, .. } = op {
                return (!area.intersect(&region).is_empty()).then_some((i, None));
            }
            boxes.clear();
            op.boxes(&mut boxes);
            let b = boxes.iter().copied().reduce(|a, b| a.union(&b))?;
            (!b.intersect(&region).is_empty()).then_some((i, Some(b)))
        })
        .collect();
    let mut buf = STRIPE.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let mut y = region.t;
    while y < region.b {
        let sr = IRect::new(region.l, y, region.r, (y + STRIPE_ROWS).min(region.b));
        let mut cv = Canvas::on_zeroed(sr, buf);
        for (i, b) in &relevant {
            // Boxes are what layout and clipping use; antialiased edges stay inside them.
            if b.is_none_or(|b| !IRect::new(b.l - 1, b.t - 1, b.r + 1, b.b + 1).intersect(&sr).is_empty()) {
                cv.draw(&ops[*i]);
            }
        }
        let start = (y - region.t) as usize * w;
        cv.pack_into(&mut out[start..start + cv.w * cv.h]);
        buf = cv.into_zeroed();
        y = sr.b;
    }
    STRIPE.with(|s| *s.borrow_mut() = buf);
}

/// Draw every op that touches `region`.
pub fn render(ops: &[Op], region: IRect) -> Canvas {
    let mut cv = Canvas::new(region);
    let mut b = Vec::new();
    for op in ops {
        b.clear();
        op.boxes(&mut b);
        let touches = matches!(op, Op::Scrim { area, .. } if !area.intersect(&region).is_empty())
            || b.iter().any(|r| !r.intersect(&region).is_empty());
        if touches {
            cv.draw(op);
        }
    }
    cv
}

/// Union of every op's boxes.
#[cfg(test)]
pub fn bounds(ops: &[Op]) -> Option<IRect> {
    let mut b = Vec::new();
    for op in ops {
        op.boxes(&mut b);
        if let Op::Scrim { area, .. } = op {
            b.push(*area);
        }
    }
    b.into_iter().reduce(|a, r| a.union(&r))
}

/// Most windows one annotation may use before its pieces are merged into one.
pub const MAX_WINDOWS: usize = 12;
/// Largest side of one window, in pixels.
const MAX_SIDE: i32 = 8192;

/// Merging two pieces is worth it when the merged window wastes little area. Every extra window costs
/// about a millisecond to create and show, so up to 32k wasted pixels (128 KB) is accepted for one fewer.
fn worth(a: &IRect, b: &IRect) -> bool {
    let u = a.union(b);
    let covered = a.area() + b.area() - a.intersect(b).area();
    u.area() - covered <= 32_768 + (a.area() + b.area()) / 2
}

/// Group the scene's pieces into a few windows, each sized to what it holds, clipped to `screen`. A
/// highlight around a large rect becomes edge strips and a long arrow a chain of small boxes, so memory
/// follows the drawn area rather than the bounding box.
pub fn layout(ops: &[Op], screen: IRect) -> Vec<IRect> {
    let mut boxes = Vec::new();
    for op in ops {
        let start = boxes.len();
        op.boxes(&mut boxes);
        // Consecutive pieces of one path merge first; this keeps long strokes cheap to lay out.
        let mut run: Vec<IRect> = Vec::new();
        for b in boxes.drain(start..) {
            match run.last_mut() {
                Some(last) if worth(last, &b) => *last = last.union(&b),
                _ => run.push(b),
            }
        }
        boxes.extend(run);
    }
    let mut out: Vec<IRect> = boxes.into_iter().map(|b| b.intersect(&screen)).filter(|b| !b.is_empty()).collect();
    loop {
        let mut merged = false;
        'outer: for i in 0..out.len() {
            for j in i + 1..out.len() {
                if worth(&out[i], &out[j]) {
                    out[i] = out[i].union(&out[j]);
                    out.swap_remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            break;
        }
    }
    if out.len() > MAX_WINDOWS
        && let Some(all) = out.iter().copied().reduce(|a, b| a.union(&b))
    {
        out = vec![all];
    }
    for r in &mut out {
        r.r = r.r.min(r.l + MAX_SIDE);
        r.b = r.b.min(r.t + MAX_SIDE);
    }
    out
}

/// Flatten a quadratic Bezier into `n` segments.
pub fn quad(p0: Pt, c: Pt, p1: Pt, n: usize) -> Vec<Pt> {
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            (
                u * u * p0.0 + 2.0 * u * t * c.0 + t * t * p1.0,
                u * u * p0.1 + 2.0 * u * t * c.1 + t * t * p1.1,
            )
        })
        .collect()
}

/// Flatten a cubic Bezier into `n` segments.
pub fn cubic(p0: Pt, c0: Pt, c1: Pt, p1: Pt, n: usize) -> Vec<Pt> {
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (a * p0.0 + b * c0.0 + c * c1.0 + d * p1.0, a * p0.1 + b * c0.1 + c * c1.1 + d * p1.1)
        })
        .collect()
}

/// A smooth curve through every point (Catmull-Rom as cubic Beziers), for freehand strokes.
pub fn smooth(pts: &[Pt], per_span: usize) -> Vec<Pt> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let mut out = vec![pts[0]];
    for i in 0..pts.len() - 1 {
        let p0 = pts[i.saturating_sub(1)];
        let (p1, p2) = (pts[i], pts[i + 1]);
        let p3 = pts[(i + 2).min(pts.len() - 1)];
        let c0 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
        let c1 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
        out.extend(cubic(p1, c0, c1, p2, per_span).into_iter().skip(1));
    }
    out
}

/// A closed rounded rectangle path, corners flattened finely enough to be exact at stroke widths.
pub fn round_rect_path(l: f32, t: f32, r: f32, b: f32, radius: f32) -> Vec<Pt> {
    let rad = radius.min((r - l) * 0.5).min((b - t) * 0.5).max(0.0);
    let n = ((rad / 1.5).ceil() as usize).clamp(2, 16);
    let mut out = Vec::with_capacity(4 * (n + 1));
    let corners = [
        ((r - rad, t + rad), -90.0f32),
        ((r - rad, b - rad), 0.0),
        ((l + rad, b - rad), 90.0),
        ((l + rad, t + rad), 180.0),
    ];
    for (c, start) in corners {
        for i in 0..=n {
            let a = (start + 90.0 * i as f32 / n as f32).to_radians();
            out.push((c.0 + rad * a.cos(), c.1 + rad * a.sin()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgb = Rgb(1.0, 0.0, 0.0);

    fn line(a: Pt, b: Pt, w: f32) -> Op {
        Op::Stroke {
            pts: vec![a, b],
            closed: false,
            width: w,
            color: RED,
            alpha: 1.0,
            dash: None,
            upto: None,
        }
    }

    #[test]
    fn horizontal_stroke_covers_its_width_and_nothing_else() {
        let cv = render(&[line((10.0, 20.0), (90.0, 20.0), 4.0)], IRect::new(0, 0, 100, 40));
        // Rows 18 and 19 and 20 and 21 have centres within 2 px of y = 20.
        for y in 18..22 {
            assert!(cv.alpha_at(50, y) > 0.99, "row {y}");
        }
        assert!(cv.alpha_at(50, 16) < 0.01);
        assert!(cv.alpha_at(50, 24) < 0.01);
        assert!(cv.alpha_at(50, 5) == 0.0);
    }

    #[test]
    fn upto_cuts_the_stroke() {
        let mut op = line((0.0, 10.0), (100.0, 10.0), 2.0);
        if let Op::Stroke { upto, .. } = &mut op {
            *upto = Some(40.0);
        }
        let cv = render(&[op], IRect::new(0, 0, 100, 20));
        assert!(cv.alpha_at(30, 10) > 0.9);
        assert!(cv.alpha_at(45, 10) < 0.01);
    }

    #[test]
    fn dashes_leave_gaps() {
        let op = Op::Stroke {
            pts: vec![(0.0, 10.0), (100.0, 10.0)],
            closed: false,
            width: 2.0,
            color: RED,
            alpha: 1.0,
            dash: Some(Dash {
                on: 6.0,
                off: 4.0,
                phase: 0.0,
            }),
            upto: None,
        };
        let cv = render(&[op], IRect::new(0, 0, 100, 20));
        assert!(cv.alpha_at(3, 10) > 0.9);
        assert!(cv.alpha_at(8, 10) < 0.01);
        assert!(cv.alpha_at(13, 10) > 0.9);
    }

    #[test]
    fn stripes_match_a_whole_canvas() {
        let red = Rgb(0.9, 0.2, 0.1);
        let mask = std::sync::Arc::new(TextMask {
            w: 9,
            h: 7,
            cov: (0..63).map(|i| (i * 4) as u8).collect(),
        });
        let ops = vec![
            Op::Fill {
                l: 10.3,
                t: 50.6,
                r: 90.2,
                b: 140.1,
                radius: 6.0,
                color: red,
                alpha: 0.8,
            },
            Op::Stroke {
                pts: vec![(5.0, 5.0), (180.0, 70.0), (60.0, 190.0)],
                closed: false,
                width: 3.0,
                color: Rgb(0.1, 0.5, 0.9),
                alpha: 1.0,
                dash: Some(Dash {
                    on: 6.0,
                    off: 4.0,
                    phase: 1.0,
                }),
                upto: None,
            },
            Op::Disc {
                c: (150.0, 63.5),
                r: 9.5,
                color: red,
                alpha: 1.0,
            },
            Op::Text {
                x: 120,
                y: 128,
                mask,
                color: Rgb(1.0, 1.0, 1.0),
                alpha: 1.0,
            },
        ];
        // Twice, so the second pass runs on reused buffers.
        for region in [IRect::new(0, 0, 200, 200), IRect::new(3, 40, 170, 199)] {
            let whole = render(&ops, region).to_bgra();
            render_bgra(&ops, region, |px, w, h| {
                assert_eq!((w, h), (region.w() as usize, region.h() as usize));
                assert_eq!(px, &whole[..]);
            });
        }
    }

    #[test]
    fn premultiplied_channels_never_exceed_alpha() {
        let ops = vec![
            line((5.0, 5.0), (60.0, 33.0), 3.3),
            Op::Disc {
                c: (30.0, 20.0),
                r: 7.3,
                color: Rgb(0.2, 0.9, 0.4),
                alpha: 0.6,
            },
            Op::Fill {
                l: 2.5,
                t: 3.5,
                r: 40.2,
                b: 30.1,
                radius: 6.0,
                color: Rgb(0.9, 0.9, 1.0),
                alpha: 0.3,
            },
        ];
        let cv = render(&ops, IRect::new(0, 0, 64, 40));
        for p in cv.to_bgra() {
            let a = p >> 24;
            assert!((p >> 16) & 0xff <= a && (p >> 8) & 0xff <= a && p & 0xff <= a);
        }
    }

    #[test]
    fn split_render_matches_whole_render() {
        let ops = vec![line((5.0, 5.0), (150.0, 90.0), 5.0)];
        let whole = render(&ops, IRect::new(0, 0, 160, 100));
        let part = render(&ops, IRect::new(70, 40, 100, 60));
        for y in 40..60 {
            for x in 70..100 {
                assert_eq!(whole.rgba_at(x, y), part.rgba_at(x, y));
            }
        }
    }

    #[test]
    fn layout_splits_a_large_ring_into_strips() {
        let path = round_rect_path(100.0, 100.0, 1300.0, 900.0, 9.0);
        let ops = vec![Op::Stroke {
            pts: path,
            closed: true,
            width: 4.0,
            color: RED,
            alpha: 1.0,
            dash: None,
            upto: None,
        }];
        let screen = IRect::new(0, 0, 2560, 1440);
        let windows = layout(&ops, screen);
        let total: i64 = windows.iter().map(|w| w.area()).sum();
        assert!(windows.len() >= 4 && windows.len() <= MAX_WINDOWS, "{windows:?}");
        // Far less than the 1200 x 800 bounding box.
        assert!(total < 1200 * 800 / 8, "{total}");
        // Every drawn pixel lies inside some window.
        let cv = render(&ops, IRect::new(90, 90, 1310, 910));
        for y in (90..910).step_by(3) {
            for x in (90..1310).step_by(3) {
                if cv.alpha_at(x, y) > 0.0 {
                    assert!(windows.iter().any(|w| x >= w.l && x < w.r && y >= w.t && y < w.b), "({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn layout_keeps_a_small_shape_in_one_window() {
        let ops = vec![Op::Stroke {
            pts: round_rect_path(10.0, 10.0, 130.0, 42.0, 6.0),
            closed: true,
            width: 3.0,
            color: RED,
            alpha: 1.0,
            dash: None,
            upto: None,
        }];
        assert_eq!(layout(&ops, IRect::new(0, 0, 500, 500)).len(), 1);
    }

    #[test]
    fn smooth_passes_through_points() {
        let pts = [(0.0, 0.0), (50.0, 30.0), (100.0, 0.0), (150.0, 40.0)];
        let s = smooth(&pts, 8);
        for p in pts {
            assert!(s.iter().any(|q| dist(*q, p) < 1e-3));
        }
    }
}
