//! The visual language of guide and explain marks, in one place.
//!
//! One accent colour with a thin dark halo, so a stroke reads on light and dark windows alike. State is
//! carried by shape and glyph, never by hue alone: the active target has a solid ring, an upcoming one a
//! dashed ring, a finished one a check, a wrong one a cross that shakes once. Motion is short and stops:
//! the ring fades and scales in over 150 ms, its callout follows 100 ms later, the ring pulses twice and
//! then stays still, and everything leaves in 150 ms.
//!
//! Two Windows settings change the look. With client area animation off (SPI_GETCLIENTAREAANIMATION)
//! nothing pulses, scales or shakes and the ring is drawn thicker instead. In high contrast mode the
//! accent is the system highlight colour, panels use the system window colours, strokes are 3 px and
//! nothing is dimmed.

use crate::raster::Rgb;

/// Fade and scale in of a target ring.
pub const RING_IN_MS: f64 = 150.0;
/// A callout appears this long after its ring.
pub const CALLOUT_DELAY_MS: u32 = 100;
/// One pulse of the active ring; it plays twice, then the ring is still.
pub const PULSE_MS: f64 = 550.0;
pub const PULSES: f64 = 2.0;
/// The wrong-action cross shakes this long.
pub const SHAKE_MS: f64 = 320.0;
/// Every mark leaves in this long.
pub const EXIT_MS: f64 = 150.0;

/// Colours, widths and motion for guide marks. Build one with [`Tokens::standard`] or read the system
/// settings with [`Tokens::system`].
#[derive(Debug, Clone, Copy)]
pub struct Tokens {
    pub(crate) accent: Rgb,
    pub(crate) on_accent: Rgb,
    pub(crate) neutral: Rgb,
    pub(crate) halo: Rgb,
    pub(crate) halo_alpha: f32,
    pub(crate) panel: Rgb,
    pub(crate) panel_text: Rgb,
    pub(crate) panel_edge: Rgb,
    pub(crate) panel_edge_alpha: f32,
    pub(crate) muted: Rgb,
    /// Main stroke, logical pixels.
    pub(crate) stroke: f32,
    /// Connectors, dashed upcoming rings, leaders.
    pub(crate) thin: f32,
    /// Halo width on each side of a stroke.
    pub(crate) halo_w: f32,
    pub(crate) motion: bool,
    pub(crate) high_contrast: bool,
    /// The Windows app theme is light: reply cards use the pill's light surfaces.
    pub(crate) light: bool,
}

impl Tokens {
    /// The default look with `accent` (`0xRRGGBB`).
    pub fn standard(accent: u32) -> Tokens {
        Tokens {
            accent: Rgb::from_u32(accent),
            on_accent: Rgb(1.0, 1.0, 1.0),
            neutral: Rgb::from_u32(0x6B7280),
            halo: Rgb(0.0, 0.0, 0.0),
            halo_alpha: 0.55,
            panel: Rgb::from_u32(0x16181D),
            panel_text: Rgb(1.0, 1.0, 1.0),
            panel_edge: Rgb(1.0, 1.0, 1.0),
            panel_edge_alpha: 0.16,
            muted: Rgb::from_u32(0xA7ADB8),
            stroke: 2.5,
            thin: 1.5,
            halo_w: 1.0,
            motion: true,
            high_contrast: false,
            light: false,
        }
    }

    /// No pulse, scale or shake; a thicker ring carries the emphasis instead.
    pub fn reduced_motion(mut self) -> Tokens {
        self.motion = false;
        self.stroke = 3.5;
        self
    }

    /// High contrast: the system's highlight and window colours (`0xRRGGBB` each), 3 px strokes, no dim.
    pub fn high_contrast(mut self, highlight: u32, highlight_text: u32, window: u32, window_text: u32) -> Tokens {
        self.accent = Rgb::from_u32(highlight);
        self.on_accent = Rgb::from_u32(highlight_text);
        self.neutral = Rgb::from_u32(window_text);
        self.halo = Rgb::from_u32(window);
        self.halo_alpha = 1.0;
        self.panel = Rgb::from_u32(window);
        self.panel_text = Rgb::from_u32(window_text);
        self.panel_edge = Rgb::from_u32(highlight);
        self.panel_edge_alpha = 1.0;
        self.muted = Rgb::from_u32(window_text);
        self.stroke = self.stroke.max(3.0);
        self.thin = 2.0;
        self.high_contrast = true;
        self
    }

