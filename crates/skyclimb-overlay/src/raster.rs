//! Draws the pointer, click ring, label and target outline into premultiplied BGRA pixels.
//!
//! Shapes are signed distance fields sampled once per pixel, which gives clean antialiased edges at any
//! DPI scale without image assets. Sprites are small (a few hundred pixels across), so redrawing one is
//! cheap enough to do every frame while the click ring plays.

/// Grayscale text coverage produced by the platform text renderer (0 = background, 255 = ink).
#[derive(Debug, Clone)]
pub struct TextMask {
    pub w: usize,
    pub h: usize,
    pub cov: Vec<u8>,
}

/// Opacity for each coverage value of text drawn in `color`, the way DirectWrite blends grayscale text:
/// coverage is the share of the pixel the glyph covers in linear light, and blending it straight into
/// sRGB pixels makes dark text look thin and light text look heavy and blurred. This applies the
/// same contrast lift and gamma 1.8 alpha correction Direct2D uses, which depend only on the text
/// colour, so they hold over an opaque fill and over transparency alike. 0 maps to 0 and 255 to 1.
pub fn text_alpha(color: Rgb) -> [f32; 256] {
    // Direct2D's gamma ratios for gamma 1.8, and its default grayscale enhanced contrast.
    const RATIOS: [f32; 4] = [0.1469 / 4.0, -0.8911 / 4.0, 1.4644 / 4.0, -0.3234 / 4.0];
    const CONTRAST: f32 = 1.0;
    let lightness = color.0 * 0.30 + color.1 * 0.59 + color.2 * 0.11;
    // Less contrast lift for light text on dark, which would otherwise bloom.
    let k = CONTRAST * (4.0 * (0.75 - lightness)).clamp(0.0, 1.0);
    let f = color.0 * 0.25 + color.1 * 0.5 + color.2 * 0.25;
    let mut out = [0.0f32; 256];
    for (i, o) in out.iter_mut().enumerate() {
        let a = i as f32 / 255.0;
        let a = a * (k + 1.0) / (a * k + 1.0);
        let g = &RATIOS;
        *o = (a + a * (1.0 - a) * ((g[0] * f + g[1]) * a + (g[2] * f + g[3]))).clamp(0.0, 1.0);
    }
    out
}

#[derive(Debug, Clone, Copy)]
pub struct Rgb(pub f32, pub f32, pub f32);

impl Rgb {
    pub fn from_u32(rgb: u32) -> Rgb {
        Rgb(
            ((rgb >> 16) & 0xff) as f32 / 255.0,
            ((rgb >> 8) & 0xff) as f32 / 255.0,
            (rgb & 0xff) as f32 / 255.0,
        )
    }
}

const WHITE: Rgb = Rgb(1.0, 1.0, 1.0);
const INK: Rgb = Rgb(0.0, 0.0, 0.0);
const LABEL_BG: Rgb = Rgb(0.086, 0.09, 0.1);

/// The pointer: an arrowhead pointing up and to the left, tip at the origin, in logical (96 dpi) pixels.
/// It is a symmetric dart rather than the system arrow, so the two pointers are never confused.
const ARROW: [(f32, f32); 4] = [(0.0, 0.0), (18.0, 7.0), (9.5, 9.5), (7.0, 18.0)];

/// Premultiplied RGBA accumulator, composited back to front with the "over" operator.
struct Canvas {
    px: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Canvas {
        Canvas { px: vec![[0.0; 4]; w * h] }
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

    /// Pixels as `0xAARRGGBB` with premultiplied colour, the layout `UpdateLayeredWindow` expects.
    fn into_bgra(self) -> Vec<u32> {
        self.px
            .into_iter()
            .map(|[r, g, b, a]| {
                let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                (q(a) << 24) | (q(r) << 16) | (q(g) << 8) | q(b)
            })
            .collect()
    }
}

#[inline]
fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Signed distance to a closed polygon (negative inside).
pub(crate) fn sd_polygon(p: (f32, f32), v: &[(f32, f32)]) -> f32 {
    let n = v.len();
    let dot = |a: (f32, f32), b: (f32, f32)| a.0 * b.0 + a.1 * b.1;
    let sub = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0, a.1 - b.1);
    let mut d = dot(sub(p, v[0]), sub(p, v[0]));
    let mut s = 1.0;
    let mut j = n - 1;
    for i in 0..n {
        let e = sub(v[j], v[i]);
        let w = sub(p, v[i]);
        let t = (dot(w, e) / dot(e, e)).clamp(0.0, 1.0);
        let b = (w.0 - e.0 * t, w.1 - e.1 * t);
        d = d.min(dot(b, b));
        let c1 = p.1 >= v[i].1;
        let c2 = p.1 < v[j].1;
        let c3 = e.0 * w.1 > e.1 * w.0;
        if (c1 && c2 && c3) || (!c1 && !c2 && !c3) {
            s = -s;
        }
        j = i;
    }
    s * d.sqrt()
}

