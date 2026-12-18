//! Colour tokens (spec 4.3), dark and light, plus high contrast from the system colours.

/// `0xRRGGBB` colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub surface: u32,
    pub surface2: u32,
    /// Raised fill for inputs and buttons on `surface`.
    pub control: u32,
    pub control_hover: u32,
    pub line: u32,
    /// Stronger border for inputs.
    pub line_strong: u32,
    pub text: u32,
    pub text2: u32,
    pub live: u32,
    pub asleep: u32,
    pub attn: u32,
    pub ok: u32,
    pub focus: u32,
    /// Text on a `focus` fill.
    pub on_focus: u32,
    pub dark: bool,
    pub high_contrast: bool,
}

impl Palette {
    pub fn dark() -> Palette {
        Palette {
            surface: 0x1C1C1F,
            surface2: 0x26262B,
            control: 0x2A2A30,
            control_hover: 0x323238,
            line: 0x34343A,
            line_strong: 0x45454D,
            text: 0xEDEDEF,
            text2: 0x9C9CA3,
            live: 0xF2594B,
            asleep: 0x8E8E96,
            attn: 0xE3A43A,
            ok: 0x4CB782,
            focus: 0x7AA7FF,
            on_focus: 0x101014,
            dark: true,
            high_contrast: false,
        }
    }

    pub fn light() -> Palette {
        Palette {
            surface: 0xFBFBFC,
            surface2: 0xF0F0F3,
            control: 0xFFFFFF,
            control_hover: 0xF5F5F7,
            line: 0xD9D9DE,
            line_strong: 0xC4C4CB,
            text: 0x1B1B1F,
            text2: 0x5F5F67,
            live: 0xD93A2B,
            asleep: 0x77777F,
            attn: 0xB87A12,
            ok: 0x23915A,
            focus: 0x2F6FEB,
            on_focus: 0xFFFFFF,
            dark: false,
            high_contrast: false,
        }
    }

    /// System colours: window, window text, highlight, highlight text, gray text.
    pub fn high_contrast(window: u32, text: u32, hi: u32, hi_text: u32, gray: u32) -> Palette {
        Palette {
            surface: window,
            surface2: window,
            control: window,
            control_hover: window,
            line: text,
            line_strong: text,
            text,
            text2: gray,
            live: hi,
            asleep: text,
            attn: hi,
            ok: hi,
            focus: hi,
            on_focus: hi_text,
            dark: luminance(window) < 0.5,
            high_contrast: true,
        }
    }

    /// The palette for the current Windows settings.
    pub fn system() -> Palette {
        if let Some((w, t, h, ht, g)) = crate::sys::high_contrast_colors() {
            return Palette::high_contrast(w, t, h, ht, g);
        }
        if crate::sys::apps_use_light_theme() {
            Palette::light()
        } else {
            Palette::dark()
        }
    }
}

/// Relative luminance of `0xRRGGBB`, 0 to 1.
pub fn luminance(c: u32) -> f32 {
    let ch = |v: u32| {
        let s = (v & 0xff) as f32 / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * ch(c >> 16) + 0.7152 * ch(c >> 8) + 0.0722 * ch(c)
}

/// WCAG contrast ratio between two colours.
pub fn contrast(a: u32, b: u32) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `a` mixed toward `b` by `t` (0 is `a`).
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let m = |s: u32| {
        let (x, y) = (((a >> s) & 0xff) as f32, ((b >> s) & 0xff) as f32);
        ((x + (y - x) * t).round().clamp(0.0, 255.0) as u32) << s
    };
    m(16) | m(8) | m(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_contrast_is_readable_in_both_themes() {
        for p in [Palette::dark(), Palette::light()] {
            assert!(contrast(p.text, p.surface) >= 7.0, "{p:?}");
            assert!(contrast(p.text, p.surface2) >= 7.0);
            assert!(contrast(p.text2, p.surface) >= 4.5);
            assert!(contrast(p.text2, p.surface2) >= 4.5);
            assert!(contrast(p.on_focus, p.focus) >= 4.5);
            assert!(contrast(p.text, p.control) >= 7.0);
        }
    }
}