    /// The look for the current Windows settings (animation and high contrast).
    pub fn system(accent: u32) -> Tokens {
        let mut t = Tokens::standard(accent);
        if !crate::sys::client_area_animation() {
            t = t.reduced_motion();
        }
        if let Some(c) = crate::sys::high_contrast_colors() {
            t = t.high_contrast(c.0, c.1, c.2, c.3);
        }
        t.light = crate::sys::light_theme();
        t
    }

    /// Reply cards in the light app theme (`true`) or the dark one.
    pub fn with_light(mut self, light: bool) -> Tokens {
        self.light = light;
        self
    }

    /// Whether pulses, scaling and shakes play.
    pub fn motion(&self) -> bool {
        self.motion
    }

    /// Whether high contrast colours are in use (guides never dim then).
    pub fn is_high_contrast(&self) -> bool {
        self.high_contrast
    }
}

impl Default for Tokens {
    fn default() -> Tokens {
        Tokens::standard(0xF2542D)
    }
}

/// Opacity of the expanding pulse ring at `age_ms` after the ring appeared: 0 outside the pulses.
/// Returns (grow 0..=1, alpha).
pub fn pulse(age_ms: f64, motion: bool) -> Option<(f32, f32)> {
    if !motion {
        return None;
    }
    let t = age_ms - RING_IN_MS;
    if t < 0.0 || t >= PULSE_MS * PULSES {
        return None;
    }
    let p = (t % PULSE_MS) / PULSE_MS;
    Some((p as f32, (0.55 * (1.0 - p)) as f32))
}

/// Extra inflation of a ring while it scales in, in logical pixels.
pub fn scale_in(age_ms: f64, motion: bool) -> f32 {
    if !motion || age_ms >= RING_IN_MS {
        return 0.0;
    }
    let p = (age_ms / RING_IN_MS).clamp(0.0, 1.0);
    (6.0 * (1.0 - crate::anim::ease_out(p))) as f32
}

/// Horizontal offset of the shaking cross, logical pixels.
pub fn shake(age_ms: f64, motion: bool) -> f32 {
    if !motion || age_ms >= SHAKE_MS {
        return 0.0;
    }
    let decay = 1.0 - age_ms / SHAKE_MS;
    (3.0 * decay * (age_ms / 80.0 * std::f64::consts::TAU).sin()) as f32
}

/// True while a shape of this kind needs frames at `age_ms` (scale in, pulses, shake).
pub fn moving(age_ms: f64, motion: bool, pulses: bool, shakes: bool) -> bool {
    if !motion {
        return false;
    }
    age_ms < RING_IN_MS || (pulses && age_ms < RING_IN_MS + PULSE_MS * PULSES) || (shakes && age_ms < SHAKE_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_pulses_then_still() {
        assert!(pulse(100.0, true).is_none());
        assert!(pulse(RING_IN_MS + 10.0, true).is_some());
        assert!(pulse(RING_IN_MS + PULSE_MS + 10.0, true).is_some());
        assert!(pulse(RING_IN_MS + 2.0 * PULSE_MS + 1.0, true).is_none());
        assert!(pulse(RING_IN_MS + 10.0, false).is_none());
        assert_eq!(scale_in(0.0, false), 0.0);
        assert!(scale_in(0.0, true) > 5.0 && scale_in(RING_IN_MS, true) == 0.0);
        assert_eq!(shake(10.0, false), 0.0);
        assert!(!moving(10.0, false, true, true));
        assert!(moving(RING_IN_MS + 100.0, true, true, false));
        assert!(!moving(RING_IN_MS + 100.0, true, false, false));
    }

    #[test]
    fn reduced_motion_is_thicker_and_high_contrast_uses_system_colours() {
        let s = Tokens::standard(0xF2542D);
        let r = s.reduced_motion();
        assert!(!r.motion && r.stroke > s.stroke);
        let h = s.high_contrast(0x00FFFF, 0x000000, 0x000000, 0xFFFFFF);
        assert!(h.high_contrast && h.stroke >= 3.0);
        assert_eq!(h.accent.1, 1.0);
    }
}