/// Signed distance to a rounded box centred at `c` with half extents `half` and corner radius `r`.
pub(crate) fn sd_round_box(p: (f32, f32), c: (f32, f32), half: (f32, f32), r: f32) -> f32 {
    let qx = (p.0 - c.0).abs() - half.0 + r;
    let qy = (p.1 - c.1).abs() - half.1 + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// Where things sit inside the pointer sprite, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerLayout {
    pub w: usize,
    pub h: usize,
    /// Pointer tip inside the sprite. The window is placed so this lands on the target point.
    pub anchor: (i32, i32),
    label_box: Option<(f32, f32, f32, f32)>,
    label_text_at: (f32, f32),
}

pub fn pointer_layout(scale: f32, label: Option<(usize, usize)>) -> PointerLayout {
    let s = scale;
    let ring_max = 22.0 * s;
    let margin = (ring_max + 3.0 * s).ceil();
    let mut right = margin + (ring_max + 3.0 * s).max(25.0 * s);
    let mut bottom = right;
    let mut label_box = None;
    let mut label_text_at = (0.0, 0.0);
    if let Some((tw, th)) = label {
        let (pad_x, pad_y) = ((8.0 * s).round(), (3.0 * s).round());
        let x = margin + (15.0 * s).round();
        let y = margin + (20.0 * s).round();
        let bw = tw as f32 + 2.0 * pad_x;
        let bh = th as f32 + 2.0 * pad_y;
        label_box = Some((x, y, bw, bh));
        label_text_at = (x + pad_x, y + pad_y);
        right = right.max(x + bw + 3.0 * s);
        bottom = bottom.max(y + bh + 3.0 * s);
    }
    PointerLayout {
        w: right.ceil() as usize,
        h: bottom.ceil() as usize,
        anchor: (margin as i32, margin as i32),
        label_box,
        label_text_at,
    }
}

pub struct PointerStyle {
    pub accent: Rgb,
}

/// Draw the pointer sprite. `pulse` is the click ring progress in 0..1, if a click is showing.
pub fn render_pointer(l: &PointerLayout, style: &PointerStyle, scale: f32, label: Option<&TextMask>, pulse: Option<f32>) -> Vec<u32> {
    let s = scale;
    let mut cv = Canvas::new(l.w, l.h);
    let (ax, ay) = (l.anchor.0 as f32, l.anchor.1 as f32);

    // A short press: the arrow shrinks a little and springs back while the ring expands.
    let press = pulse.map_or(1.0, |p| 1.0 - 0.12 * (p * std::f32::consts::PI).sin());
    let k = s * press;
    let round = 0.8 * k;
    let outline = 1.7 * k;
    let shadow_off = 1.3 * s;

    let ring = pulse.map(|p| {
        let e = 1.0 - (1.0 - p).powi(3);
        let radius = (5.0 + 17.0 * e) * s;
        let width = (2.6 - 1.2 * p) * s;
        let alpha = 0.9 * (1.0 - p).powf(1.4);
        (radius, width, alpha, 0.22 * (1.0 - p).powi(2))
    });

    for y in 0..l.h {
        for x in 0..l.w {
            let i = y * l.w + x;
            let p = (x as f32 + 0.5 - ax, y as f32 + 0.5 - ay);

            if let Some((radius, width, alpha, disc)) = ring {
                let r = (p.0 * p.0 + p.1 * p.1).sqrt();
                cv.over(i, style.accent, disc * coverage(r - radius));
                cv.over(i, style.accent, alpha * coverage((r - radius).abs() - width * 0.5));
            }

            // Only evaluate the arrow near it; it fits in a 25 logical px square from the tip.
            if p.0 > -6.0 * s && p.1 > -6.0 * s && p.0 < 26.0 * s && p.1 < 26.0 * s {
                let d = sd_polygon((p.0 / k, p.1 / k), &ARROW) * k - round;
                let ds = sd_polygon((p.0 / k, (p.1 - shadow_off) / k), &ARROW) * k - round - outline;
                cv.over(i, INK, 0.3 * (1.0 - smoothstep(-s, 3.0 * s, ds)));
                cv.over(i, WHITE, coverage(d - outline));
                cv.over(i, style.accent, coverage(d));
            }

            if let Some((bx, by, bw, bh)) = l.label_box {
                let pp = (x as f32 + 0.5, y as f32 + 0.5);
                let c = (bx + bw * 0.5, by + bh * 0.5);
                let d = sd_round_box(pp, c, (bw * 0.5, bh * 0.5), 4.0 * s);
                let dsh = sd_round_box((pp.0, pp.1 - shadow_off), c, (bw * 0.5, bh * 0.5), 4.0 * s);
                cv.over(i, INK, 0.25 * (1.0 - smoothstep(-s, 3.0 * s, dsh)));
                cv.over(i, LABEL_BG, coverage(d));
                cv.over(i, WHITE, 0.16 * coverage(d.abs() - 0.5 * s));
            }
        }
    }

    if let (Some(m), Some(_)) = (label, l.label_box) {
        let (tx, ty) = (l.label_text_at.0 as usize, l.label_text_at.1 as usize);
        let lut = text_alpha(WHITE);
        for my in 0..m.h {
            let y = ty + my;
            if y >= l.h {
                break;
            }
            for mx in 0..m.w {
                let x = tx + mx;
                if x >= l.w {
                    break;
                }
                let c = m.cov[my * m.w + mx];
                if c > 0 {
                    cv.over(y * l.w + x, WHITE, lut[c as usize]);
                }
            }
        }
    }
    cv.into_bgra()
}

