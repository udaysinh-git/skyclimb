//! Overlay text through DirectWrite: glyph coverage rendered with grayscale antialiasing, never
//! ClearType (the overlay draws onto per-pixel-alpha windows, where colour fringes cannot be undone).
//!
//! Glyphs are placed at their natural fractional advances and drawn with symmetric antialiasing, so
//! letter shapes and spacing match the font's design at any size instead of being snapped to whole
//! pixels the way GDI hints them. Baselines sit on whole pixels. Fonts are made at the exact pixel
//! size asked for, which callers already scale for the monitor's DPI.
//!
//! The family is Segoe UI Variable (its Small, Text or Display optical size by pixel size) where it
//! is installed and Segoe UI otherwise, or the family set with [`set_font_family`]. Small text at
//! normal weight is drawn at medium weight, since most overlay text is light on a dark chip, where a
//! regular weight looks thin. A string with a character the face lacks returns `None`, and the caller
//! falls back to GDI, which links fonts for such characters.

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{BOOL, HSTRING};

use crate::raster::TextMask;

static FAMILY: RwLock<Option<String>> = RwLock::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Use this font family for overlay text (`None` returns to the default). Takes effect for text
/// rendered from now on; families that are not installed are ignored.
pub fn set_font_family(family: Option<&str>) {
    let family = family.map(str::trim).filter(|f| !f.is_empty()).map(str::to_string);
    if let Ok(mut f) = FAMILY.write()
        && *f != family
    {
        *f = family;
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// The family override, if one is set.
pub fn font_family() -> Option<String> {
    FAMILY.read().ok().and_then(|f| f.clone())
}

/// Changes whenever the family override changes, so text caches can key on it.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

struct Face {
    face: IDWriteFontFace,
    kern: Option<IDWriteFontFace1>,
    units: f32,
    ascent: f32,
    descent: f32,
}

struct Dw {
    factory: IDWriteFactory2,
    fonts: IDWriteFontCollection,
    faces: HashMap<(String, i32), Option<Rc<Face>>>,
}

thread_local! {
    static DW: RefCell<Option<Option<Dw>>> = const { RefCell::new(None) };
}

fn start() -> Option<Dw> {
    unsafe {
        let factory: IDWriteFactory2 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        let mut fonts = None;
        factory.GetSystemFontCollection(&mut fonts, false).ok()?;
        Some(Dw {
            factory,
            fonts: fonts?,
            faces: HashMap::new(),
        })
    }
}

fn with<R>(f: impl FnOnce(&mut Dw) -> Option<R>) -> Option<R> {
    DW.with(|cell| {
        let mut c = cell.borrow_mut();
        let dw = c.get_or_insert_with(start).as_mut()?;
        f(dw)
    })
}

impl Dw {
    fn face(&mut self, family: &str, weight: i32) -> Option<Rc<Face>> {
        let key = (family.to_string(), weight);
        if let Some(f) = self.faces.get(&key) {
            return f.clone();
        }
        let face = unsafe { self.load(family, weight) }.map(Rc::new);
        self.faces.insert(key, face.clone());
        face
    }

    unsafe fn load(&self, family: &str, weight: i32) -> Option<Face> {
        unsafe {
            let (mut index, mut exists) = (0u32, BOOL(0));
            self.fonts.FindFamilyName(&HSTRING::from(family), &mut index, &mut exists).ok()?;
            if !exists.as_bool() {
                return None;
            }
            let fam = self.fonts.GetFontFamily(index).ok()?;
            let font = fam
                .GetFirstMatchingFont(DWRITE_FONT_WEIGHT(weight), DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)
                .ok()?;
            let mut face = font.CreateFontFace().ok()?;
            // A variable font (Segoe UI Variable) gives its default instance here whatever weight was
            // asked for: set the weight axis, keeping the others (optical size) as the family has them.
            if let Ok(f5) = windows::core::Interface::cast::<IDWriteFontFace5>(&face)
                && f5.HasVariations().as_bool()
            {
                let mut axes = vec![DWRITE_FONT_AXIS_VALUE::default(); f5.GetFontAxisValueCount() as usize];
                if f5.GetFontAxisValues(&mut axes).is_ok() {
                    for a in &mut axes {
                        if a.axisTag == DWRITE_FONT_AXIS_TAG_WEIGHT {
                            a.value = weight as f32;
                        }
                    }
                    if let Ok(res) = f5.GetFontResource()
                        && let Ok(v) = res.CreateFontFace(DWRITE_FONT_SIMULATIONS_NONE, &axes)
                        && let Ok(v) = windows::core::Interface::cast::<IDWriteFontFace>(&v)
                    {
                        face = v;
                    }
                }
            }
            let mut m = DWRITE_FONT_METRICS::default();
            face.GetMetrics(&mut m);
            let kern = windows::core::Interface::cast::<IDWriteFontFace1>(&face)
                .ok()
                .filter(|f| f.HasKerningPairs().as_bool());
            Some(Face {
                face,
                kern,
                units: m.designUnitsPerEm.max(1) as f32,
                ascent: m.ascent as f32,
                descent: m.descent as f32,
            })
        }
    }
}

/// Candidate families for text `px` pixels tall, best first.
fn families(px: f32) -> Vec<String> {
    let mut v = Vec::with_capacity(3);
    if let Some(f) = font_family() {
        v.push(f);
    }
    let optical = if px < 13.0 {
        "Segoe UI Variable Small"
    } else if px < 26.0 {
        "Segoe UI Variable Text"
    } else {
        "Segoe UI Variable Display"
    };
    v.push(optical.to_string());
    v.push("Segoe UI".to_string());
    v
}

/// Semibold for `bold`; otherwise medium below 16 px and regular above.
fn weight(px: f32, bold: bool) -> i32 {
    if bold {
        600
    } else if px < 16.0 {
        500
    } else {
        400
    }
}

/// One font at one size, for measuring and rendering lines of overlay text.
pub struct Font {
    face: Rc<Face>,
    factory: IDWriteFactory2,
    px: f32,
    /// Line advance and baseline offset within a line, whole pixels.
    pub line_h: i32,
    baseline: i32,
}

struct Run {
    glyphs: Vec<u16>,
    advances: Vec<f32>,
}

impl Font {
    /// The overlay font at `px` pixels (em size), semibold when `bold`.
    pub fn new(px: f32, bold: bool) -> Option<Font> {
        let px = px.max(1.0);
        let w = weight(px, bold);
        with(|dw| {
            let face = families(px).iter().find_map(|f| dw.face(f, w))?;
            let k = px / face.units;
            let baseline = (face.ascent * k).round() as i32;
            let line_h = baseline + (face.descent * k).ceil() as i32;
            Some(Font {
                face,
                factory: dw.factory.clone(),
                px,
                line_h: line_h.max(1),
                baseline,
            })
        })
    }

    /// Glyphs and advances for one line, or `None` when the face lacks a character.
    fn run(&self, s: &str) -> Option<Run> {
        let cps: Vec<u32> = s.chars().map(|c| if c == '\t' { ' ' as u32 } else { c as u32 }).collect();
        if cps.is_empty() {
            return Some(Run {
                glyphs: Vec::new(),
                advances: Vec::new(),
            });
        }
        let mut glyphs = vec![0u16; cps.len()];
        let mut metrics = vec![DWRITE_GLYPH_METRICS::default(); cps.len()];
        unsafe {
            self.face
                .face
                .GetGlyphIndices(cps.as_ptr(), cps.len() as u32, glyphs.as_mut_ptr())
                .ok()?;
            if glyphs
                .iter()
                .zip(&cps)
                .any(|(g, c)| *g == 0 && !char::from_u32(*c).is_some_and(char::is_control))
            {
                return None;
            }
            self.face
                .face
                .GetDesignGlyphMetrics(glyphs.as_ptr(), glyphs.len() as u32, metrics.as_mut_ptr(), false)
                .ok()?;
        }
        let k = self.px / self.face.units;
        let mut advances: Vec<f32> = metrics.iter().map(|m| m.advanceWidth as f32 * k).collect();
        if let Some(kern) = &self.face.kern {
            let mut adj = vec![0i32; glyphs.len()];
            if unsafe { kern.GetKerningPairAdjustments(glyphs.len() as u32, glyphs.as_ptr(), adj.as_mut_ptr()) }.is_ok() {
                for (a, d) in advances.iter_mut().zip(adj) {
                    *a += d as f32 * k;
                }
            }
        }
        Some(Run { glyphs, advances })
    }

    /// Advance width of one line in pixels, or `None` when the face lacks a character.
    pub fn measure(&self, s: &str) -> Option<f32> {
        Some(self.run(s)?.advances.iter().sum())
    }

    /// Lines one below the other, each starting 1 px in, as a coverage mask. `None` when the face lacks
    /// a character or DirectWrite fails.
    pub fn render(&self, lines: &[String]) -> Option<TextMask> {
        let runs: Vec<Run> = lines.iter().map(|l| self.run(l)).collect::<Option<_>>()?;
        let widest = runs.iter().map(|r| r.advances.iter().sum::<f32>()).fold(0.0f32, f32::max);
        let w = (widest.ceil() as usize + 2).max(1);
        let h = (self.line_h as usize * lines.len()).max(1);
        let mut cov = vec![0u8; w * h];
        for (i, run) in runs.iter().enumerate() {
            if run.glyphs.is_empty() {
                continue;
            }
            let base_y = (i as i32 * self.line_h + self.baseline) as f32;
            unsafe { self.draw_run(run, 1.0, base_y, &mut cov, w, h)? };
        }
        Some(TextMask { w, h, cov })
    }

    unsafe fn draw_run(&self, run: &Run, x: f32, y: f32, cov: &mut [u8], w: usize, h: usize) -> Option<()> {
        unsafe {
            let gr = DWRITE_GLYPH_RUN {
                fontFace: ManuallyDrop::new(Some(self.face.face.clone())),
                fontEmSize: self.px,
                glyphCount: run.glyphs.len() as u32,
                glyphIndices: run.glyphs.as_ptr(),
                glyphAdvances: run.advances.as_ptr(),
                glyphOffsets: std::ptr::null(),
                isSideways: BOOL(0),
                bidiLevel: 0,
            };
            let analysis = self.factory.CreateGlyphRunAnalysis(
                &gr,
                None,
                DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_GRID_FIT_MODE_DEFAULT,
                DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                x,
                y,
            );
            drop(ManuallyDrop::into_inner(gr.fontFace));
            let analysis = analysis.ok()?;
            let b = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1).ok()?;
            let (bw, bh) = ((b.right - b.left).max(0) as usize, (b.bottom - b.top).max(0) as usize);
            if bw == 0 || bh == 0 {
                return Some(());
            }
            let mut tex = vec![0u8; bw * bh];
            analysis.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &b, &mut tex).ok()?;
            for ty in 0..bh {
                let dy = b.top + ty as i32;
                if dy < 0 || dy as usize >= h {
                    continue;
                }
                for tx in 0..bw {
                    let dx = b.left + tx as i32;
                    if dx < 0 || dx as usize >= w {
                        continue;
                    }
                    let d = &mut cov[dy as usize * w + dx as usize];
                    *d = (*d).max(tex[ty * bw + tx]);
                }
            }
            Some(())
        }
    }
}

