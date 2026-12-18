//! The software surface every widget paints into.
//!
//! Shapes (rounded boxes, borders, discs, lines) are signed distance fields sampled once per
//! pixel, written straight into a 32-bit DIB section, so edges are antialiased at any DPI.
//! Text is drawn by GDI into the same DIB with ClearType: the settings window is an ordinary
//! opaque window, so subpixel text works (it does not on per-pixel-alpha windows such as the
//! overlay). The same surface renders the window and the offscreen PNGs, so the shots show
//! exactly what the window shows.

use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC, DeleteObject, ExtTextOutW, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, GdiFlush,
    GetTextExtentPoint32W, GetTextFaceW, GetTextMetricsW, HBITMAP, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode,
    SetTextColor, TEXTMETRICW, TRANSPARENT,
};
use windows::core::PCWSTR;

/// Integer rect in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn r(&self) -> i32 {
        self.x + self.w
    }
    pub fn b(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.r() && y >= self.y && y < self.b()
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let (r, b) = (self.r().min(o.r()), self.b().min(o.b()));
        Rect::new(x, y, (r - x).max(0), (b - y).max(0))
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn inflate(&self, d: i32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2 * d, self.h + 2 * d)
    }
    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
    pub fn cy(&self) -> i32 {
        self.y + self.h / 2
    }
}

/// Type styles from the tokens: 14 px body, 12 px caption, 16 px semibold section, 20 px title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontKind {
    Body = 0,
    Strong = 1,
    Caption = 2,
    Section = 3,
    Title = 4,
}

impl FontKind {
    pub const ALL: [FontKind; 5] = [
        FontKind::Body,
        FontKind::Strong,
        FontKind::Caption,
        FontKind::Section,
        FontKind::Title,
    ];
    fn spec(self) -> (f32, bool) {
        match self {
            FontKind::Body => (14.0, false),
            FontKind::Strong => (14.0, true),
            FontKind::Caption => (12.0, false),
            FontKind::Section => (16.0, true),
            FontKind::Title => (20.0, true),
        }
    }
}

/// Text measurement, so layout can be tested without GDI.
pub trait Measure {
    fn width(&self, k: FontKind, s: &str) -> i32;
    /// Line box height (1.35 x size).
    fn line_h(&self, k: FontKind) -> i32;
}

/// GDI fonts at one scale, with a private DC for measuring.
pub struct Fonts {
    dc: HDC,
    fonts: [HFONT; 5],
    cell_h: [i32; 5],
    line_h: [i32; 5],
    old: HGDIOBJ,
    pub face: String,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

impl Fonts {
    pub fn new(scale: f32) -> Option<Fonts> {
        // SAFETY: a memory DC and fonts owned by the returned value and freed in Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let pick = |face: &str, px: f32, bold: bool| -> HFONT {
                let f: Vec<u16> = face.encode_utf16().chain(Some(0)).collect();
                CreateFontW(
                    -((px * scale).round() as i32).max(1),
                    0,
                    0,
                    0,
                    if bold { FW_SEMIBOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    // Grayscale coverage, composited by Surface::text the way the pop-up does it.
                    ANTIALIASED_QUALITY,
                    FF_DONTCARE.0 as u32,
                    PCWSTR(f.as_ptr()),
                )
            };
            // Segoe UI Variable on Windows 11, Segoe UI before it.
            let probe = pick("Segoe UI Variable Text", 14.0, false);
            let old = SelectObject(dc, probe.into());
            let mut buf = [0u16; 64];
            let n = GetTextFaceW(dc, Some(&mut buf)) as usize;
            let got = String::from_utf16_lossy(&buf[..n.saturating_sub(1).min(buf.len())]);
            SelectObject(dc, old);
            let _ = DeleteObject(probe.into());
            let variable = got.starts_with("Segoe UI Variable");
            let mut fonts = [HFONT::default(); 5];
            let mut cell_h = [0; 5];
            let mut line_h = [0; 5];
            let mut face = String::new();
            for k in FontKind::ALL {
                let (px, bold) = k.spec();
                let name = match (variable, k) {
                    (true, FontKind::Title) => "Segoe UI Variable Display",
                    (true, _) => "Segoe UI Variable Text",
                    (false, _) => "Segoe UI",
                };
                face = if variable { "Segoe UI Variable".into() } else { "Segoe UI".into() };
                let f = pick(name, px, bold);
                SelectObject(dc, f.into());
                let mut tm = TEXTMETRICW::default();
                let _ = GetTextMetricsW(dc, &mut tm);
                fonts[k as usize] = f;
                cell_h[k as usize] = tm.tmHeight;
                line_h[k as usize] = ((px * 1.35 * scale).round() as i32).max(tm.tmHeight);
            }
            SelectObject(dc, old);
            let old = SelectObject(dc, fonts[0].into());
            Some(Fonts {
                dc,
                fonts,
                cell_h,
                line_h,
                old,
                face,
            })
        }
    }
}

