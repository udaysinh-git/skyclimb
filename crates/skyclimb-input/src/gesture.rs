//! Pointer gestures: a timed path drawn with a button held down (a circle on a drawing canvas, a
//! stroke through points, a press held in one place). This module is the plain maths: shapes,
//! sampling at a fixed rate with constant or eased speed, rounding to whole pixels, the text form the
//! engine accepts, and the measures a test canvas reports (roundness, closure). Sending is
//! `Injector::gesture`.
//!
//! Coordinates are physical pixels on the virtual desktop as `f64`; a pixel index `p` covers
//! `[p, p + 1)`, so the exact path is rounded to the nearest pixel, never truncated. Absolute moves
//! are not touched by pointer acceleration, and `mouse::normalize` lands every pixel exactly, so the
//! only error left is this rounding: at most half a pixel on each axis, and for circles and ellipses
//! the pixel is chosen to keep the radial error at or under half a pixel.

use crate::mouse::{Button, Point};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Slowest and fastest sampling rates. Windows raises one WM_MOUSEMOVE per distinct position; 240 Hz
/// keeps a 700 ms circle at about 170 points.
pub const MIN_RATE_HZ: u32 = 120;
pub const MAX_RATE_HZ: u32 = 1000;
pub const DEFAULT_RATE_HZ: u32 = 240;
/// Longest gesture accepted (a stroke this long is a mistake, and it holds the button down).
pub const MAX_DURATION_MS: u64 = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

impl Pt {
    pub fn new(x: f64, y: f64) -> Self {
        Pt { x, y }
    }
    fn dist(self, o: Pt) -> f64 {
        (self.x - o.x).hypot(self.y - o.y)
    }
    fn lerp(self, o: Pt, t: f64) -> Pt {
        Pt::new(self.x + (o.x - self.x) * t, self.y + (o.y - self.y) * t)
    }
}

/// What the pointer follows while the button is down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Shape {
    /// Press and stay at one point for the duration (a long press).
    Hold(Pt),
    /// Straight segments through the points (two points: a line).
    Polyline(Vec<Pt>),
    /// An axis-aligned elliptical arc (a circle when `rx == ry`). Angles in degrees on screen axes: 0
    /// points right, 90 points down, so a positive sweep turns clockwise as seen on screen.
    Arc {
        c: Pt,
        rx: f64,
        ry: f64,
        start_deg: f64,
        sweep_deg: f64,
    },
    /// Cubic Bezier segments: the start, then (control, control, end) for each segment.
    Bezier(Vec<Pt>),
    /// A smooth curve through every point (centripetal Catmull-Rom).
    Smooth(Vec<Pt>),
}

/// How speed changes along the path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ease {
    /// The same speed from start to end.
    #[default]
    Constant,
    /// Starts and ends slowly (minimum-jerk profile, as a hand moves).
    InOut,
}

impl Ease {
    /// Fraction of the path covered at fraction `t` of the time.
    pub fn at(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Ease::Constant => t,
            Ease::InOut => t * t * t * (10.0 - 15.0 * t + 6.0 * t * t),
        }
    }
}

/// One gesture, ready to send.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GestureSpec {
    pub shape: Shape,
    /// Time from the first move to the last (for `Hold`: how long the button stays down).
    pub duration_ms: u64,
    pub ease: Ease,
    pub rate_hz: u32,
    /// Pause after the press before moving, so the target sees a press, not a jump.
    pub hold_ms: u64,
    /// Pause at the end before the release.
    pub settle_ms: u64,
    pub button: Button,
}

impl GestureSpec {
    pub fn new(shape: Shape, duration_ms: u64) -> Self {
        GestureSpec {
            shape,
            duration_ms,
            ease: Ease::Constant,
            rate_hz: DEFAULT_RATE_HZ,
            hold_ms: 30,
            settle_ms: 30,
            button: Button::Left,
        }
    }

    /// The exact path sampled over time: (time since the first move, point). The first sample is
    /// the start at time zero, the last the end at `duration_ms`, and no gap is longer than one
    /// period of the rate (clamped to 120 to 1000 Hz).
    pub fn samples(&self) -> Vec<(Duration, Pt)> {
        let total = Duration::from_millis(self.duration_ms.min(MAX_DURATION_MS));
        if let Shape::Hold(p) = &self.shape {
            return vec![(Duration::ZERO, *p)];
        }
        let path = Path::of(&self.shape);
        let rate = self.rate_hz.clamp(MIN_RATE_HZ, MAX_RATE_HZ) as f64;
        let n = ((total.as_secs_f64() * rate).ceil() as usize).max(1);
        (0..=n)
            .map(|k| {
                let t = k as f64 / n as f64;
                (total.mul_f64(t), path.at(self.ease.at(t)))
            })
            .collect()
    }