/// Geometry of a target outline drawn around a screen rect of size `w` x `h` physical pixels.
#[derive(Debug, Clone, Copy)]
pub struct OutlineGeom {
    pub w: f32,
    pub h: f32,
    pub scale: f32,
}

impl OutlineGeom {
    fn inflate(&self) -> f32 {
        3.0 * self.scale
    }
    fn radius(&self) -> f32 {
        6.0 * self.scale
    }
    /// How far the drawing reaches outside the rect.
    pub fn pad(&self) -> i32 {
        (self.inflate() + 9.0 * self.scale).ceil() as i32
    }
    /// Thickness of one edge strip measured from the outer edge inwards.
    pub fn band(&self) -> i32 {
        2 * self.pad() + self.radius().ceil() as i32 + 1
    }
}

/// Draw the part of the outline that falls inside `region` (x, y, w, h in rect-local pixels, origin at the
/// rect's top left). The outline is split into edge strips so a large rect never needs a full-size bitmap.
pub fn render_outline(g: &OutlineGeom, accent: Rgb, region: (i32, i32, usize, usize)) -> Vec<u32> {
    let (rx, ry, rw, rh) = region;
    let mut cv = Canvas::new(rw, rh);
    let s = g.scale;
    let infl = g.inflate();
    let c = (g.w * 0.5, g.h * 0.5);
    let half = (g.w * 0.5 + infl, g.h * 0.5 + infl);
    let glow = 8.0 * s;
    for y in 0..rh {
        for x in 0..rw {
            let p = (rx as f32 + x as f32 + 0.5, ry as f32 + y as f32 + 0.5);
            let d = sd_round_box(p, c, half, g.radius());
            let i = y * rw + x;
            if d > 0.0 && d < glow {
                let t = 1.0 - d / glow;
                cv.over(i, accent, 0.22 * t * t);
            }
            cv.over(i, WHITE, 0.7 * coverage(d.abs() - 1.9 * s));
            cv.over(i, accent, coverage(d.abs() - 1.1 * s));
        }
    }
    cv.into_bgra()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_tip_is_inside_and_far_point_outside() {
        assert!(sd_polygon((5.0, 5.0), &ARROW) < 0.0);
        assert!(sd_polygon((15.0, 15.0), &ARROW) > 0.0);
        assert!(sd_polygon((-3.0, -3.0), &ARROW) > 0.0);
    }

    #[test]
    fn pointer_sprite_has_opaque_body_and_clear_corners() {
        let l = pointer_layout(1.0, None);
        let px = render_pointer(
            &l,
            &PointerStyle {
                accent: Rgb::from_u32(0xF2542D),
            },
            1.0,
            None,
            None,
        );
        assert_eq!(px.len(), l.w * l.h);
        let at = |x: i32, y: i32| px[(y as usize) * l.w + x as usize];
        let body = at(l.anchor.0 + 6, l.anchor.1 + 6);
        assert_eq!(body >> 24, 255);
        assert_eq!(at(0, 0), 0);
    }

    #[test]
    fn layout_grows_with_label_and_scale() {
        let a = pointer_layout(1.0, None);
        let b = pointer_layout(1.0, Some((120, 16)));
        let c = pointer_layout(2.0, Some((240, 32)));
        assert!(b.w > a.w && b.h >= a.h);
        assert!(c.w > b.w && c.anchor.0 > b.anchor.0);
    }

    #[test]
    fn premultiplied_colour_never_exceeds_alpha() {
        let l = pointer_layout(1.5, Some((50, 12)));
        let m = TextMask {
            w: 50,
            h: 12,
            cov: vec![200; 600],
        };
        let px = render_pointer(
            &l,
            &PointerStyle {
                accent: Rgb::from_u32(0xF2542D),
            },
            1.5,
            Some(&m),
            Some(0.4),
        );
        for p in px {
            let a = p >> 24;
            assert!((p >> 16) & 0xff <= a && (p >> 8) & 0xff <= a && p & 0xff <= a);
        }
    }
}