impl Measure for Fonts {
    fn width(&self, k: FontKind, s: &str) -> i32 {
        if s.is_empty() {
            return 0;
        }
        let w = wide(s);
        let mut sz = SIZE::default();
        // SAFETY: our own DC and font.
        unsafe {
            SelectObject(self.dc, self.fonts[k as usize].into());
            let _ = GetTextExtentPoint32W(self.dc, &w, &mut sz);
        }
        sz.cx
    }
    fn line_h(&self, k: FontKind) -> i32 {
        self.line_h[k as usize]
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        // SAFETY: restores the DC's original font, then frees what we created.
        unsafe {
            SelectObject(self.dc, self.old);
            for f in self.fonts {
                let _ = DeleteObject(f.into());
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

/// A DIB section covering `bounds` (in window pixels). Drawing calls take window coordinates.
pub struct Surface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    bounds: Rect,
    clip: Rect,
}

impl Surface {
    pub fn new(bounds: Rect) -> Option<Surface> {
        if bounds.is_empty() {
            return None;
        }
        // SAFETY: a memory DC with a top-down 32-bit DIB selected; both freed in Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bounds.w,
                    biHeight: -bounds.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp.into());
            SetBkMode(dc, TRANSPARENT);
            Some(Surface {
                dc,
                bmp,
                old,
                bits: bits as *mut u32,
                bounds,
                clip: bounds,
            })
        }
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    pub fn hdc(&self) -> HDC {
        self.dc
    }

    /// Limits drawing to `r` (window coordinates); None is the whole surface.
    pub fn set_clip(&mut self, r: Option<Rect>) {
        self.clip = r.map_or(self.bounds, |r| r.intersect(&self.bounds));
    }

    pub fn clip(&self) -> Rect {
        self.clip
    }

    fn px(&mut self) -> &mut [u32] {
        // SAFETY: the DIB holds bounds.w * bounds.h pixels for as long as self lives; GDI is
        // flushed before every software write.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.bounds.w * self.bounds.h) as usize)
        }
    }

    /// Pixels as 0x00RRGGBB, row by row.
    pub fn pixels(&mut self) -> Vec<u32> {
        self.px().iter().map(|p| p & 0x00ff_ffff).collect()
    }

    /// Calls `f(x, y, i)` for every clipped pixel inside the float box, with `i` the pixel index.
    fn each(&mut self, l: f32, t: f32, r: f32, b: f32, mut f: impl FnMut(f32, f32, &mut u32)) {
        let c = self.clip;
        let x0 = (l.floor() as i32).max(c.x);
        let y0 = (t.floor() as i32).max(c.y);
        let x1 = (r.ceil() as i32).min(c.r());
        let y1 = (b.ceil() as i32).min(c.b());
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let (bx, by, bw) = (self.bounds.x, self.bounds.y, self.bounds.w);
        let px = self.px();
        for y in y0..y1 {
            let row = ((y - by) * bw) as usize;
            for x in x0..x1 {
                let i = row + (x - bx) as usize;
                f(x as f32 + 0.5, y as f32 + 0.5, &mut px[i]);
            }
        }
    }

    /// Fills a rounded box. Coordinates are pixel edges.
    pub fn fill(&mut self, r: Rect, radius: f32, color: u32) {
        self.fill_f(r.x as f32, r.y as f32, r.w as f32, r.h as f32, radius, color, 1.0);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_f(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: u32, alpha: f32) {
        let (cx, cy, hx, hy) = (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
        let rad = radius.min(hx).min(hy).max(0.0);
        self.each(x, y, x + w, y + h, |px, py, d| {
            let a = if rad <= 0.0 {
                // Straight box: coverage is the overlap of the pixel with the box.
                let ox = (px + 0.5).min(x + w) - (px - 0.5).max(x);
                let oy = (py + 0.5).min(y + h) - (py - 0.5).max(y);
                ox.clamp(0.0, 1.0) * oy.clamp(0.0, 1.0)
            } else {
                coverage(sd_round_box(px, py, cx, cy, hx, hy, rad))
            };
            blend(d, color, a * alpha);
        });
    }

    /// A border of `width` inside the rounded box.
    pub fn border(&mut self, r: Rect, radius: f32, width: f32, color: u32) {
        self.border_f(r.x as f32, r.y as f32, r.w as f32, r.h as f32, radius, width, color);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn border_f(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, width: f32, color: u32) {
        let (cx, cy, hx, hy) = (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
        let rad = radius.min(hx).min(hy).max(0.0);
        let inner_r = (rad - width).max(0.0);
        self.each(x, y, x + w, y + h, |px, py, d| {
            let outer = coverage(sd_round_box(px, py, cx, cy, hx, hy, rad));
            let inner = coverage(sd_round_box(px, py, cx, cy, hx - width, hy - width, inner_r));
            blend(d, color, (outer - inner).max(0.0));
        });
    }

    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        self.each(cx - r - 1.0, cy - r - 1.0, cx + r + 1.0, cy + r + 1.0, |px, py, d| {
            let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r;
            blend(d, color, coverage(dist));
        });
    }

    /// A ring of `width` centred on radius `r`.
    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, color: u32) {
        self.each(cx - r - width, cy - r - width, cx + r + width, cy + r + width, |px, py, d| {
            let dist = (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r).abs() - width / 2.0;
            blend(d, color, coverage(dist));
        });
    }

    /// A polyline with round joins and caps.
    pub fn polyline(&mut self, pts: &[(f32, f32)], width: f32, color: u32) {
        if pts.len() < 2 {
            return;
        }
        let pad = width + 1.0;
        let l = pts.iter().map(|p| p.0).fold(f32::MAX, f32::min) - pad;
        let t = pts.iter().map(|p| p.1).fold(f32::MAX, f32::min) - pad;
        let r = pts.iter().map(|p| p.0).fold(f32::MIN, f32::max) + pad;
        let b = pts.iter().map(|p| p.1).fold(f32::MIN, f32::max) + pad;
        self.each(l, t, r, b, |px, py, d| {
            let mut best = f32::MAX;
            for s in pts.windows(2) {
                best = best.min(seg_dist(px, py, s[0], s[1]));
            }
            blend(d, color, coverage(best - width / 2.0));
        });
    }

    /// Text with its line box's top left at (x, y); clipped to the surface clip and `max_w`.
    ///
    /// One text path for all of skyclimb's own UI: GDI draws the string as a grayscale coverage
    /// mask (white on black, no ClearType), and the mask is blended here in linear light with
    /// the pop-up's rule (gamma 1.8, and the contrast lift for dark text on a light fill).
    pub fn text(&mut self, fonts: &Fonts, k: FontKind, x: i32, y: i32, s: &str, color: u32) {
        if s.is_empty() {
            return;
        }
        let c = self.clip;
        if c.is_empty() {
            return;
        }
        let top = y + (fonts.line_h[k as usize] - fonts.cell_h[k as usize]) / 2;
        let w = wide(s);
        let font = fonts.fonts[k as usize];
        let Some((mw, mh, mask)) = text_mask(font, &w, fonts.cell_h[k as usize]) else {
            return;
        };
        let (bx, by, bw) = (self.bounds.x, self.bounds.y, self.bounds.w);
        let dark_text = luma(color) < 0.5;
        let px = self.px();
        for my in 0..mh {
            let wy = top + my;
            if wy < c.y || wy >= c.b() {
                continue;
            }
            for mx in 0..mw {
                let wx = x + mx;
                if wx < c.x || wx >= c.r() {
                    continue;
                }
                let cov = mask[(my * mw + mx) as usize];
                if cov == 0 {
                    continue;
                }
                let i = ((wy - by) * bw + (wx - bx)) as usize;
                text_over(&mut px[i], color, cov, dark_text);
            }
        }
    }
    /// RGB bytes for a PNG.
    pub fn rgb_bytes(&mut self) -> Vec<u8> {
        self.pixels()
            .iter()
            .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
            .collect()
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: deselects and frees what `new` created.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

fn luma(c: u32) -> f32 {
    let ch = |s: u32| ((c >> s) & 0xff) as f32 / 255.0;
    0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
}

/// One pixel of glyph coverage over an opaque pixel, in linear light (gamma 1.8). Dark text on
/// a lighter pixel gets the contrast lift, so the blend does not thin it (as in the pop-up).
fn text_over(d: &mut u32, color: u32, cov: u8, dark_text: bool) {
    let mut a = cov as f32 / 255.0;
    if dark_text && luma(color) < luma(*d) {
        const E: f32 = 0.6;
        a = a * (1.0 + E) / (1.0 + E * a);
    }
    const G: f32 = 1.8;
    let mix = |s: u32| {
        let (x, y) = (((*d >> s) & 0xff) as f32 / 255.0, ((color >> s) & 0xff) as f32 / 255.0);
        let l = x.powf(G) * (1.0 - a) + y.powf(G) * a;
        ((l.powf(1.0 / G) * 255.0 + 0.5) as u32).min(255) << s
    };
    *d = mix(16) | mix(8) | mix(0);
}

/// The string as a coverage mask (width, height, one byte a pixel), drawn by GDI in white on
/// black with grayscale antialiasing.
fn text_mask(font: HFONT, w: &[u16], cell_h: i32) -> Option<(i32, i32, Vec<u8>)> {
    // SAFETY: a memory DC and a top-down 32-bit DIB that live only in this call; the font is
    // owned by the caller and deselected before the DC is deleted.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let old_font = SelectObject(dc, font.into());
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, w, &mut sz);
        // Overhang room for italics and wide glyphs.
        let (mw, mh) = (sz.cx + cell_h / 3 + 2, sz.cy.max(cell_h));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: mw,
                biHeight: -mh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let out = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                let old_bmp = SelectObject(dc, bmp.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00ff_ffff));
                let _ = ExtTextOutW(dc, 0, 0, Default::default(), None, PCWSTR(w.as_ptr()), w.len() as u32, None);
                let _ = GdiFlush();
                let px = std::slice::from_raw_parts(bits as *const u32, (mw * mh) as usize);
                let mask = px.iter().map(|p| ((p >> 8) & 0xff) as u8).collect();
                SelectObject(dc, old_bmp);
                let _ = DeleteObject(bmp.into());
                Some((mw, mh, mask))
            }
            Ok(bmp) => {
                let _ = DeleteObject(bmp.into());
                None
            }
            Err(_) => None,
        };
        SelectObject(dc, old_font);
        let _ = DeleteDC(dc);
        out
    }
}

