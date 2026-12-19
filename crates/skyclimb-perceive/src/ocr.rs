//! Text from pixels: Windows.Media.Ocr (WinRT, built into Windows, language from the user profile,
//! no model file). Calls block, so they run on the analysis thread, never on a UI thread.

use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;

use crate::frame::Frame;
use crate::geom::Rect;

/// One recognised word in frame pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub rect: Rect,
    /// Index of the OCR line it came from (within one call).
    pub line: u32,
}

/// A run of words on one line with no wide gap: what the scene shows as one text element.
#[derive(Clone, Debug, PartialEq)]
pub struct Phrase {
    pub text: String,
    pub rect: Rect,
}

/// Anything that reads text from a frame region (Windows OCR, or a fake in tests).
pub trait TextReader {
    /// Words in `r` (frame pixels). `blank` areas (frame pixels) must not be read.
    fn read(&mut self, f: &Frame, r: Rect, blank: &[Rect]) -> Result<Vec<Word>, String>;
}

/// One OCR line: its words (text, x, y, w, h) and its index.
type OcrLine = (Vec<(String, [f32; 4])>, u32);

pub struct WinOcr {
    engine: OcrEngine,
    max_dim: i32,
    pub calls: u64,
    pub lang: String,
}

/// Initialises COM/WinRT on this thread for the multithreaded apartment (no-op when it already is).
pub fn init_thread() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
}

impl WinOcr {
    pub fn new() -> Result<WinOcr, String> {
        init_thread();
        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| format!("OCR engine: {e}"))?;
        let max_dim = OcrEngine::MaxImageDimension().map(|m| m as i32).unwrap_or(4096);
        let lang = engine
            .RecognizerLanguage()
            .and_then(|l| l.LanguageTag())
            .map(|t| t.to_string_lossy())
            .unwrap_or_default();
        Ok(WinOcr {
            engine,
            max_dim,
            calls: 0,
            lang,
        })
    }

    fn call(&mut self, bytes: &[u8], w: i32, h: i32) -> Result<Vec<OcrLine>, String> {
        self.calls += 1;
        let buf = CryptographicBuffer::CreateFromByteArray(bytes).map_err(|e| e.to_string())?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(&buf, BitmapPixelFormat::Bgra8, w, h).map_err(|e| e.to_string())?;
        let res = self
            .engine
            .RecognizeAsync(&bmp)
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for (i, line) in res.Lines().map_err(|e| e.to_string())?.into_iter().enumerate() {
            let mut words = Vec::new();
            for w in line.Words().map_err(|e| e.to_string())? {
                let t = w.Text().map(|s| s.to_string_lossy()).unwrap_or_default();
                let b = w.BoundingRect().map_err(|e| e.to_string())?;
                words.push((t, [b.X, b.Y, b.Width, b.Height]));
            }
            out.push((words, i as u32));
        }
        let _ = bmp.Close();
        Ok(out)
    }
}

/// Splits a tall region into bands about `band` px tall, cutting at rows that hold no ink, so a
/// line is never cut in two.
pub fn bands(f: &Frame, r: Rect, band: i32) -> Vec<Rect> {
    if r.h <= band * 2 {
        return vec![r];
    }
    let blank_row = |y: i32| {
        let row = f.row(y, r.x, r.right());
        let first = row[0];
        row.iter().all(|&p| crate::frame::dist(p, first) < 24)
    };
    let mut out = Vec::new();
    let mut top = r.y;
    while r.bottom() - top > band * 3 / 2 {
        let target = top + band;
        let mut cut = None;
        for d in 0..band / 3 {
            for y in [target + d, target - d] {
                if y > top + 8 && y < r.bottom() - 8 && blank_row(y) {
                    cut = Some(y);
                    break;
                }
            }
            if cut.is_some() {
                break;
            }
        }
        let cut = cut.unwrap_or(target);
        out.push(Rect::ltrb(r.x, top, r.right(), cut));
        top = cut;
    }
    out.push(Rect::ltrb(r.x, top, r.right(), r.bottom()));
    out
}

/// Copy of the region with masked areas painted over in the region's background colour.
/// Small regions get a margin of background around them: the engine misses text that touches
/// the image edge.
fn masked_bytes(f: &Frame, r: Rect, blank: &[Rect], scale: i32, pad: i32) -> Vec<u8> {
    let hits: Vec<Rect> = blank.iter().filter_map(|m| m.intersect(&r)).collect();
    if hits.is_empty() && pad == 0 {
        return f.crop_bgra(r, scale);
    }
    let bg = f.border_mode(r);
    let mut c = f.crop(r);
    for m in hits {
        c.fill(m.translate(-r.x, -r.y), bg);
    }
    if pad > 0 {
        let mut p = Frame::new(r.w + 2 * pad, r.h + 2 * pad, bg);
        p.paste(&c, pad, pad);
        c = p;
    }
    c.crop_bgra(c.bounds(), scale)
}

