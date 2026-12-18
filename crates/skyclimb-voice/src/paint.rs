//! A small software canvas for the pop-up: antialiased rounded boxes, circles, strokes and text
//! masks composited into premultiplied BGRA pixels, the layout `UpdateLayeredWindow` takes. The
//! same pixels go into PNG files for the offscreen renders (`skyclimb-voice shots`). No platform
//! calls: text arrives as coverage masks from the caller.

/// Linear colour with alpha, 0..1 each, not premultiplied.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba(pub f32, pub f32, pub f32, pub f32);

impl Rgba {
    pub const fn hex(rgb: u32) -> Rgba {
        Rgba(
            ((rgb >> 16) & 0xff) as f32 / 255.0,
            ((rgb >> 8) & 0xff) as f32 / 255.0,
            (rgb & 0xff) as f32 / 255.0,
            1.0,
        )
    }

    pub fn alpha(self, a: f32) -> Rgba {
        Rgba(self.0, self.1, self.2, self.3 * a)
    }
}

/// Grayscale text coverage (0 background, 255 ink), one byte per pixel.
#[derive(Debug, Clone, Default)]
pub struct TextMask {
    pub w: usize,
    pub h: usize,
    pub cov: Vec<u8>,
}

/// Premultiplied pixels, `0xAARRGGBB` each.
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