/// One line of text as a coverage mask, the way [`Font::render`] draws it.
pub fn line_mask(text: &str, px: f32, bold: bool) -> Option<TextMask> {
    if text.is_empty() {
        return None;
    }
    Font::new(px, bold)?.render(&[text.to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_grayscale_coverage_with_soft_edges() {
        let Some(m) = line_mask("Save a copy", 13.0, false) else {
            return; // no DirectWrite on this machine
        };
        assert!(m.w > 40 && m.h >= 13, "{}x{}", m.w, m.h);
        let full = m.cov.iter().filter(|&&c| c == 255).count();
        let partial = m.cov.iter().filter(|&&c| c > 0 && c < 255).count();
        assert!(full > 0 && partial > full / 4, "full {full} partial {partial}");
    }

    #[test]
    fn measures_like_it_draws_and_grows_with_size() {
        let (Some(a), Some(b)) = (Font::new(12.0, true), Font::new(24.0, true)) else {
            return;
        };
        let (wa, wb) = (a.measure("143").unwrap(), b.measure("143").unwrap());
        assert!((wb / wa - 2.0).abs() < 0.1, "{wa} {wb}");
        assert!(b.line_h > a.line_h);
        let m = a.render(&["143".into(), "7".into()]).unwrap();
        assert_eq!(m.h, 2 * a.line_h as usize);
        assert_eq!(m.w, wa.ceil() as usize + 2);
    }

    #[test]
    fn semibold_is_heavier() {
        let ink = |bold| -> Option<u64> { Some(line_mask("Clicking Save", 20.0, bold)?.cov.iter().map(|&c| c as u64).sum()) };
        let (Some(regular), Some(semi)) = (ink(false), ink(true)) else {
            return;
        };
        assert!(semi as f64 > regular as f64 * 1.15, "{regular} {semi}");
    }

    #[test]
    fn families_put_the_override_first() {
        let f = families(12.0);
        assert_eq!(f[f.len() - 2], "Segoe UI Variable Small");
        assert_eq!(f[f.len() - 1], "Segoe UI");
        assert_eq!(families(40.0)[families(40.0).len() - 2], "Segoe UI Variable Display");
    }

    #[test]
    fn missing_glyphs_fall_back() {
        let Some(f) = Font::new(14.0, false) else { return };
        assert!(f.measure("\u{10FFFD}").is_none());
    }
}
