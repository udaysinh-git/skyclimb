//! Path, timing and easing math. Pure functions, no Win32.

use crate::Speed;

/// Shortest and longest default glide, in milliseconds, before the speed factor.
pub const MIN_GLIDE_MS: f64 = 120.0;
pub const MAX_GLIDE_MS: f64 = 350.0;
/// Extra milliseconds per logical (96 dpi) pixel travelled.
const MS_PER_LOGICAL_PX: f64 = 0.22;

/// Length of the click ring animation.
pub const PULSE_MS: f64 = 150.0;
/// Fade in when the pointer appears, fade out when it parks.
pub const FADE_IN_MS: f64 = 120.0;
pub const FADE_OUT_MS: f64 = 300.0;
/// Target outline: fade in, stay this long after the pointer arrives, fade out.
pub const OUTLINE_IN_MS: f64 = 120.0;
pub const OUTLINE_HOLD_MS: f64 = 450.0;
pub const OUTLINE_OUT_MS: f64 = 220.0;

pub fn speed_factor(speed: Speed) -> f64 {
    match speed {
        Speed::Deliberate => 1.6,
        Speed::Balanced => 1.0,
        Speed::Fast => 0.55,
        Speed::Instant => 0.0,
    }
}

/// Glide duration in ms. `explicit` overrides the distance-based default; the speed factor applies to both.
pub fn glide_ms(distance_px: f64, scale: f64, explicit: Option<u32>, speed: Speed) -> f64 {
    let base = match explicit {
        Some(ms) => ms as f64,
        None => (MIN_GLIDE_MS + distance_px / scale.max(0.5) * MS_PER_LOGICAL_PX).clamp(MIN_GLIDE_MS, MAX_GLIDE_MS),
    };
    base * speed_factor(speed)
}

/// Cubic ease-out: fast start, gentle arrival.
pub fn ease_out(t: f64) -> f64 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

pub fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A slightly bowed path from `from` to `to`: a quadratic Bezier whose control point sits off the chord.
#[derive(Debug, Clone, Copy)]
pub struct Glide {
    pub from: (f64, f64),
    pub ctrl: (f64, f64),
    pub to: (f64, f64),
}

impl Glide {
    pub fn new(from: (f64, f64), to: (f64, f64), scale: f64) -> Glide {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let len = (dx * dx + dy * dy).sqrt();
        let mid = ((from.0 + to.0) * 0.5, (from.1 + to.1) * 0.5);
        if len < 8.0 {
            return Glide { from, ctrl: mid, to };
        }
        // Bow to the left of the direction of travel, 12% of the distance, at most 60 logical px.
        let bow = (len * 0.12).min(60.0 * scale);
        let (nx, ny) = (dy / len, -dx / len);
        Glide {
            from,
            ctrl: (mid.0 + nx * bow, mid.1 + ny * bow),
            to,
        }
    }

    pub fn at(&self, t: f64) -> (f64, f64) {
        let t = t.clamp(0.0, 1.0);
        let u = 1.0 - t;
        (
            u * u * self.from.0 + 2.0 * u * t * self.ctrl.0 + t * t * self.to.0,
            u * u * self.from.1 + 2.0 * u * t * self.ctrl.1 + t * t * self.to.1,
        )
    }

    pub fn distance(&self) -> f64 {
        let (dx, dy) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        (dx * dx + dy * dy).sqrt()
    }
}

/// Labels are one short line: control characters dropped, at most `max` chars, an ellipsis if cut.
pub fn clean_label(s: &str, max: usize) -> Option<String> {
    let cleaned: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= max {
        return Some(trimmed.to_string());
    }
    let mut out: String = trimmed.chars().take(max.saturating_sub(1)).collect();
    out.truncate(out.trim_end().len());
    out.push('\u{2026}');
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_duration_scales_with_distance_and_is_capped() {
        let short = glide_ms(10.0, 1.0, None, Speed::Balanced);
        let mid = glide_ms(500.0, 1.0, None, Speed::Balanced);
        let long = glide_ms(5000.0, 1.0, None, Speed::Balanced);
        assert!((short - MIN_GLIDE_MS).abs() < 3.0);
        assert!(mid > short && mid < long);
        assert_eq!(long, MAX_GLIDE_MS);
    }

    #[test]
    fn distance_is_measured_in_logical_pixels() {
        assert_eq!(
            glide_ms(1000.0, 2.0, None, Speed::Balanced),
            glide_ms(500.0, 1.0, None, Speed::Balanced)
        );
    }

    #[test]
    fn speed_scales_and_instant_teleports() {
        let b = glide_ms(400.0, 1.0, None, Speed::Balanced);
        assert!(glide_ms(400.0, 1.0, None, Speed::Deliberate) > b);
        assert!(glide_ms(400.0, 1.0, None, Speed::Fast) < b);
        assert_eq!(glide_ms(400.0, 1.0, None, Speed::Instant), 0.0);
        assert_eq!(glide_ms(400.0, 1.0, Some(200), Speed::Balanced), 200.0);
    }

    #[test]
    fn glide_hits_both_ends_and_bows() {
        let g = Glide::new((0.0, 0.0), (1000.0, 0.0), 1.0);
        assert_eq!(g.at(0.0), (0.0, 0.0));
        assert_eq!(g.at(1.0), (1000.0, 0.0));
        let (_, y) = g.at(0.5);
        assert!(y.abs() > 10.0 && y.abs() <= 60.0);
    }

    #[test]
    fn ease_out_is_monotonic_and_bounded() {
        let mut prev = 0.0;
        for i in 0..=100 {
            let v = ease_out(i as f64 / 100.0);
            assert!(v >= prev && v <= 1.0);
            prev = v;
        }
        assert_eq!(ease_out(1.0), 1.0);
    }

    #[test]
    fn labels_are_trimmed_and_capped() {
        assert_eq!(clean_label("  Save\n", 40).as_deref(), Some("Save"));
        assert_eq!(clean_label("   ", 40), None);
        let long = "a".repeat(60);
        let cut = clean_label(&long, 40).unwrap();
        assert_eq!(cut.chars().count(), 40);
        assert!(cut.ends_with('\u{2026}'));
    }
}