    /// The samples as whole pixels, repeats of the same pixel dropped (each kept sample is a real
    /// move). Arcs pick, of the four pixels around the exact point, the one nearest the curve.
    pub fn pixels(&self) -> Vec<(Duration, Point)> {
        let snap = match &self.shape {
            Shape::Arc { c, rx, ry, .. } => Some((*c, *rx, *ry)),
            _ => None,
        };
        let samples = self.samples();
        let mut out: Vec<(Duration, Point)> = Vec::new();
        for &(at, p) in &samples {
            let px = match snap {
                Some((c, rx, ry)) => snap_to_ellipse(p, c, rx, ry),
                None => Point::new(p.x.round() as i32, p.y.round() as i32),
            };
            if out.last().is_none_or(|(_, q)| *q != px) {
                out.push((at, px));
            }
        }
        // The end is always reached at the end time, even when it repeats the pixel before.
        if let (Some(last), Some(end)) = (out.last_mut(), samples.last()) {
            last.0 = last.0.max(end.0);
        }
        out
    }

    /// Length of the path in pixels.
    pub fn length(&self) -> f64 {
        match &self.shape {
            Shape::Hold(_) => 0.0,
            s => Path::of(s).len,
        }
    }
}

/// Of the four pixels around `p`, the one whose distance from the curve is least (normalised
/// ellipse distance scaled by the smaller radius), ties to the nearest. For a circle one of them is
/// always within half a pixel of the radius: the corners of the unit square around a point on the
/// circle lie on both sides of it, and neighbouring corners differ in distance by at most one.
fn snap_to_ellipse(p: Pt, c: Pt, rx: f64, ry: f64) -> Point {
    let (rx, ry) = (rx.abs().max(1e-9), ry.abs().max(1e-9));
    let err = |x: f64, y: f64| {
        let d = ((x - c.x) / rx).hypot((y - c.y) / ry);
        (d - 1.0).abs() * rx.min(ry)
    };
    let (fx, fy) = (p.x.floor(), p.y.floor());
    let mut best = (f64::MAX, f64::MAX, Point::new(fx as i32, fy as i32));
    for (x, y) in [(fx, fy), (fx + 1.0, fy), (fx, fy + 1.0), (fx + 1.0, fy + 1.0)] {
        let key = (err(x, y), (x - p.x).hypot(y - p.y));
        if key.0 < best.0 - 1e-12 || ((key.0 - best.0).abs() <= 1e-12 && key.1 < best.1) {
            best = (key.0, key.1, Point::new(x as i32, y as i32));
        }
    }
    best.2
}

/// A shape as something to walk by arc length.
struct Path {
    kind: PathKind,
    len: f64,
}

enum PathKind {
    Arc {
        c: Pt,
        rx: f64,
        ry: f64,
        a0: f64,
        sweep: f64,
    },
    /// Points with their cumulative lengths.
    Poly(Vec<Pt>, Vec<f64>),
}

impl Path {
    fn of(s: &Shape) -> Path {
        match s {
            Shape::Hold(p) => Path::poly(vec![*p]),
            Shape::Polyline(v) => Path::poly(v.clone()),
            Shape::Arc {
                c,
                rx,
                ry,
                start_deg,
                sweep_deg,
            } => {
                // Ramanujan's perimeter, scaled to the sweep (exact for a circle).
                let (a, b) = (rx.abs(), ry.abs());
                let h = if a + b > 0.0 { ((a - b) / (a + b)).powi(2) } else { 0.0 };
                let full = std::f64::consts::PI * (a + b) * (1.0 + 3.0 * h / (10.0 + (4.0 - 3.0 * h).sqrt()));
                if (a - b).abs() > 1e-9 {
                    // An ellipse is not uniform in angle: walk a dense polyline instead.
                    let n = ((sweep_deg.abs() / 360.0 * full) as usize).clamp(64, 20_000);
                    let pts = (0..=n)
                        .map(|i| {
                            let ang = (start_deg + sweep_deg * i as f64 / n as f64).to_radians();
                            Pt::new(c.x + a * ang.cos(), c.y + b * ang.sin())
                        })
                        .collect();
                    return Path::poly(pts);
                }
                Path {
                    kind: PathKind::Arc {
                        c: *c,
                        rx: a,
                        ry: b,
                        a0: start_deg.to_radians(),
                        sweep: sweep_deg.to_radians(),
                    },
                    len: full * sweep_deg.abs() / 360.0,
                }
            }
            Shape::Bezier(v) => {
                let mut pts = vec![v.first().copied().unwrap_or_default()];
                for seg in v[1.min(v.len())..].chunks(3) {
                    if let [c1, c2, e] = seg {
                        let s = *pts.last().unwrap_or(&Pt::default());
                        let n = ((s.dist(*c1) + c1.dist(*c2) + c2.dist(*e)) as usize).clamp(16, 4000);
                        for i in 1..=n {
                            let t = i as f64 / n as f64;
                            let (a, b, cc) = (s.lerp(*c1, t), c1.lerp(*c2, t), c2.lerp(*e, t));
                            let (d, e2) = (a.lerp(b, t), b.lerp(cc, t));
                            pts.push(d.lerp(e2, t));
                        }
                    }
                }
                Path::poly(pts)
            }
            Shape::Smooth(v) => Path::poly(catmull_rom(v)),
        }
    }