#[inline]
fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

#[inline]
fn blend(d: &mut u32, c: u32, a: f32) {
    if a <= 0.0 {
        return;
    }
    if a >= 1.0 {
        *d = c;
        return;
    }
    let mix = |s: u32| {
        let (x, y) = (((*d >> s) & 0xff) as f32, ((c >> s) & 0xff) as f32);
        ((x + (y - x) * a + 0.5) as u32).min(255) << s
    };
    *d = mix(16) | mix(8) | mix(0);
}

#[inline]
fn sd_round_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - hx + r;
    let qy = (py - cy).abs() - hy + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

#[inline]
fn seg_dist(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (ex, ey) = (b.0 - a.0, b.1 - a.1);
    let (wx, wy) = (px - a.0, py - a.1);
    let l = ex * ex + ey * ey;
    let t = if l > 0.0 { ((wx * ex + wy * ey) / l).clamp(0.0, 1.0) } else { 0.0 };
    ((wx - ex * t).powi(2) + (wy - ey * t).powi(2)).sqrt()
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385,
    24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        self.acc |= (v as u64) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    /// A Huffman code, most significant bit first.
    fn code(&mut self, c: u32, len: u32) {
        let mut r = 0;
        for i in 0..len {
            r |= ((c >> i) & 1) << (len - 1 - i);
        }
        self.put(r, len);
    }
    fn sym(&mut self, s: u32) {
        match s {
            0..=143 => self.code(0x30 + s, 8),
            144..=255 => self.code(0x190 + s - 144, 9),
            256..=279 => self.code(s - 256, 7),
            _ => self.code(0xC0 + s - 280, 8),
        }
    }
}