impl TextReader for WinOcr {
    fn read(&mut self, f: &Frame, r: Rect, blank: &[Rect]) -> Result<Vec<Word>, String> {
        let r = r.clip_to(&f.bounds());
        if r.w < 6 || r.h < 6 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut line_base = 0u32;
        for band in bands(f, r, 256) {
            // Small text (a 12 px status bar) is read only when scaled up.
            let scale = if band.h < 26 { 2 } else { 1 };
            let pad = if band.h < 160 { 8 } else { 0 };
            let (pw, ph) = ((band.w + 2 * pad) * scale, (band.h + 2 * pad) * scale);
            if pw > self.max_dim || ph > self.max_dim {
                continue;
            }
            let bytes = masked_bytes(f, band, blank, scale, pad);
            let lines = self.call(&bytes, pw, ph)?;
            let mut max_line = 0;
            for (words, li) in lines {
                max_line = max_line.max(li + 1);
                for (t, b) in words {
                    let s = scale as f32;
                    let rect = Rect::new(
                        band.x - pad + (b[0] / s).floor() as i32,
                        band.y - pad + (b[1] / s).floor() as i32,
                        (b[2] / s).ceil() as i32,
                        (b[3] / s).ceil() as i32,
                    );
                    if blank.iter().any(|m| m.overlaps(&rect)) {
                        continue;
                    }
                    out.push(Word {
                        text: t,
                        rect,
                        line: line_base + li,
                    });
                }
            }
            line_base += max_line;
        }
        Ok(out)
    }
}

/// Words grouped into phrases: same OCR line, gaps under about one line height.
pub fn phrases(words: &[Word]) -> Vec<Phrase> {
    let mut by_line: Vec<&Word> = words.iter().collect();
    by_line.sort_by_key(|w| (w.line, w.rect.x));
    let mut out: Vec<Phrase> = Vec::new();
    let mut cur: Option<(u32, Phrase)> = None;
    for w in by_line {
        if let Some((line, p)) = &mut cur {
            let gap = w.rect.x - p.rect.right();
            let h = p.rect.h.max(w.rect.h).max(8);
            if *line == w.line && gap <= h * 6 / 5 && w.rect.row_overlap(&p.rect) > 0.3 {
                // The engine sometimes splits one word ("Docum ents"): no visible space, no space.
                if gap * 5 >= h {
                    p.text.push(' ');
                }
                p.text.push_str(&w.text);
                p.rect = p.rect.union(&w.rect);
                continue;
            }
            out.push(cur.take().expect("current").1);
        }
        cur = Some((
            w.line,
            Phrase {
                text: w.text.clone(),
                rect: w.rect,
            },
        ));
    }
    if let Some((_, p)) = cur {
        out.push(p);
    }
    out
}

/// A fake reader for tests and replays: knows where text was drawn (the synthetic frames' ground
/// truth, swapped in per frame), returns the words mostly inside the region that no blank area
/// touches.
#[derive(Clone, Default)]
pub struct FakeOcr {
    pub words: std::sync::Arc<std::sync::Mutex<Vec<Word>>>,
    pub calls: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl FakeOcr {
    pub fn set(&self, words: Vec<Word>) {
        if let Ok(mut w) = self.words.lock() {
            *w = words;
        }
    }
}

impl TextReader for FakeOcr {
    fn read(&mut self, _f: &Frame, r: Rect, blank: &[Rect]) -> Result<Vec<Word>, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let words = self.words.lock().map_err(|e| e.to_string())?;
        Ok(words
            .iter()
            .filter(|w| w.rect.covered_by(&r) > 0.7 && !blank.iter().any(|b| b.overlaps(&w.rect)))
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(t: &str, x: i32, line: u32) -> Word {
        Word {
            text: t.into(),
            rect: Rect::new(x, 10, t.len() as i32 * 7, 14),
            line,
        }
    }

    #[test]
    fn phrases_split_at_wide_gaps() {
        let p = phrases(&[
            w("Invoice", 0, 0),
            w("March", 55, 0),
            w("876", 300, 0),
            w("KB", 326, 0),
            w("next", 0, 1),
        ]);
        let t: Vec<&str> = p.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(t, vec!["Invoice March", "876 KB", "next"]);
    }
}