    fn poly(pts: Vec<Pt>) -> Path {
        let mut cum = Vec::with_capacity(pts.len());
        let mut acc = 0.0;
        for (i, p) in pts.iter().enumerate() {
            if i > 0 {
                acc += pts[i - 1].dist(*p);
            }
            cum.push(acc);
        }
        Path {
            kind: PathKind::Poly(pts, cum),
            len: acc,
        }
    }

    /// The point a fraction `u` of the way along.
    fn at(&self, u: f64) -> Pt {
        let u = u.clamp(0.0, 1.0);
        match &self.kind {
            PathKind::Arc { c, rx, ry, a0, sweep } => {
                let a = a0 + sweep * u;
                Pt::new(c.x + rx * a.cos(), c.y + ry * a.sin())
            }
            PathKind::Poly(pts, cum) => {
                if pts.len() < 2 || self.len <= 0.0 {
                    return pts.first().copied().unwrap_or_default();
                }
                let s = u * self.len;
                let i = cum.partition_point(|&d| d < s).clamp(1, pts.len() - 1);
                let seg = cum[i] - cum[i - 1];
                let t = if seg > 0.0 { (s - cum[i - 1]) / seg } else { 1.0 };
                pts[i - 1].lerp(pts[i], t)
            }
        }
    }
}

