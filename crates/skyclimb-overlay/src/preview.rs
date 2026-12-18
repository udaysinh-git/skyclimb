//! Headless rendering: draw annotations into an in-memory picture through the same code the overlay
//! windows use, for tests and for checking the look without touching the screen.

use std::io::Write;
use std::path::Path;

use crate::annots::{self, APPEAR_MS, DRAW_MS};
use crate::draw::{self, IRect, Op};
use crate::raster::{self, PointerStyle, Rgb};
use crate::scene::{self, Look, TextSource};
use crate::sys::MonitorInfo;
use crate::text::GdiText;
use crate::{Color, Rect, Shape};

/// An opaque RGB picture of a screen region, to draw fake UI and annotations on.
pub struct Board {
    region: IRect,
    rgb: Vec<[f32; 3]>,
    text: GdiText,
    accent: u32,
    tok: crate::tokens::Tokens,
    /// Text boxes drawn so far, which later labels and callouts keep clear of.
    boxes: Vec<IRect>,
}

fn rgb(c: u32) -> [f32; 3] {
    let Rgb(r, g, b) = Rgb::from_u32(c);
    [r, g, b]
}

impl Board {
    /// A board covering `region` (screen pixels) filled with `bg` (`0xRRGGBB`).
    pub fn new(region: Rect, bg: u32, accent: u32) -> Board {
        let region = IRect::new(region.left, region.top, region.right, region.bottom);
        Board {
            rgb: vec![rgb(bg); (region.w() * region.h()) as usize],
            region,
            text: GdiText::default(),
            accent,
            tok: crate::tokens::Tokens::standard(accent),
            boxes: Vec::new(),
        }
    }

    /// Draw guide shapes with these tokens (reduced motion, high contrast).
    pub fn set_tokens(&mut self, tok: crate::tokens::Tokens) {
        self.tok = tok;
    }

    /// Forget the text boxes placed so far.
    pub fn reset_boxes(&mut self) {
        self.boxes.clear();
    }

    pub fn width(&self) -> usize {
        self.region.w() as usize
    }

    pub fn height(&self) -> usize {
        self.region.h() as usize
    }

    /// Composite premultiplied pixels over the board.
    fn over(&mut self, cv: &draw::Canvas) {
        let r = cv.region().intersect(&self.region);
        for y in r.t..r.b {
            for x in r.l..r.r {
                let [pr, pg, pb, pa] = cv.rgba_at(x, y);
                if pa <= 0.0 {
                    continue;
                }
                let i = ((y - self.region.t) * self.region.w() + (x - self.region.l)) as usize;
                let d = &mut self.rgb[i];
                d[0] = pr + d[0] * (1.0 - pa);
                d[1] = pg + d[1] * (1.0 - pa);
                d[2] = pb + d[2] * (1.0 - pa);
            }
        }
    }

    /// A flat rounded box, for fake controls.
    pub fn fill(&mut self, r: Rect, color: u32, radius: f32) {
        let op = Op::Fill {
            l: r.left as f32,
            t: r.top as f32,
            r: r.right as f32,
            b: r.bottom as f32,
            radius,
            color: Rgb::from_u32(color),
            alpha: 1.0,
        };
        let cv = draw::render(std::slice::from_ref(&op), self.region);
        self.over(&cv);
    }

    /// Plain text with its top left at (x, y), for fake control captions.
    pub fn caption(&mut self, s: &str, x: i32, y: i32, px: f32, color: u32) {
        if let Some(mask) = self.text.text(s, px, false, 4000.0, 1) {
            let op = Op::Text {
                x,
                y,
                mask,
                color: Rgb::from_u32(color),
                alpha: 1.0,
            };
            let cv = draw::render(std::slice::from_ref(&op), self.region);
            self.over(&cv);
        }
    }

    /// Like [`Board::fill`], drawn through a canvas the size of the box only: fast for many small boxes.
    pub fn paint_box(&mut self, r: Rect, color: u32, radius: f32) {
        let reg = IRect::new(r.left - 1, r.top - 1, r.right + 1, r.bottom + 1).intersect(&self.region);
        if reg.is_empty() {
            return;
        }
        let op = Op::Fill {
            l: r.left as f32,
            t: r.top as f32,
            r: r.right as f32,
            b: r.bottom as f32,
            radius,
            color: Rgb::from_u32(color),
            alpha: 1.0,
        };
        let cv = draw::render(std::slice::from_ref(&op), reg);
        self.over(&cv);
    }