/// Deflate with fixed Huffman codes and LZ77 matches. Candidates are the last position with the
/// same three bytes, the previous pixel and the row above, which is what flat UI images repeat.
fn deflate(data: &[u8], stride: usize) -> Vec<u8> {
    let mut b = Bits {
        out: Vec::with_capacity(data.len() / 8),
        acc: 0,
        n: 0,
    };
    b.put(1, 1);
    b.put(1, 2);
    let mut head = vec![usize::MAX; 1 << 15];
    let hash = |i: usize| {
        ((u32::from(data[i]) << 16 | u32::from(data[i + 1]) << 8 | u32::from(data[i + 2])).wrapping_mul(2_654_435_761) >> 17) as usize
    };
    let n = data.len();
    let mut i = 0;
    while i < n {
        let mut best = (0usize, 0usize);
        if i + 3 <= n {
            let h = hash(i);
            let max = (n - i).min(258);
            for cand in [head[h], i.wrapping_sub(3), i.wrapping_sub(stride)] {
                if cand >= i || i - cand > 32768 {
                    continue;
                }
                let mut l = 0;
                while l < max && data[cand + l] == data[i + l] {
                    l += 1;
                }
                if l > best.0 {
                    best = (l, i - cand);
                }
            }
            head[h] = i;
        }
        if best.0 >= 3 {
            let (len, dist) = best;
            let li = LEN_BASE.iter().rposition(|&x| x as usize <= len).unwrap_or(0);
            b.sym(257 + li as u32);
            b.put((len - LEN_BASE[li] as usize) as u32, LEN_EXTRA[li] as u32);
            let di = DIST_BASE.iter().rposition(|&x| x as usize <= dist).unwrap_or(0);
            b.code(di as u32, 5);
            b.put((dist - DIST_BASE[di] as usize) as u32, DIST_EXTRA[di] as u32);
            for j in i + 1..(i + len).min(n.saturating_sub(2)) {
                head[hash(j)] = j;
            }
            i += len;
        } else {
            b.sym(data[i] as u32);
            i += 1;
        }
    }
    b.sym(256);
    b.put(0, 7);
    b.out
}