/// A dense centripetal Catmull-Rom curve through `v` (ends repeated as their own neighbours).
fn catmull_rom(v: &[Pt]) -> Vec<Pt> {
    if v.len() < 3 {
        return v.to_vec();
    }
    let mut out = vec![v[0]];
    for i in 0..v.len() - 1 {
        let p0 = if i == 0 { v[0] } else { v[i - 1] };
        let (p1, p2) = (v[i], v[i + 1]);
        let p3 = if i + 2 < v.len() { v[i + 2] } else { v[i + 1] };
        let knot = |a: Pt, b: Pt| a.dist(b).sqrt().max(1e-6);
        let (t1, t2, t3) = (knot(p0, p1), knot(p1, p2), knot(p2, p3));
        let (t1, t2, t3) = (t1, t1 + t2, t1 + t2 + t3);
        let n = (p1.dist(p2) as usize).clamp(8, 2000);
        for k in 1..=n {
            let t = t1 + (t2 - t1) * k as f64 / n as f64;
            let mix = |a: Pt, b: Pt, ta: f64, tb: f64| {
                let w = if (tb - ta).abs() < 1e-12 { 0.0 } else { (t - ta) / (tb - ta) };
                a.lerp(b, w)
            };
            let a1 = mix(p0, p1, 0.0, t1);
            let a2 = mix(p1, p2, t1, t2);
            let a3 = mix(p2, p3, t2, t3);
            let b1 = mix(a1, a2, 0.0, t2);
            let b2 = mix(a2, a3, t1, t3);
            out.push(mix(b1, b2, t1, t2));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// The text form

/// A gesture as written in an `act` value, in the caller's coordinates (picture pixels for the
/// engine). `anchor` is the step's `ref` point, used where the text leaves a point out.
#[derive(Clone, Debug, PartialEq)]
pub struct GestureText {
    pub shape: Shape,
    pub duration_ms: u64,
    pub ease: Ease,
    pub rate_hz: u32,
    pub button: Button,
}

/// Default time for a circle or arc. Drawing games reject slow strokes; 700 ms is a quick hand.
pub const CIRCLE_MS: u64 = 700;
/// Default time for lines, paths and curves.
pub const STROKE_MS: u64 = 400;
/// Default press time for `hold`.
pub const HOLD_MS: u64 = 600;
/// A full circle or ellipse goes this many degrees past its start, so it closes.
pub const CLOSE_DEG: f64 = 6.0;

/// The words, for errors and the tool's help.
pub const SYNTAX: &str = "circle [X,Y] rR [rR2] [tMS] [cw|ccw] [fromDEG] [overDEG] | arc [X,Y] rR fromDEG sweepDEG | line [X,Y] X,Y | path X,Y X,Y.. | curve X,Y X,Y.. | bezier X,Y X,Y X,Y X,Y | hold [X,Y] [MS] | X,Y (drag from ref); options tMS ease hzN right";

fn point(s: &str) -> Option<Pt> {
    let (x, y) = s.split_once(',')?;
    Some(Pt::new(x.trim().parse().ok()?, y.trim().parse().ok()?))
}

fn num(s: &str, prefix: &str) -> Option<f64> {
    s.strip_prefix(prefix)?.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Parses the text form. `anchor` stands in for a missing centre or start.
pub fn parse(text: &str, anchor: Option<Pt>) -> Result<GestureText, String> {
    let bad = |why: String| format!("{why}; gesture: {SYNTAX}");
    let words: Vec<String> = text.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
    let Some(first) = words.first() else {
        return Err(bad("empty gesture".into()));
    };
    let kind = if point(first).is_some() { "to" } else { first.as_str() };
    let rest: &[String] = if kind == "to" { &words } else { &words[1..] };
    let mut pts = Vec::new();
    let (mut radii, mut t, mut from, mut sweep, mut over) = (Vec::new(), None, None, None, None);
    let (mut dir, mut ease, mut rate, mut button, mut hold_ms) = (None, Ease::Constant, DEFAULT_RATE_HZ, Button::Left, None);
    for w in rest {
        if let Some(p) = point(w) {
            pts.push(p);
        } else if let Some(v) = num(w, "rx").or_else(|| num(w, "ry")).or_else(|| num(w, "r")) {
            if v <= 0.0 {
                return Err(bad(format!("{w}: a radius is above 0")));
            }
            radii.push(v);
        } else if let Some(v) = num(w, "t") {
            t = Some(v.max(0.0) as u64);
        } else if let Some(v) = num(w, "from") {
            from = Some(v);
        } else if let Some(v) = num(w, "sweep") {
            sweep = Some(v);
        } else if let Some(v) = num(w, "over") {
            over = Some(v.clamp(0.0, 90.0));
        } else if let Some(v) = num(w, "hz") {
            rate = (v as u32).clamp(MIN_RATE_HZ, MAX_RATE_HZ);
        } else if let Some(v) = w
            .strip_suffix("ms")
            .and_then(|n| n.parse::<f64>().ok())
            .or_else(|| w.parse::<f64>().ok())
        {
            hold_ms = Some(v.max(0.0) as u64);
        } else {
            match w.as_str() {
                "cw" => dir = Some(1.0),
                "ccw" => dir = Some(-1.0),
                "ease" | "eased" => ease = Ease::InOut,
                "constant" | "linear" => ease = Ease::Constant,
                "right" => button = Button::Right,
                "left" => button = Button::Left,
                _ => return Err(bad(format!("unexpected {w:?}"))),
            }
        }
    }
    let need_anchor = |what: &str| anchor.ok_or_else(|| bad(format!("{what}: give X,Y or a ref point")));
    let (shape, default_ms) = match kind {
        "circle" | "ellipse" | "arc" => {
            let c = match pts.as_slice() {
                [] => need_anchor(kind)?,
                [c] => *c,
                _ => return Err(bad(format!("{kind}: one centre point"))),
            };
            let (rx, ry) = match radii.as_slice() {
                [r] => (*r, *r),
                [a, b] => (*a, *b),
                _ => return Err(bad(format!("{kind}: a radius rN (or rx and ry)"))),
            };
            let start = from.unwrap_or(0.0);
            let full = kind != "arc";
            let s = if full {
                dir.unwrap_or(1.0) * (360.0 + over.unwrap_or(CLOSE_DEG))
            } else {
                let s = sweep.ok_or_else(|| bad("arc: a sweepDEG".into()))?;
                let s = if s.abs() > 720.0 { s.signum() * 720.0 } else { s };
                match dir {
                    Some(d) => d * s.abs(),
                    None => s,
                }
            };
            (
                Shape::Arc {
                    c,
                    rx,
                    ry,
                    start_deg: start,
                    sweep_deg: s,
                },
                CIRCLE_MS,
            )
        }
        "line" | "path" | "curve" | "bezier" | "to" => {
            let mut v = pts.clone();
            let min = if kind == "bezier" { 4 } else { 2 };
            if v.len() < min || (kind == "line" && v.len() == 1) {
                v.insert(0, need_anchor(kind)?);
            }
            if v.len() < min {
                return Err(bad(format!("{kind}: at least {min} points")));
            }
            if kind == "line" && v.len() != 2 {
                return Err(bad("line: two points (or one, from the ref)".into()));
            }
            if kind == "bezier" && (v.len() - 1) % 3 != 0 {
                return Err(bad("bezier: a start, then three points per segment".into()));
            }
            let shape = match kind {
                "curve" => Shape::Smooth(v),
                "bezier" => Shape::Bezier(v),
                _ => Shape::Polyline(v),
            };
            (shape, STROKE_MS)
        }
        "hold" | "press" => {
            let p = match pts.as_slice() {
                [] => need_anchor(kind)?,
                [p] => *p,
                _ => return Err(bad("hold: one point".into())),
            };
            (Shape::Hold(p), hold_ms.unwrap_or(HOLD_MS))
        }
        other => return Err(bad(format!("unknown gesture {other:?}"))),
    };
    if kind != "hold" && kind != "press" && hold_ms.is_some() {
        return Err(bad("a bare number: write the time as tMS".into()));
    }
    let duration_ms = t.unwrap_or(default_ms).min(MAX_DURATION_MS);
    Ok(GestureText {
        shape,
        duration_ms,
        ease,
        rate_hz: rate,
        button,
    })
}

impl GestureText {
    /// Into screen pixels: `f` maps a point, `kx` and `ky` scale radii (pixels per caller unit).
    pub fn to_spec(&self, f: impl Fn(Pt) -> Pt, kx: f64, ky: f64) -> GestureSpec {
        let shape = match &self.shape {
            Shape::Hold(p) => Shape::Hold(f(*p)),
            Shape::Polyline(v) => Shape::Polyline(v.iter().map(|p| f(*p)).collect()),
            Shape::Bezier(v) => Shape::Bezier(v.iter().map(|p| f(*p)).collect()),
            Shape::Smooth(v) => Shape::Smooth(v.iter().map(|p| f(*p)).collect()),
            Shape::Arc {
                c,
                rx,
                ry,
                start_deg,
                sweep_deg,
            } => Shape::Arc {
                c: f(*c),
                rx: rx * kx,
                ry: ry * ky,
                start_deg: *start_deg,
                sweep_deg: *sweep_deg,
            },
        };
        GestureSpec {
            ease: self.ease,
            rate_hz: self.rate_hz,
            button: self.button,
            ..GestureSpec::new(shape, self.duration_ms)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Measures of a recorded stroke

/// What a test canvas reports for one stroke.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StrokeStats {
    pub points: usize,
    /// Mean distance from the centre.
    pub radius: f64,
    /// 100 * (1 - mean |d - radius| / radius): 100 is a perfect circle about the centre.
    pub roundness: f64,
    /// Total turn about the centre in degrees (signed: positive is clockwise on screen).
    pub turn_deg: f64,
    /// Distance between the first and the last point.
    pub gap: f64,
    /// The stroke went at least once around the centre.
    pub closed: bool,
}

/// Measures a stroke about `centre` (the dot a drawing game shows).
pub fn stroke_stats(pts: &[Pt], centre: Pt) -> StrokeStats {
    if pts.len() < 2 {
        return StrokeStats {
            points: pts.len(),
            ..Default::default()
        };
    }
    let d: Vec<f64> = pts.iter().map(|p| p.dist(centre)).collect();
    let radius = d.iter().sum::<f64>() / d.len() as f64;
    let dev = d.iter().map(|v| (v - radius).abs()).sum::<f64>() / d.len() as f64;
    let mut turn = 0.0;
    for w in pts.windows(2) {
        let a0 = (w[0].y - centre.y).atan2(w[0].x - centre.x);
        let a1 = (w[1].y - centre.y).atan2(w[1].x - centre.x);
        let mut da = a1 - a0;
        while da > std::f64::consts::PI {
            da -= std::f64::consts::TAU;
        }
        while da < -std::f64::consts::PI {
            da += std::f64::consts::TAU;
        }
        turn += da;
    }
    let turn_deg = turn.to_degrees();
    StrokeStats {
        points: pts.len(),
        radius,
        roundness: if radius > 0.0 { 100.0 * (1.0 - dev / radius) } else { 0.0 },
        turn_deg,
        gap: pts[0].dist(pts[pts.len() - 1]),
        closed: turn_deg.abs() >= 359.0,
    }
}

impl StrokeStats {
    /// One line, as the test canvas shows it.
    pub fn line(&self, ms: u64) -> String {
        format!(
            "stroke n={} r={:.1} round={:.2} turn={:.0} gap={:.1} closed={} ms={ms}",
            self.points,
            self.radius,
            self.roundness,
            self.turn_deg,
            self.gap,
            if self.closed { "yes" } else { "no" }
        )
    }
}

/// Reads a `StrokeStats::line` back: (roundness, closed, ms, points).
pub fn parse_stroke_line(s: &str) -> Option<(f64, bool, u64, usize)> {
    let field = |k: &str| s.split_whitespace().find_map(|w| w.strip_prefix(k));
    Some((
        field("round=")?.parse().ok()?,
        field("closed=")? == "yes",
        field("ms=")?.parse().ok()?,
        field("n=")?.parse().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn circle(c: Pt, r: f64, ms: u64, over: f64) -> GestureSpec {
        GestureSpec::new(
            Shape::Arc {
                c,
                rx: r,
                ry: r,
                start_deg: 0.0,
                sweep_deg: 360.0 + over,
            },
            ms,
        )
    }

    #[test]
    fn circle_samples_lie_on_the_circle_and_close() {
        let c = Pt::new(2860.3, 540.7);
        let s = circle(c, 200.0, 700, 0.0);
        let v = s.samples();
        for (_, p) in &v {
            assert!((p.dist(c) - 200.0).abs() < 1e-9);
        }
        // Closure: the last exact point is the first.
        assert!(v[0].1.dist(v.last().unwrap().1) < 1e-9);
        assert!((s.length() - 2.0 * std::f64::consts::PI * 200.0).abs() < 1e-6);
    }

    #[test]
    fn pixel_radius_error_stays_under_half_a_pixel() {
        for (r, cx, cy) in [(200.0, 2860.3, 540.7), (37.5, -1200.25, 10.5), (640.0, 0.0, 0.0), (3.0, 5.5, 5.5)] {
            let c = Pt::new(cx, cy);
            let s = circle(c, r, 900, 0.0);
            let px = s.pixels();
            let worst = px
                .iter()
                .map(|(_, p)| ((p.x as f64 - c.x).hypot(p.y as f64 - c.y) - r).abs())
                .fold(0.0, f64::max);
            assert!(worst <= 0.5 + 1e-9, "r={r}: worst radial error {worst}");
            // Never more than one pixel off the exact point on either axis.
            let exact = s.samples();
            for (at, p) in &px {
                let e = exact.iter().find(|(t, _)| t == at).map(|x| x.1).unwrap();
                assert!((p.x as f64 - e.x).abs() <= 1.0 && (p.y as f64 - e.y).abs() <= 1.0);
            }
            let stats = stroke_stats(&px.iter().map(|(_, p)| Pt::new(p.x as f64, p.y as f64)).collect::<Vec<_>>(), c);
            if r >= 30.0 {
                assert!(stats.roundness > 99.5, "r={r}: {stats:?}");
                assert!(stats.closed, "r={r}: {stats:?}");
            }
        }
        // Plain rounding of a general path: within half a pixel on each axis.
        let s = GestureSpec::new(Shape::Polyline(vec![Pt::new(0.2, 0.7), Pt::new(100.6, 50.1)]), 200);
        let exact = s.samples();
        for (at, p) in s.pixels() {
            let e = exact.iter().find(|(t, _)| *t == at).map(|x| x.1).unwrap();
            assert!((p.x as f64 - e.x).abs() <= 0.5 && (p.y as f64 - e.y).abs() <= 0.5);
        }
    }

    #[test]
    fn overshoot_closes_the_loop() {
        let c = Pt::new(500.0, 500.0);
        let s = circle(c, 150.0, 700, CLOSE_DEG);
        let pts: Vec<Pt> = s.pixels().iter().map(|(_, p)| Pt::new(p.x as f64, p.y as f64)).collect();
        let st = stroke_stats(&pts, c);
        assert!(st.turn_deg > 360.0 && st.turn_deg < 370.0, "{st:?}");
        assert!(st.closed);
        // Counter-clockwise turns the other way.
        let mut ccw = s.clone();
        if let Shape::Arc { sweep_deg, .. } = &mut ccw.shape {
            *sweep_deg = -*sweep_deg;
        }
        let pts: Vec<Pt> = ccw.pixels().iter().map(|(_, p)| Pt::new(p.x as f64, p.y as f64)).collect();
        assert!(stroke_stats(&pts, c).turn_deg < -360.0);
    }

    #[test]
    fn schedule_is_even_and_fast_enough() {
        for hz in [120, 240, 1000] {
            let mut s = circle(Pt::new(0.0, 0.0), 300.0, 700, 0.0);
            s.rate_hz = hz;
            let v = s.samples();
            assert_eq!(v[0].0, Duration::ZERO);
            assert_eq!(v.last().unwrap().0, Duration::from_millis(700));
            let period = Duration::from_secs_f64(1.0 / hz as f64);
            for w in v.windows(2) {
                assert!(w[1].0 > w[0].0);
                assert!(w[1].0 - w[0].0 <= period + Duration::from_micros(1), "{hz} Hz");
            }
            assert!(v.len() as f64 >= 0.7 * hz as f64);
        }
        // Rates below 120 Hz are raised.
        let mut s = circle(Pt::new(0.0, 0.0), 300.0, 1000, 0.0);
        s.rate_hz = 30;
        assert!(s.samples().len() >= 121);
        // Pixel times only grow, and the last pixel is at the end time.
        let px = circle(Pt::new(0.0, 0.0), 3.0, 500, 0.0).pixels();
        assert!(px.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 != w[0].1));
        assert_eq!(px.last().unwrap().0, Duration::from_millis(500));
    }

    #[test]
    fn constant_speed_is_constant_and_eased_is_slow_at_the_ends() {
        let s = GestureSpec::new(
            Shape::Polyline(vec![Pt::new(0.0, 0.0), Pt::new(100.0, 0.0), Pt::new(100.0, 100.0)]),
            1000,
        );
        let v = s.samples();
        let steps: Vec<f64> = v.windows(2).map(|w| w[0].1.dist(w[1].1)).collect();
        let (lo, hi) = steps.iter().fold((f64::MAX, 0.0f64), |a, &d| (a.0.min(d), a.1.max(d)));
        // Only the step across the corner is shorter (it cuts the corner).
        assert!(hi - lo < 0.3, "{lo}..{hi}");
        assert!((v.last().unwrap().1.dist(Pt::new(100.0, 100.0))) < 1e-9);
        let mut e = s.clone();
        e.ease = Ease::InOut;
        let v = e.samples();
        let first = v[0].1.dist(v[1].1);
        let mid = v[v.len() / 2].1.dist(v[v.len() / 2 + 1].1);
        assert!(first < mid / 10.0);
    }

    #[test]
    fn curves_pass_through_their_points() {
        let pts = vec![Pt::new(0.0, 0.0), Pt::new(50.0, 80.0), Pt::new(120.0, 10.0), Pt::new(200.0, 60.0)];
        let s = GestureSpec::new(Shape::Smooth(pts.clone()), 500);
        let dense = Path::of(&s.shape);
        let PathKind::Poly(v, _) = &dense.kind else { panic!() };
        for p in &pts {
            assert!(v.iter().any(|q| q.dist(*p) < 1e-6), "{p:?}");
        }
        let b = GestureSpec::new(
            Shape::Bezier(vec![
                Pt::new(0.0, 0.0),
                Pt::new(0.0, 100.0),
                Pt::new(100.0, 100.0),
                Pt::new(100.0, 0.0),
            ]),
            300,
        );
        let v = b.samples();
        assert!(v.last().unwrap().1.dist(Pt::new(100.0, 0.0)) < 1e-9);
        // The cubic's midpoint is (50, 75).
        let mid = Path::of(&b.shape).at(0.5);
        assert!(mid.dist(Pt::new(50.0, 75.0)) < 1.0, "{mid:?}");
    }

    #[test]
    fn ellipses_snap_to_their_curve() {
        let c = Pt::new(400.0, 300.0);
        let s = GestureSpec::new(
            Shape::Arc {
                c,
                rx: 240.0,
                ry: 120.0,
                start_deg: 0.0,
                sweep_deg: 360.0,
            },
            800,
        );
        for (_, p) in s.pixels() {
            let d = ((p.x as f64 - c.x) / 240.0).hypot((p.y as f64 - c.y) / 120.0);
            assert!(((d - 1.0) * 120.0).abs() <= 0.75, "{p:?}");
        }
    }

    #[test]
    fn the_text_form() {
        let a = Some(Pt::new(10.0, 20.0));
        let g = parse("circle 640,360 r200", None).unwrap();
        assert_eq!(g.duration_ms, CIRCLE_MS);
        assert_eq!(
            g.shape,
            Shape::Arc {
                c: Pt::new(640.0, 360.0),
                rx: 200.0,
                ry: 200.0,
                start_deg: 0.0,
                sweep_deg: 360.0 + CLOSE_DEG
            }
        );
        let g = parse("circle r50 t600 ccw from90 over0", a).unwrap();
        assert_eq!(g.duration_ms, 600);
        assert_eq!(
            g.shape,
            Shape::Arc {
                c: Pt::new(10.0, 20.0),
                rx: 50.0,
                ry: 50.0,
                start_deg: 90.0,
                sweep_deg: -360.0
            }
        );
        let g = parse("ellipse 5,5 r30 r10", None).unwrap();
        assert!(matches!(g.shape, Shape::Arc { rx: 30.0, ry: 10.0, .. }));
        let g = parse("arc 0,0 r10 from180 sweep-90", None).unwrap();
        assert!(matches!(
            g.shape,
            Shape::Arc {
                sweep_deg: -90.0,
                start_deg: 180.0,
                ..
            }
        ));
        assert_eq!(
            parse("line 1,2 3,4", None).unwrap().shape,
            Shape::Polyline(vec![Pt::new(1.0, 2.0), Pt::new(3.0, 4.0)])
        );
        assert_eq!(
            parse("line 3,4", a).unwrap().shape,
            Shape::Polyline(vec![Pt::new(10.0, 20.0), Pt::new(3.0, 4.0)])
        );
        assert_eq!(
            parse("300,40", a).unwrap().shape,
            Shape::Polyline(vec![Pt::new(10.0, 20.0), Pt::new(300.0, 40.0)])
        );
        assert!(matches!(
            parse("path 0,0 5,5 9,0 t250 ease", None).unwrap(),
            GestureText {
                duration_ms: 250,
                ease: Ease::InOut,
                ..
            }
        ));
        assert!(matches!(parse("curve 0,0 5,5 9,0", None).unwrap().shape, Shape::Smooth(_)));
        assert!(matches!(parse("bezier 0,0 0,9 9,9 9,0", None).unwrap().shape, Shape::Bezier(_)));
        let h = parse("hold 800", a).unwrap();
        assert_eq!((h.shape, h.duration_ms), (Shape::Hold(Pt::new(10.0, 20.0)), 800));
        assert_eq!(parse("hold 4,4", None).unwrap().duration_ms, HOLD_MS);
        assert_eq!(parse("Circle 1,1 R5 RIGHT hz500", None).unwrap().button, Button::Right);
        for bad in [
            "",
            "circle",
            "circle 1,1",
            "circle 1,1 r0",
            "arc 1,1 r5",
            "line",
            "bezier 0,0 1,1 2,2",
            "spiral 1,1",
            "circle 1,1 r5 600",
            "hold",
        ] {
            assert!(parse(bad, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn text_maps_to_screen_pixels() {
        // A picture at half scale of a display left of the primary.
        let g = parse("circle 640,360 r200", None).unwrap();
        let s = g.to_spec(|p| Pt::new(-2560.0 + (p.x + 0.5) * 2.0 - 0.5, (p.y + 0.5) * 2.0 - 0.5), 2.0, 2.0);
        let Shape::Arc { c, rx, ry, .. } = s.shape else { panic!() };
        assert_eq!((c, rx, ry), (Pt::new(-1279.5, 720.5), 400.0, 400.0));
    }

    #[test]
    fn stroke_lines_round_trip() {
        let st = stroke_stats(&[Pt::new(1.0, 0.0), Pt::new(0.0, 1.0), Pt::new(-1.0, 0.0)], Pt::new(0.0, 0.0));
        let l = st.line(612);
        assert_eq!(parse_stroke_line(&l), Some((100.0, false, 612, 3)));
        assert!((st.turn_deg - 180.0).abs() < 1e-9);
    }
}