#[inline]
fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Signed distance to a rounded box centred at `c` with half extents `half` and corner radius `r`.
pub fn sd_round_box(p: (f32, f32), c: (f32, f32), half: (f32, f32), r: f32) -> f32 {
    let r = r.min(half.0).min(half.1);
    let qx = (p.0 - c.0).abs() - half.0 + r;
    let qy = (p.1 - c.1).abs() - half.1 + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// Distance to the segment a-b.
fn sd_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (pa, ba) = ((p.0 - a.0, p.1 - a.1), (b.0 - a.0, b.1 - a.1));
    let len = ba.0 * ba.0 + ba.1 * ba.1;
    let h = if len > 0.0 {
        ((pa.0 * ba.0 + pa.1 * ba.1) / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((pa.0 - ba.0 * h).powi(2) + (pa.1 - ba.1 * h).powi(2)).sqrt()
}

/// Signed distance to a triangle (negative inside).
fn sd_triangle(p: (f32, f32), v: [(f32, f32); 3]) -> f32 {
    let mut d = f32::MAX;
    let mut inside = true;
    let mut sign = 0.0f32;
    for i in 0..3 {
        let (a, b) = (v[i], v[(i + 1) % 3]);
        d = d.min(sd_segment(p, a, b));
        let cross = (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross.signum() != sign && cross != 0.0 {
            inside = false;
        }
    }
    if inside { -d } else { d }
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, px: vec![0; w * h] }
    }

    #[inline]
    fn over(&mut self, x: usize, y: usize, c: Rgba, a: f32) {
        let a = (a * c.3).clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let p = &mut self.px[y * self.w + x];
        let ch = |v: u32, s: u32| ((v >> s) & 0xff) as f32 / 255.0;
        let k = 1.0 - a;
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let (pa, pr, pg, pb) = (ch(*p, 24), ch(*p, 16), ch(*p, 8), ch(*p, 0));
        *p = (q(a + pa * k) << 24) | (q(c.0 * a + pr * k) << 16) | (q(c.1 * a + pg * k) << 8) | q(c.2 * a + pb * k);
    }

    /// One pixel of glyph coverage, blended in linear light (gamma 1.8) so light text on a dark
    /// fill keeps its weight and dark text on a light fill does not fill in. Dark text gets the
    /// contrast lift DirectWrite uses, so linear blending does not thin it. Coverage 255 is the text
    /// colour exactly; the result stays premultiplied.
    #[inline]
    fn over_text(&mut self, x: usize, y: usize, c: Rgba, cov: u8) {
        let mut a = cov as f32 / 255.0;
        let p = &mut self.px[y * self.w + x];
        let ch = |v: u32, s: u32| ((v >> s) & 0xff) as f32 / 255.0;
        let (pa, pr, pg, pb) = (ch(*p, 24), ch(*p, 16), ch(*p, 8), ch(*p, 0));
        let lum = |r: f32, g: f32, b: f32| 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let under = if pa > 0.0 { lum(pr / pa, pg / pa, pb / pa) } else { 0.0 };
        if lum(c.0, c.1, c.2) < under {
            const E: f32 = 0.6;
            a = a * (1.0 + E) / (1.0 + E * a);
        }
        let a = (a * c.3).clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        const G: f32 = 1.8;
        let lin = |v: f32| v.max(0.0).powf(G);
        let enc = |v: f32| v.max(0.0).powf(1.0 / G);
        let out_a = a + pa * (1.0 - a);
        let mix = |src: f32, dst_pre: f32| {
            let d = if pa > 0.0 { dst_pre / pa } else { 0.0 };
            // Straight colour in linear light, weighted by how much of each layer shows.
            let l = (lin(src) * a + lin(d) * pa * (1.0 - a)) / out_a;
            enc(l) * out_a
        };
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        *p = (q(out_a) << 24) | (q(mix(c.0, pr)) << 16) | (q(mix(c.1, pg)) << 8) | q(mix(c.2, pb));
    }

    /// Runs `f(x, y, centre point)` over the pixels of a box, clipped to the canvas.
    fn each(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, mut f: impl FnMut(&mut Canvas, usize, usize, (f32, f32))) {
        let xa = x0.floor().max(0.0) as usize;
        let ya = y0.floor().max(0.0) as usize;
        let xb = (x1.ceil().max(0.0) as usize).min(self.w);
        let yb = (y1.ceil().max(0.0) as usize).min(self.h);
        for y in ya..yb {
            for x in xa..xb {
                f(self, x, y, (x as f32 + 0.5, y as f32 + 0.5));
            }
        }
    }

    /// A filled rounded box.
    pub fn fill(&mut self, r: Rect, radius: f32, c: Rgba) {
        if c.3 <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let (cx, cy, hx, hy) = (r.x + r.w / 2.0, r.y + r.h / 2.0, r.w / 2.0, r.h / 2.0);
        self.each(r.x - 1.0, r.y - 1.0, r.x + r.w + 1.0, r.y + r.h + 1.0, |cv, x, y, p| {
            cv.over(x, y, c, coverage(sd_round_box(p, (cx, cy), (hx, hy), radius)));
        });
    }

    /// The outline of a rounded box, `width` wide, inside the box edge. `dash` draws it dashed
    /// (dash and gap length in pixels) when the box is a pill (radius = half its height).
    pub fn stroke(&mut self, r: Rect, radius: f32, width: f32, c: Rgba, dash: Option<f32>) {
        if c.3 <= 0.0 {
            return;
        }
        let (cx, cy, hx, hy) = (r.x + r.w / 2.0, r.y + r.h / 2.0, r.w / 2.0, r.h / 2.0);
        let inset = width / 2.0;
        self.each(r.x - 1.0, r.y - 1.0, r.x + r.w + 1.0, r.y + r.h + 1.0, |cv, x, y, p| {
            let d = sd_round_box(p, (cx, cy), (hx - inset, hy - inset), (radius - inset).max(0.0));
            let mut a = coverage(d.abs() - width / 2.0);
            if a > 0.0
                && let Some(len) = dash
            {
                // Distance along the outline, measured on the straight runs and around the caps.
                let rr = (radius - inset).max(0.1);
                let left = r.x + radius;
                let right = r.x + r.w - radius;
                let t = if p.0 < left {
                    let ang = (p.1 - cy).atan2(p.0 - left);
                    rr * ang.abs()
                } else if p.0 > right {
                    let ang = (p.1 - cy).atan2(p.0 - right);
                    (right - left) + rr * (std::f32::consts::PI - ang.abs())
                } else {
                    p.0 - left
                };
                let phase = (t / len).rem_euclid(2.0);
                a *= (1.0 - smoothstep(0.85, 1.0, phase)) * smoothstep(0.0, 0.15, phase).max(if phase < 1.0 { 1.0 } else { 0.0 });
                if phase >= 1.0 {
                    a = 0.0;
                }
            }
            cv.over(x, y, c, a);
        });
    }

    /// A soft shadow under a rounded box: offset down by `dy`, `blur` wide, at most `alpha` dark.
    pub fn shadow(&mut self, r: Rect, radius: f32, blur: f32, dy: f32, alpha: f32) {
        let (cx, cy, hx, hy) = (r.x + r.w / 2.0, r.y + r.h / 2.0 + dy, r.w / 2.0, r.h / 2.0);
        let black = Rgba(0.0, 0.0, 0.0, 1.0);
        self.each(
            r.x - blur,
            r.y + dy - blur,
            r.x + r.w + blur,
            r.y + r.h + dy + blur,
            |cv, x, y, p| {
                let d = sd_round_box(p, (cx, cy), (hx, hy), radius);
                let a = alpha * (1.0 - smoothstep(-blur * 0.5, blur, d));
                cv.over(x, y, black, a);
            },
        );
    }

    pub fn circle(&mut self, c: (f32, f32), radius: f32, col: Rgba) {
        self.each(
            c.0 - radius - 1.0,
            c.1 - radius - 1.0,
            c.0 + radius + 1.0,
            c.1 + radius + 1.0,
            |cv, x, y, p| {
                let d = ((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)).sqrt() - radius;
                cv.over(x, y, col, coverage(d));
            },
        );
    }

    pub fn ring(&mut self, c: (f32, f32), radius: f32, width: f32, col: Rgba) {
        self.each(
            c.0 - radius - width,
            c.1 - radius - width,
            c.0 + radius + width,
            c.1 + radius + width,
            |cv, x, y, p| {
                let d = ((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)).sqrt() - radius;
                cv.over(x, y, col, coverage(d.abs() - width / 2.0));
            },
        );
    }

    /// A line with round ends.
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, col: Rgba) {
        let pad = width + 1.0;
        self.each(
            a.0.min(b.0) - pad,
            a.1.min(b.1) - pad,
            a.0.max(b.0) + pad,
            a.1.max(b.1) + pad,
            |cv, x, y, p| {
                cv.over(x, y, col, coverage(sd_segment(p, a, b) - width / 2.0));
            },
        );
    }

    /// An arc around `c` from angle `a0` to `a1` (radians, clockwise from +x on screen), round ends.
    pub fn arc(&mut self, c: (f32, f32), radius: f32, a0: f32, a1: f32, width: f32, col: Rgba) {
        let pad = radius + width + 1.0;
        let ends = [
            (c.0 + radius * a0.cos(), c.1 + radius * a0.sin()),
            (c.0 + radius * a1.cos(), c.1 + radius * a1.sin()),
        ];
        self.each(c.0 - pad, c.1 - pad, c.0 + pad, c.1 + pad, |cv, x, y, p| {
            let ang = (p.1 - c.1).atan2(p.0 - c.0);
            let ang = if ang < a0 { ang + std::f32::consts::TAU } else { ang };
            let d = if ang >= a0 && ang <= a1 {
                (((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)).sqrt() - radius).abs()
            } else {
                ends.iter()
                    .map(|e| ((p.0 - e.0).powi(2) + (p.1 - e.1).powi(2)).sqrt())
                    .fold(f32::MAX, f32::min)
            };
            cv.over(x, y, col, coverage(d - width / 2.0));
        });
    }

    pub fn triangle(&mut self, v: [(f32, f32); 3], col: Rgba) {
        let (x0, x1) = (
            v.iter().map(|p| p.0).fold(f32::MAX, f32::min),
            v.iter().map(|p| p.0).fold(f32::MIN, f32::max),
        );
        let (y0, y1) = (
            v.iter().map(|p| p.1).fold(f32::MAX, f32::min),
            v.iter().map(|p| p.1).fold(f32::MIN, f32::max),
        );
        self.each(x0 - 1.0, y0 - 1.0, x1 + 1.0, y1 + 1.0, |cv, x, y, p| {
            cv.over(x, y, col, coverage(sd_triangle(p, v)));
        });
    }

    /// Draws a text mask with its top left at (x, y), clipped to `clip` (x0, x1) horizontally.
    pub fn text(&mut self, m: &TextMask, x: f32, y: f32, col: Rgba, clip: Option<(f32, f32)>) {
        let (x, y) = (x.round() as i64, y.round() as i64);
        let (cx0, cx1) = clip.map_or((0, self.w as i64), |(a, b)| (a.floor() as i64, b.ceil() as i64));
        for my in 0..m.h {
            let py = y + my as i64;
            if py < 0 || py >= self.h as i64 {
                continue;
            }
            for mx in 0..m.w {
                let px = x + mx as i64;
                if px < 0 || px >= self.w as i64 || px < cx0 || px >= cx1 {
                    continue;
                }
                let c = m.cov[my * m.w + mx];
                if c > 0 {
                    self.over_text(px as usize, py as usize, col, c);
                }
            }
        }
    }

    /// The pixels over an opaque background colour, as RGB bytes (offscreen renders).
    pub fn flatten_rgb(&self, bg: Rgba) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.w * self.h * 3);
        for &p in &self.px {
            let a = ((p >> 24) & 0xff) as f32 / 255.0;
            let k = 1.0 - a;
            for (s, b) in [(16, bg.0), (8, bg.1), (0, bg.2)] {
                let v = ((p >> s) & 0xff) as f32 / 255.0 + b * k;
                out.push((v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            }
        }
        out
    }
}