/// An 8-bit RGB PNG, compressed with [`deflate`].
pub fn write_png(path: &std::path::Path, w: usize, h: usize, rgb: &[u8]) -> std::io::Result<()> {
    let mut raw = Vec::with_capacity(h * (w * 3 + 1));
    for row in rgb.chunks(w * 3).take(h) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    z.extend(deflate(&raw, w * 3 + 1));
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    let crc = |d: &[u8]| !d.iter().fold(!0u32, |c, &b| table[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8));
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        png.extend_from_slice(&c);
        png.extend_from_slice(&crc(&c).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    std::fs::write(path, png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_cover_their_inside_and_spare_corners() {
        let mut s = Surface::new(Rect::new(10, 10, 40, 40)).unwrap();
        s.fill(Rect::new(10, 10, 40, 40), 0.0, 0x000000);
        s.fill(Rect::new(10, 10, 40, 40), 12.0, 0xFF0000);
        let px = s.pixels();
        assert_eq!(px[20 * 40 + 20], 0xFF0000);
        assert_eq!(px[0], 0x000000);
        s.set_clip(Some(Rect::new(10, 10, 5, 5)));
        s.fill(Rect::new(10, 10, 40, 40), 0.0, 0x00FF00);
        let px = s.pixels();
        assert_eq!(px[0], 0x00FF00);
        assert_eq!(px[20 * 40 + 20], 0xFF0000);
    }

    #[test]
    fn text_draws_ink() {
        let f = Fonts::new(1.0).unwrap();
        assert!(f.width(FontKind::Body, "Microphone") > 40);
        assert!(f.width(FontKind::Strong, "Microphone") >= f.width(FontKind::Body, "Microphone"));
        let mut s = Surface::new(Rect::new(0, 0, 100, 30)).unwrap();
        s.fill(Rect::new(0, 0, 100, 30), 0.0, 0xFFFFFF);
        s.text(&f, FontKind::Body, 2, 2, "Hello", 0x000000);
        assert!(s.pixels().iter().any(|&p| p != 0xFFFFFF));
    }
}