    /// Like [`Board::caption`], drawn through a canvas the size of the text only. Returns its width.
    pub fn paint_text(&mut self, s: &str, x: i32, y: i32, px: f32, color: u32, bold: bool) -> i32 {
        let Some(mask) = self.text.text(s, px, bold, 4000.0, 1) else {
            return 0;
        };
        let w = mask.w as i32;
        let reg = IRect::new(x, y, x + w, y + mask.h as i32).intersect(&self.region);
        if reg.is_empty() {
            return w;
        }
        let op = Op::Text {
            x,
            y,
            mask,
            color: Rgb::from_u32(color),
            alpha: 1.0,
        };
        let cv = draw::render(std::slice::from_ref(&op), reg);
        self.over(&cv);
        w
    }

    /// Draw `shape` as it looks `t_ms` after it was created (draw-on and fade-in included). Returns the
    /// windows the overlay would use for it.
    pub fn annotate(&mut self, shape: &Shape, color: Color, mons: &[MonitorInfo], t_ms: f64) -> Vec<Rect> {
        self.annotate_scene(shape, color, mons, t_ms).0
    }

    /// Draw ops (button pictures) over the board at opacity `alpha`.
    #[cfg(test)]
    pub(crate) fn paint_ops(&mut self, ops: &[Op], alpha: f32) {
        let mut cv = draw::render(ops, self.region);
        if alpha < 1.0 {
            cv.scale_alpha(alpha);
        }
        self.over(&cv);
    }

    /// The text renderer the board draws with.
    #[cfg(test)]
    pub(crate) fn text_source(&mut self) -> &mut GdiText {
        &mut self.text
    }

    /// [`Board::annotate`], also returning the scene that was drawn.
    pub(crate) fn annotate_scene(&mut self, shape: &Shape, color: Color, mons: &[MonitorInfo], t_ms: f64) -> (Vec<Rect>, scene::Scene) {
        let (c, ink) = annots::palette(color, self.accent);
        let c = if color == Color::Accent { self.tok.accent } else { c };
        let draw_p = if matches!(
            shape,
            Shape::Circle { .. } | Shape::Arrow { .. } | Shape::ArrowTo { .. } | Shape::Stroke { .. } | Shape::Line { .. }
        ) {
            crate::anim::ease_out(t_ms / DRAW_MS) as f32
        } else {
            1.0
        };
        let look = Look {
            draw: draw_p,
            tok: self.tok,
            age: t_ms as f32,
            ..Look::still(c, ink)
        };
        let avoid = if shape.is_text_box() { self.boxes.clone() } else { Vec::new() };
        let sc = scene::build_avoiding(shape, &look, mons, &mut self.text, &avoid);
        if shape.is_text_box()
            && let Some(b) = sc.facts.text_box
        {
            self.boxes.push(b);
        }
        let appear = if crate::hints_draw::owns(shape) {
            crate::hints_draw::APPEAR_MS
        } else {
            APPEAR_MS
        };
        let fade = crate::anim::ease_in_out(t_ms / appear) as f32;
        let mut cv = draw::render(&sc.ops, self.region);
        if fade < 1.0 {
            cv.scale_alpha(fade);
        }
        self.over(&cv);
        let screen = mons
            .iter()
            .map(|m| IRect::new(m.rect.left, m.rect.top, m.rect.right, m.rect.bottom))
            .reduce(|a, b| a.union(&b))
            .unwrap_or(self.region);
        let windows = if crate::hints_draw::owns(shape) {
            crate::hints_draw::windows(shape, &sc.ops, screen)
        } else {
            draw::layout(&sc.ops, screen)
        };
        let rects = windows
            .into_iter()
            .map(|r| Rect {
                left: r.l,
                top: r.t,
                right: r.r,
                bottom: r.b,
            })
            .collect();
        (rects, sc)
    }

