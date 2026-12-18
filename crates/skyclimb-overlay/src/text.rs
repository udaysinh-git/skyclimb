//! Annotation text: wrap with real glyph widths, render once, keep the mask. DirectWrite draws it
//! (see `dwtext`); GDI takes over for strings the DirectWrite face cannot show.

use std::collections::HashMap;
use std::sync::Arc;

use crate::raster::TextMask;
use crate::scene::{self, TextSource};
use crate::{dwtext, sys};

type Key = (String, i32, bool, i32, usize, u64);

/// A [`TextSource`] backed by the platform text renderer, with a small cache so animation frames never
/// re-render text.
#[derive(Default)]
pub struct GdiText {
    cache: HashMap<Key, Arc<TextMask>>,
}

impl GdiText {
    fn render(s: &str, px: f32, bold: bool, max_w: f32, max_lines: usize) -> Option<TextMask> {
        if let Some(font) = dwtext::Font::new(px, bold) {
            let mut missing = false;
            let lines = scene::wrap(s, max_w, max_lines, &mut |t| {
                font.measure(t).unwrap_or_else(|| {
                    missing = true;
                    0.0
                })
            });
            if lines.is_empty() {
                return None;
            }
            if !missing && let Some(m) = font.render(&lines) {
                return Some(m);
            }
        }
        let font = sys::Font::new(px.round() as i32, bold)?;
        let lines = scene::wrap(s, max_w, max_lines, &mut |t| font.measure(t) as f32);
        if lines.is_empty() {
            return None;
        }
        font.render(&lines)
    }
}

impl TextSource for GdiText {
    fn text(&mut self, s: &str, px: f32, bold: bool, max_w: f32, max_lines: usize) -> Option<Arc<TextMask>> {
        let key = (
            s.to_string(),
            (px * 4.0).round() as i32,
            bold,
            max_w.round() as i32,
            max_lines,
            dwtext::generation(),
        );
        if let Some(m) = self.cache.get(&key) {
            return Some(m.clone());
        }
        let mask = Arc::new(Self::render(s, px, bold, max_w, max_lines)?);
        if self.cache.len() >= 64 {
            self.cache.clear();
        }
        self.cache.insert(key, mask.clone());
        Some(mask)
    }
}