/// A box in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(self.x + d, self.y + d, (self.w - 2.0 * d).max(0.0), (self.h - 2.0 * d).max(0.0))
    }
    pub fn moved(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
    /// The box grown by `d` on every side.
    pub fn outset(&self, d: f32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
    /// The smallest box holding both.
    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }
    #[cfg(test)]
    pub fn overlaps(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    !data.iter().fold(!0u32, |c, &b| table[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8))
}

/// An 8-bit RGB PNG with stored deflate blocks (no compression, no dependencies).
pub fn png(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(h * (w * 3 + 1));
    for row in rgb.chunks(w * 3).take(h) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push((i + 1 == blocks.len()) as u8);
        z.extend_from_slice(&(b.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let chunk = |out: &mut Vec<u8>, kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_is_opaque_inside_and_clear_outside() {
        let mut c = Canvas::new(40, 20);
        c.fill(Rect::new(2.0, 2.0, 36.0, 16.0), 8.0, Rgba::hex(0x336699));
        assert_eq!(c.px[10 * 40 + 20] >> 24, 255);
        assert_eq!(c.px[0], 0);
        // Premultiplied: no channel above alpha.
        for p in &c.px {
            let a = p >> 24;
            assert!((p >> 16) & 0xff <= a && (p >> 8) & 0xff <= a && p & 0xff <= a);
        }
    }

    #[test]
    fn png_has_signature_and_end() {
        let p = png(2, 2, &[0; 12]);
        assert_eq!(&p[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&p[p.len() - 8..p.len() - 4], b"IEND");
    }

    #[test]
    fn dashed_stroke_leaves_gaps() {
        let mut solid = Canvas::new(120, 30);
        solid.stroke(Rect::new(1.0, 1.0, 118.0, 28.0), 14.0, 1.5, Rgba::hex(0xffffff), None);
        let mut dashed = Canvas::new(120, 30);
        dashed.stroke(Rect::new(1.0, 1.0, 118.0, 28.0), 14.0, 1.5, Rgba::hex(0xffffff), Some(4.0));
        let ink = |c: &Canvas| c.px.iter().map(|p| (p >> 24) as u64).sum::<u64>();
        assert!(ink(&dashed) < ink(&solid) * 3 / 4 && ink(&dashed) > ink(&solid) / 4);
    }
}