    /// The agent pointer sprite with its tip at (x, y), as the overlay draws it.
    pub fn pointer(&mut self, x: i32, y: i32, label: Option<&str>, scale: f32) {
        let mask = label.and_then(|l| crate::sys::text_mask(l, (12.5 * scale).round() as i32));
        let layout = raster::pointer_layout(scale, mask.as_ref().map(|m| (m.w, m.h)));
        let px = raster::render_pointer(
            &layout,
            &PointerStyle {
                accent: Rgb::from_u32(self.accent),
            },
            scale,
            mask.as_ref(),
            None,
        );
        let (ox, oy) = (x - layout.anchor.0, y - layout.anchor.1);
        for (i, p) in px.iter().enumerate() {
            let a = (p >> 24) as f32 / 255.0;
            if a <= 0.0 {
                continue;
            }
            let (sx, sy) = (ox + (i % layout.w) as i32, oy + (i / layout.w) as i32);
            if sx < self.region.l || sy < self.region.t || sx >= self.region.r || sy >= self.region.b {
                continue;
            }
            let k = ((sy - self.region.t) * self.region.w() + (sx - self.region.l)) as usize;
            let d = &mut self.rgb[k];
            let ch = |s: u32| ((p >> s) & 0xff) as f32 / 255.0;
            d[0] = ch(16) + d[0] * (1.0 - a);
            d[1] = ch(8) + d[1] * (1.0 - a);
            d[2] = ch(0) + d[2] * (1.0 - a);
        }
    }

    /// RGB bytes, row by row.
    pub fn bytes(&self) -> Vec<u8> {
        self.rgb
            .iter()
            .flat_map(|p| p.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8))
            .collect()
    }

    pub fn save_png(&self, path: &Path) -> std::io::Result<()> {
        write_png(path, self.width(), self.height(), &self.bytes())
    }
}

/// What the overlay thread spends to put one annotation's first frame together, measured without a
/// screen: building the scene, choosing its windows, and rendering each window's pixels in the form
/// `UpdateLayeredWindow` takes. Presenting the windows is not included.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameCost {
    pub build_us: u64,
    pub layout_us: u64,
    pub render_us: u64,
    pub windows: usize,
    /// Pixels across all windows (4 bytes each while shown).
    pub pixels: u64,
}

/// Measure [`FrameCost`] for `shape` drawn with GDI text, as the overlay would.
pub fn frame_cost(shape: &Shape, mons: &[MonitorInfo], accent: u32) -> FrameCost {
    let mut text = GdiText::default();
    let (c, ink) = annots::palette(Color::Accent, accent);
    let look = Look::still(c, ink);
    let screen = mons
        .iter()
        .map(|m| IRect::new(m.rect.left, m.rect.top, m.rect.right, m.rect.bottom))
        .reduce(|a, b| a.union(&b))
        .unwrap_or(IRect::new(-32768, -32768, 32767, 32767));
    let t0 = std::time::Instant::now();
    let sc = scene::build(shape, &look, mons, &mut text);
    let t1 = std::time::Instant::now();
    let windows = if crate::hints_draw::owns(shape) {
        crate::hints_draw::windows(shape, &sc.ops, screen)
    } else {
        draw::layout(&sc.ops, screen)
    };
    let t2 = std::time::Instant::now();
    let mut pixels = 0u64;
    for r in &windows {
        draw::render_bgra(&sc.ops, *r, |px, _, _| {
            pixels += px.len() as u64;
            std::hint::black_box(px);
        });
    }
    let t3 = std::time::Instant::now();
    let us = |a: std::time::Instant, b: std::time::Instant| b.duration_since(a).as_micros() as u64;
    FrameCost {
        build_us: us(t0, t1),
        layout_us: us(t1, t2),
        render_us: us(t2, t3),
        windows: windows.len(),
        pixels,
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

/// An 8-bit RGB PNG with stored (uncompressed) deflate blocks: no dependencies, files a little large.
pub fn write_png(path: &Path, w: usize, h: usize, rgb: &[u8]) -> std::io::Result<()> {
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
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    std::fs::File::create(path)?.write_all(&png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_png_reference() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
    }

    #[test]
    fn gdi_text_renders_and_wraps() {
        let mut t = GdiText::default();
        let one = t.text("Save", 13.0, false, 300.0, 3).expect("GDI text");
        assert!(one.w > 10 && one.h >= 13 && one.cov.iter().any(|&c| c > 200));
        let long = "Choose Export from the File menu and then pick PNG as the format";
        let three = t.text(long, 13.0, false, 120.0, 3).expect("GDI text");
        assert!(three.h >= one.h * 3 && three.w <= 122, "{} x {}", three.w, three.h);
    }
}
